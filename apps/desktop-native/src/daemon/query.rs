//! Pure shaping and aggregation of persisted event-log records.
//!
//! The storage adapter (`adapters::query`) owns the database scan. These
//! functions decide which records become CLI/GUI events and how the rolling
//! activity window is derived, so the rules stay independent of the storage
//! engine and are unit-testable over an in-memory reader.

use anyhow::Result;
use serde_json::Value;
use std::collections::VecDeque;

use crate::daemon::activity::{ActivityTracker, WINDOW_MS, is_activity_event};
use crate::daemon::ports::EventLogReader;

/// Events in `[from_ms, to_ms]`, oldest first, optionally filtered by the
/// envelope's `event_type`, up to `limit`.
pub fn query_logs<R: EventLogReader + ?Sized>(
    reader: &R,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
    event_type: Option<&str>,
    limit: usize,
) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    reader.scan_log(from_ms, to_ms, &mut |_stored_type, value| {
        let Ok(event) = serde_json::from_slice::<Value>(value) else {
            return true;
        };
        if let Some(wanted) = event_type
            && event.get("event_type").and_then(Value::as_str) != Some(wanted)
        {
            return true;
        }
        out.push(event);
        out.len() < limit
    })?;
    Ok(out)
}

/// Fold the activity-relevant events in a time range into a bounded tracker.
/// The scan never collects the events themselves, so a busy 24-hour log stays
/// cheap to seed at startup or read when the daemon is stopped.
pub fn fold_activity<R: EventLogReader + ?Sized>(
    reader: &R,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
    tracker: &mut ActivityTracker,
) -> Result<()> {
    reader.scan_log(from_ms, to_ms, &mut |event_type, value| {
        if !is_activity_event(event_type) {
            return true;
        }
        if let Ok(event) = serde_json::from_slice::<Value>(value) {
            tracker.record_envelope(&event);
        }
        true
    })
}

/// One read-only pass for the GUI fallback: the newest `limit` events (for
/// tables and capture runs) plus the tracker behind the rolling 24-hour
/// activity window. Returning the tracker lets the GUI cache one disk scan
/// and recompute the window as time advances, instead of reopening the log on
/// every refresh tick while the daemon is stopped.
pub fn query_snapshot_state<R: EventLogReader + ?Sized>(
    reader: &R,
    limit: usize,
    now_ms: i64,
) -> Result<(Vec<Value>, ActivityTracker)> {
    let cap = limit.max(1);
    let mut tail = VecDeque::with_capacity(cap);
    let window_start = now_ms - WINDOW_MS;
    let mut tracker = ActivityTracker::new();
    reader.scan_log(None, None, &mut |event_type, value| {
        let Ok(event) = serde_json::from_slice::<Value>(value) else {
            return true;
        };
        if is_activity_event(event_type)
            && event
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .is_some_and(|at| at.timestamp_millis() >= window_start)
        {
            tracker.record_envelope(&event);
        }
        if tail.len() == cap {
            tail.pop_front();
        }
        tail.push_back(event);
        true
    })?;
    tracker.extend_active_to_window_start(window_start);
    Ok((tail.into_iter().collect(), tracker))
}

/// Like [`query_logs`], but keeps only the newest `limit` records. Used once
/// at daemon startup to prime the in-memory tail without an unbounded
/// allocation.
pub fn query_logs_tail<R: EventLogReader + ?Sized>(
    reader: &R,
    from_ms: Option<i64>,
    limit: usize,
) -> Result<Vec<Value>> {
    let cap = limit.max(1);
    let mut tail = VecDeque::with_capacity(cap);
    reader.scan_log(from_ms, None, &mut |_stored_type, value| {
        if let Ok(event) = serde_json::from_slice::<Value>(value) {
            if tail.len() == cap {
                tail.pop_front();
            }
            tail.push_back(event);
        }
        true
    })?;
    Ok(tail.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// In-memory event log: stored key type plus the envelope JSON.
    struct MemoryLog(Vec<(&'static str, Value)>);

    impl EventLogReader for MemoryLog {
        fn scan_log(
            &self,
            _from_ms: Option<i64>,
            _to_ms: Option<i64>,
            visit: &mut dyn FnMut(&str, &[u8]) -> bool,
        ) -> Result<()> {
            for (event_type, event) in &self.0 {
                let bytes = serde_json::to_vec(event).unwrap();
                if !visit(event_type, &bytes) {
                    break;
                }
            }
            Ok(())
        }
    }

    fn envelope(event_type: &str, timestamp: &str) -> Value {
        json!({"seq": 1, "timestamp": timestamp, "event_type": event_type, "payload": {}})
    }

    #[test]
    fn query_filters_by_envelope_type_and_bounds_the_result() {
        let log = MemoryLog(vec![
            (
                "capture_run",
                envelope("capture_run", "2024-01-01T00:00:00Z"),
            ),
            ("frame", envelope("frame", "2024-01-01T00:00:01Z")),
            (
                "capture_run",
                envelope("capture_run", "2024-01-01T00:00:02Z"),
            ),
        ]);
        assert_eq!(query_logs(&log, None, None, None, 10).unwrap().len(), 3);

        // Filtering reads the envelope, and the limit stops the scan early.
        let runs = query_logs(&log, None, None, Some("capture_run"), 1).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0]["timestamp"], "2024-01-01T00:00:00Z");

        let tail = query_logs_tail(&log, None, 2).unwrap();
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[0]["event_type"], "frame");
        assert_eq!(tail[1]["timestamp"], "2024-01-01T00:00:02Z");
    }

    #[test]
    fn snapshot_state_keeps_the_tail_and_only_in_window_activity() {
        let now = chrono::DateTime::parse_from_rfc3339("2024-01-02T00:00:00Z")
            .unwrap()
            .timestamp_millis();
        let log = MemoryLog(vec![
            (
                "capture_run",
                json!({"seq": 1, "timestamp": "2024-01-01T23:00:00Z", "event_type": "capture_run", "payload": {"status": "changed"}}),
            ),
            ("frame", envelope("frame", "2024-01-01T23:30:00Z")),
            (
                "capture_run",
                json!({"seq": 2, "timestamp": "2023-12-31T00:00:00Z", "event_type": "capture_run", "payload": {"status": "changed"}}),
            ),
        ]);

        let (tail, mut tracker) = query_snapshot_state(&log, 2, now).unwrap();
        // The tail keeps the newest records regardless of type.
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[0]["event_type"], "frame");
        // Only the capture inside the 24-hour window reaches the tracker.
        let window = tracker.blocks(now, true);
        assert_eq!(window.totals.captures, 1);
    }
}
