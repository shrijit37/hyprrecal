//! Rolling 24-hour activity for the Timeline bar.
//!
//! The daemon keeps a bounded set of fixed buckets (10 minutes each) instead
//! of retaining every event. Capture runs are counted when they complete;
//! `capture_processed` moves a capture from pending to processed. Buckets are
//! merged into contiguous blocks for the UI, so the bar stays small even when
//! the event log is large.
//!
//! Status precedence inside one bucket: pending work first (it needs
//! attention), then skipped windows (a privacy decision), then processed
//! captures. Inactive buckets carry no data. A capture with no completion
//! event is treated as pending only while it is recent; older unresolved runs
//! are treated as legacy/processed so data recorded before this feature does
//! not paint the whole bar yellow. Explicit failures and dropped work stay
//! pending until they leave the window.

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// The bar always covers exactly this much time, ending at the query instant.
pub const WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
/// Fixed aggregation interval. 144 buckets cover one day.
pub const BUCKET_MS: i64 = 10 * 60 * 1000;
/// A capture without a completion event is considered still in flight for
/// this long; after that it is treated as legacy (processed) so a crash or a
/// pre-feature run cannot leave a permanent yellow block.
pub const PENDING_GRACE_MS: i64 = 15 * 60 * 1000;

/// Events that change the activity window. Everything else is ignored by the
/// tracker and by the disk scan, keeping startup and fallback work bounded.
pub fn is_activity_event(event_type: &str) -> bool {
    matches!(
        event_type,
        "daemon_start" | "daemon_stop" | "capture_run" | "capture_processed"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityStatus {
    /// Daemon inactive, or active with no recorded capture activity.
    Inactive,
    /// Capture rules skipped the focused window.
    Skipped,
    /// A valid screenshot is waiting for downstream processing.
    Pending,
    /// Captured and fully processed.
    Processed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityBlock {
    pub status: ActivityStatus,
    pub start_ms: i64,
    pub end_ms: i64,
    /// Whether the daemon was running at any point in this block. A grey
    /// block with `active = false` means the service was off; one with
    /// `active = true` means it ran but recorded no capture activity.
    pub active: bool,
    pub skipped: usize,
    pub pending: usize,
    pub processed: usize,
    pub captures: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityTotals {
    pub skipped: usize,
    pub pending: usize,
    pub processed: usize,
    pub captures: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityWindow {
    pub generated_at_ms: i64,
    pub window_start_ms: i64,
    pub window_end_ms: i64,
    pub blocks: Vec<ActivityBlock>,
    pub totals: ActivityTotals,
}

#[derive(Debug, Clone, Default)]
struct Bucket {
    active: bool,
    captures: u32,
    completed: u32,
    failed: u32,
    skipped: u32,
}

/// Incremental aggregation state. It is bounded by the 24-hour window plus
/// one bucket; no event payloads are retained.
#[derive(Debug, Clone, Default)]
pub struct ActivityTracker {
    buckets: BTreeMap<i64, Bucket>,
    active_since: Option<i64>,
    last_event_ms: Option<i64>,
    /// Whether the scanned/streamed events included a daemon lifecycle change
    /// or capture activity. Used to infer continuous uptime across a full-day
    /// scan that starts mid-session.
    saw_lifecycle: bool,
    saw_activity_event: bool,
}

impl ActivityTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// After folding a scan that covers the full window, a scan with capture
    /// activity but no start/stop record means the daemon was already running
    /// before the window began. Extend the open active interval back to the
    /// window start rather than painting the leading part grey.
    pub fn extend_active_to_window_start(&mut self, window_start_ms: i64) {
        if self.saw_lifecycle || !self.saw_activity_event {
            return;
        }
        let since = self
            .active_since
            .map_or(window_start_ms, |since| since.min(window_start_ms));
        if let Some(last) = self.last_event_ms {
            self.mark_active(since, last.max(window_start_ms));
        }
        self.active_since = Some(since);
    }

    /// Feed one log event. Irrelevant event types are ignored.
    pub fn record(&mut self, event_type: &str, timestamp_ms: i64, payload: &Value) {
        if !is_activity_event(event_type) {
            return;
        }
        if matches!(event_type, "daemon_start" | "daemon_stop") {
            self.saw_lifecycle = true;
        } else {
            self.saw_activity_event = true;
        }
        match event_type {
            "daemon_start" => {
                // A start after an open interval means the previous process
                // died without a stop. Close it at its last event so the
                // crash gap stays grey.
                if let Some(since) = self.active_since.take() {
                    let end = self.last_event_ms.unwrap_or(timestamp_ms).min(timestamp_ms);
                    self.mark_active(since, end);
                }
                self.active_since = Some(timestamp_ms);
            }
            "daemon_stop" => {
                if let Some(since) = self.active_since.take() {
                    self.mark_active(since, timestamp_ms);
                }
            }
            _ => {
                if self.active_since.is_none() {
                    // The scan may start in the middle of a running daemon.
                    self.active_since = Some(timestamp_ms);
                }
            }
        }

        let at = if event_type == "capture_run" || event_type == "capture_processed" {
            capture_time_ms(payload).unwrap_or(timestamp_ms)
        } else {
            timestamp_ms
        };
        let bucket = self.buckets.entry(bucket_start(at)).or_default();
        match event_type {
            "capture_run" => match payload.get("status").and_then(Value::as_str) {
                Some("skipped") => bucket.skipped = bucket.skipped.saturating_add(1),
                Some("changed" | "idle") => {
                    bucket.captures = bucket.captures.saturating_add(1);
                }
                _ => {}
            },
            "capture_processed" => match payload.get("outcome").and_then(Value::as_str) {
                Some("processed" | "complete") => {
                    bucket.completed = bucket.completed.saturating_add(1);
                }
                Some("failed" | "dropped") => {
                    bucket.failed = bucket.failed.saturating_add(1);
                }
                _ => {}
            },
            _ => {}
        }

        self.last_event_ms = Some(
            self.last_event_ms
                .map_or(timestamp_ms, |last| last.max(timestamp_ms)),
        );
        self.prune(timestamp_ms);
    }

    /// Feed a stored log envelope (`event_type`, `timestamp`, `payload`).
    pub fn record_envelope(&mut self, event: &Value) {
        let kind = event
            .get("event_type")
            .or_else(|| event.get("eventType"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !is_activity_event(kind) {
            return;
        }
        let Some(timestamp_ms) = event
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_ms)
        else {
            return;
        };
        let payload = event.get("payload").unwrap_or(&Value::Null);
        self.record(kind, timestamp_ms, payload);
    }

    /// Build the clipped, merged blocks for the last 24 hours ending at
    /// `now_ms`. `running_now` tells the tracker whether an open active
    /// interval should extend to the query instant or stop at its last event.
    pub fn blocks(&mut self, now_ms: i64, running_now: bool) -> ActivityWindow {
        let window_start = now_ms - WINDOW_MS;
        if let Some(since) = self.active_since {
            let end = if running_now {
                now_ms
            } else {
                self.last_event_ms.unwrap_or(since).min(now_ms)
            };
            self.mark_active(since, end);
        } else if running_now {
            // A live process with no start event in the scan: the scan began
            // mid-session, so treat the whole window as active. With events,
            // start at the last one rather than inventing earlier activity.
            let since = self.last_event_ms.unwrap_or(window_start);
            self.mark_active(since, now_ms);
        }

        let keep_from = bucket_start(window_start);
        self.buckets
            .retain(|start, _| start.saturating_add(BUCKET_MS) > keep_from);

        let mut blocks: Vec<ActivityBlock> = Vec::new();
        let mut at = keep_from;
        let last = bucket_start(now_ms);
        while at <= last {
            let bucket = self.buckets.get(&at).cloned().unwrap_or_default();
            let start = at.max(window_start);
            let end = at.saturating_add(BUCKET_MS).min(now_ms);
            if end <= start {
                at = at.saturating_add(BUCKET_MS);
                continue;
            }

            let captures = bucket.captures as usize;
            let completed = (bucket.completed as usize).min(captures);
            let failed = (bucket.failed as usize).min(captures.saturating_sub(completed));
            let unresolved = captures.saturating_sub(completed);
            let pending = if end <= now_ms.saturating_sub(PENDING_GRACE_MS) {
                // Old runs without a completion event are legacy data.
                failed
            } else {
                unresolved
            };
            let processed = captures.saturating_sub(pending);
            let skipped = bucket.skipped as usize;
            let active = bucket.active || captures > 0 || skipped > 0;
            let status = if pending > 0 {
                ActivityStatus::Pending
            } else if skipped > 0 {
                ActivityStatus::Skipped
            } else if captures > 0 {
                ActivityStatus::Processed
            } else {
                ActivityStatus::Inactive
            };

            if let Some(previous) = blocks.last_mut()
                && previous.status == status
                && previous.active == active
            {
                previous.end_ms = end;
                previous.skipped += skipped;
                previous.pending += pending;
                previous.processed += processed;
                previous.captures += captures;
            } else {
                blocks.push(ActivityBlock {
                    status,
                    start_ms: start,
                    end_ms: end,
                    active,
                    skipped,
                    pending,
                    processed,
                    captures,
                });
            }
            at = at.saturating_add(BUCKET_MS);
        }

        // A clock before the epoch or an empty window still yields one block
        // so the UI can always render the bar.
        if blocks.is_empty() {
            blocks.push(ActivityBlock {
                status: ActivityStatus::Inactive,
                start_ms: window_start,
                end_ms: now_ms,
                active: false,
                skipped: 0,
                pending: 0,
                processed: 0,
                captures: 0,
            });
        }

        let mut totals = ActivityTotals::default();
        for block in &blocks {
            totals.skipped += block.skipped;
            totals.pending += block.pending;
            totals.processed += block.processed;
            totals.captures += block.captures;
        }
        ActivityWindow {
            generated_at_ms: now_ms,
            window_start_ms: window_start,
            window_end_ms: now_ms,
            blocks,
            totals,
        }
    }

    fn mark_active(&mut self, start_ms: i64, end_ms: i64) {
        if end_ms < start_ms {
            return;
        }
        let floor = bucket_start(end_ms.saturating_sub(WINDOW_MS + BUCKET_MS));
        let mut at = bucket_start(start_ms).max(floor);
        let end = bucket_start(end_ms);
        while at <= end {
            self.buckets.entry(at).or_default().active = true;
            at = at.saturating_add(BUCKET_MS);
        }
    }

    fn prune(&mut self, now_ms: i64) {
        let cutoff = now_ms.saturating_sub(WINDOW_MS + BUCKET_MS);
        self.buckets.retain(|start, _| *start >= cutoff);
    }
}

/// Fold already-loaded envelopes into a window. Used by the GUI fallback when
/// a live daemon snapshot is unavailable.
pub fn from_events(events: &[Value], now_ms: i64, running_now: bool) -> ActivityWindow {
    let mut tracker = ActivityTracker::new();
    for event in events {
        tracker.record_envelope(event);
    }
    tracker.blocks(now_ms, running_now)
}

fn bucket_start(ms: i64) -> i64 {
    ms.div_euclid(BUCKET_MS) * BUCKET_MS
}

fn capture_time_ms(payload: &Value) -> Option<i64> {
    payload
        .get("started_at")
        .or_else(|| payload.get("startedAt"))
        .or_else(|| payload.get("capture_started_at"))
        .and_then(Value::as_str)
        .and_then(parse_rfc3339_ms)
}

fn parse_rfc3339_ms(value: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|at| at.timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const MIN: i64 = 60_000;
    const HOUR: i64 = 60 * MIN;

    fn iso(ms: i64) -> String {
        DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339()
    }

    fn event(kind: &str, ms: i64, payload: Value) -> Value {
        json!({"event_type": kind, "timestamp": iso(ms), "payload": payload})
    }

    fn capture(ms: i64, run: &str, status: &str) -> Value {
        event(
            "capture_run",
            ms,
            json!({
                "id": run,
                "run_id": run,
                "started_at": iso(ms),
                "status": status,
            }),
        )
    }

    fn processed(ms: i64, run: &str, outcome: &str) -> Value {
        event(
            "capture_processed",
            ms,
            json!({
                "run_id": run,
                "started_at": iso(ms),
                "outcome": outcome,
            }),
        )
    }

    #[test]
    fn window_covers_exactly_24_hours_and_merges_inactive_buckets() {
        let now = 1_000 * HOUR;
        let window = from_events(&[], now, false);
        assert_eq!(window.window_start_ms, now - WINDOW_MS);
        assert_eq!(window.window_end_ms, now);
        assert_eq!(window.blocks.len(), 1);
        assert_eq!(window.blocks[0].status, ActivityStatus::Inactive);
        assert_eq!(window.blocks[0].start_ms, now - WINDOW_MS);
        assert_eq!(window.blocks[0].end_ms, now);
        assert_eq!(window.blocks[0].captures, 0);
    }

    #[test]
    fn a_capture_is_pending_until_it_completes() {
        let now = 1_000 * HOUR;
        let capture_at = now - 5 * MIN;
        let events = vec![
            event("daemon_start", now - HOUR, json!({"pid": 1})),
            capture(capture_at, "run-1", "changed"),
        ];
        let window = from_events(&events, now, true);
        let block = window
            .blocks
            .iter()
            .find(|block| block.start_ms <= capture_at && capture_at < block.end_ms)
            .unwrap();
        assert_eq!(block.status, ActivityStatus::Pending);
        assert_eq!(block.pending, 1);
        assert_eq!(block.processed, 0);

        let events = vec![
            event("daemon_start", now - HOUR, json!({"pid": 1})),
            capture(capture_at, "run-1", "changed"),
            processed(capture_at + MIN, "run-1", "processed"),
        ];
        let window = from_events(&events, now, true);
        let block = window
            .blocks
            .iter()
            .find(|block| block.start_ms <= capture_at && capture_at < block.end_ms)
            .unwrap();
        assert_eq!(block.status, ActivityStatus::Processed);
        assert_eq!(block.processed, 1);
        assert_eq!(block.pending, 0);
    }

    #[test]
    fn completion_lands_in_the_capture_bucket_even_when_it_arrives_later() {
        let now = 1_000 * HOUR;
        let capture_at = now - 2 * HOUR;
        let events = vec![
            event("daemon_start", now - 3 * HOUR, json!({"pid": 1})),
            capture(capture_at, "run-1", "changed"),
            // Completion after the bucket boundary, but started_at points
            // back at the capture.
            processed(capture_at + 30 * MIN, "run-1", "processed"),
        ];
        let window = from_events(&events, now, true);
        let block = window
            .blocks
            .iter()
            .find(|block| block.start_ms <= capture_at && capture_at < block.end_ms)
            .unwrap();
        assert_eq!(block.status, ActivityStatus::Processed);
        assert_eq!(block.processed, 1);
    }

    #[test]
    fn recent_unresolved_runs_are_pending_and_old_ones_are_legacy() {
        let now = 1_000 * HOUR;
        let recent = now - 5 * MIN;
        let old = now - 2 * HOUR;
        let events = vec![
            event("daemon_start", now - 3 * HOUR, json!({"pid": 1})),
            capture(recent, "recent", "changed"),
            capture(old, "old", "changed"),
        ];
        let window = from_events(&events, now, true);
        let recent_block = window
            .blocks
            .iter()
            .find(|block| block.start_ms <= recent && recent < block.end_ms)
            .unwrap();
        assert_eq!(recent_block.status, ActivityStatus::Pending);
        assert_eq!(recent_block.pending, 1);
        let old_block = window
            .blocks
            .iter()
            .find(|block| block.start_ms <= old && old < block.end_ms)
            .unwrap();
        assert_eq!(old_block.status, ActivityStatus::Processed);
        assert_eq!(old_block.processed, 1);
        assert_eq!(old_block.pending, 0);
    }

    #[test]
    fn explicit_failures_stay_pending_after_the_grace_period() {
        let now = 1_000 * HOUR;
        let at = now - 2 * HOUR;
        let events = vec![
            event("daemon_start", now - 3 * HOUR, json!({"pid": 1})),
            capture(at, "run-1", "changed"),
            processed(at + MIN, "run-1", "failed"),
        ];
        let window = from_events(&events, now, true);
        let block = window
            .blocks
            .iter()
            .find(|block| block.start_ms <= at && at < block.end_ms)
            .unwrap();
        assert_eq!(block.status, ActivityStatus::Pending);
        assert_eq!(block.pending, 1);
        assert_eq!(block.processed, 0);
    }

    #[test]
    fn skipped_wins_over_processed_in_the_same_bucket() {
        let now = 1_000 * HOUR;
        let at = now - 20 * MIN;
        let events = vec![
            event("daemon_start", now - HOUR, json!({"pid": 1})),
            capture(at, "run-1", "changed"),
            processed(at + MIN, "run-1", "processed"),
            capture(at + 2 * MIN, "run-2", "skipped"),
        ];
        let window = from_events(&events, now, true);
        let block = window
            .blocks
            .iter()
            .find(|block| block.start_ms <= at && at < block.end_ms)
            .unwrap();
        assert_eq!(block.status, ActivityStatus::Skipped);
        assert_eq!(block.skipped, 1);
        assert_eq!(block.processed, 1);
        assert_eq!(block.captures, 1);
    }

    #[test]
    fn daemon_stop_ends_activity_and_a_restart_resumes_it() {
        let now = 1_000 * HOUR;
        let stop = now - 2 * HOUR;
        let start = now - HOUR;
        let events = vec![
            event("daemon_start", now - 3 * HOUR, json!({"pid": 1})),
            event("daemon_stop", stop, json!({"pid": 1})),
            event("daemon_start", start, json!({"pid": 2})),
        ];
        let window = from_events(&events, now, true);
        let stopped = window
            .blocks
            .iter()
            .find(|block| block.start_ms <= stop + 20 * MIN && stop + 20 * MIN < block.end_ms)
            .unwrap();
        assert_eq!(stopped.status, ActivityStatus::Inactive);
        assert!(!stopped.active);
        let running = window
            .blocks
            .iter()
            .find(|block| block.start_ms <= start + MIN && start + MIN < block.end_ms)
            .unwrap();
        assert_eq!(running.status, ActivityStatus::Inactive);
        assert!(running.active);
    }

    #[test]
    fn a_running_daemon_with_no_events_marks_the_window_active() {
        let now = 1_000 * HOUR;
        let window = from_events(&[], now, true);
        assert_eq!(window.blocks.len(), 1);
        assert_eq!(window.blocks[0].status, ActivityStatus::Inactive);
        assert!(window.blocks[0].active);
    }

    #[test]
    fn skipped_runs_are_counted_even_without_a_capture_event() {
        let now = 1_000 * HOUR;
        let at = now - 20 * MIN;
        let events = vec![
            event("daemon_start", now - HOUR, json!({"pid": 1})),
            capture(at, "run-1", "skipped"),
        ];
        let window = from_events(&events, now, true);
        let block = window
            .blocks
            .iter()
            .find(|block| block.start_ms <= at && at < block.end_ms)
            .unwrap();
        assert_eq!(block.status, ActivityStatus::Skipped);
        assert_eq!(block.skipped, 1);
        assert_eq!(block.captures, 0);
    }

    #[test]
    fn cached_tracker_slides_with_time_and_ages_pending_work() {
        let base = 1_000 * HOUR;
        let capture_at = base - 5 * MIN;
        let events = vec![
            event("daemon_start", base - 3 * HOUR, json!({"pid": 1})),
            capture(capture_at, "run-1", "changed"),
        ];
        let mut tracker = ActivityTracker::new();
        for envelope in &events {
            tracker.record_envelope(envelope);
        }
        tracker.extend_active_to_window_start(base - WINDOW_MS);

        let first = tracker.clone().blocks(base, true);
        assert_eq!(first.window_end_ms, base);
        let pending_block = first
            .blocks
            .iter()
            .find(|block| block.start_ms <= capture_at && capture_at < block.end_ms)
            .unwrap();
        assert_eq!(pending_block.status, ActivityStatus::Pending);
        assert_eq!(pending_block.pending, 1);

        let later = base + 30 * MIN;
        let second = tracker.clone().blocks(later, true);
        assert_eq!(second.window_start_ms, later - WINDOW_MS);
        assert_eq!(second.window_end_ms, later);
        let aged_block = second
            .blocks
            .iter()
            .find(|block| block.start_ms <= capture_at && capture_at < block.end_ms)
            .unwrap();
        assert_eq!(aged_block.status, ActivityStatus::Processed);
        assert_eq!(aged_block.processed, 1);
        assert_eq!(aged_block.pending, 0);
        assert_eq!(second.blocks.last().unwrap().end_ms, later);
    }

    #[test]
    fn totals_sum_the_merged_blocks() {
        let now = 1_000 * HOUR;
        let events = vec![
            event("daemon_start", now - 2 * HOUR, json!({"pid": 1})),
            capture(now - 90 * MIN, "a", "changed"),
            processed(now - 89 * MIN, "a", "processed"),
            capture(now - 80 * MIN, "b", "skipped"),
            capture(now - 20 * MIN, "c", "changed"),
        ];
        let window = from_events(&events, now, true);
        assert_eq!(window.totals.captures, 2);
        assert_eq!(window.totals.processed, 1);
        assert_eq!(window.totals.pending, 1);
        assert_eq!(window.totals.skipped, 1);
    }
}
