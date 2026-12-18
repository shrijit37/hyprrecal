//! Human-readable projections of daemon log events for the UI.
//!
//! The GUI never prints raw event JSON. Each page picks the fields it needs
//! and renders them with components (badges, meters, tables); this module
//! owns the shared summaries, tones and safe text extraction.

use serde_json::Value;

use super::components::Tone;

pub fn kind(event: &Value) -> &str {
    event
        .get("event_type")
        .or_else(|| event.get("eventType"))
        .and_then(Value::as_str)
        .unwrap_or("event")
}

pub fn payload(event: &Value) -> &Value {
    event.get("payload").unwrap_or(&Value::Null)
}

pub fn time(event: &Value) -> &str {
    event.get("timestamp").and_then(Value::as_str).unwrap_or("")
}

pub fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

/// Format an RFC 3339 timestamp in local time, leaving unknown values as-is.
pub fn local_time(raw: &str) -> String {
    if raw.is_empty() {
        return "—".into();
    }
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|_| raw.to_string())
}

pub fn kind_label(kind: &str) -> String {
    let label = kind.replace('_', " ");
    let mut chars = label.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => label,
    }
}

pub fn event_tone(kind: &str, payload: &Value) -> Tone {
    match kind {
        "daemon_error" | "inference_error" | "postgres_error" | "work_dropped"
        | "focus_unavailable" => Tone::Danger,
        "capture_skipped" => Tone::Warning,
        "capture_run" => match payload.get("status").and_then(Value::as_str) {
            Some("changed") => Tone::Success,
            Some("skipped") => Tone::Warning,
            Some("error") | Some("failed") => Tone::Danger,
            _ => Tone::Neutral,
        },
        "capture_processed" => match payload.get("outcome").and_then(Value::as_str) {
            Some("processed" | "complete") => Tone::Success,
            Some("failed" | "dropped") => Tone::Danger,
            _ => Tone::Neutral,
        },
        "capture_description"
        | "summary"
        | "project_inference"
        | "ocr_result"
        | "embedding"
        | "capture_manifest"
        | "capture_curation"
        | "memory_insight" => Tone::Accent,
        "capture_deleted" => Tone::Warning,
        "daemon_start" | "daemon_stop" | "postgres_write" => Tone::Success,
        _ => Tone::Neutral,
    }
}

fn num(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

fn str_at<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn skipped_reason(payload: &Value) -> String {
    if let Some(reason) = payload.get("reason").and_then(Value::as_str)
        && !reason.is_empty()
    {
        return reason.to_string();
    }
    if let Some(reason) = payload.get("skip_reason").and_then(Value::as_str)
        && !reason.is_empty()
    {
        return reason.to_string();
    }
    if let Some(skips) = payload.get("skips").and_then(Value::as_array) {
        for skip in skips {
            if skip.get("skipped").and_then(Value::as_bool) == Some(true) {
                let reason = str_at(skip, "reason");
                if !reason.is_empty() {
                    return reason.to_string();
                }
            }
        }
    }
    "policy rule".into()
}

fn number_text(n: f64) -> String {
    if (n.fract()).abs() < 0.000_001 {
        format!("{}", n as i64)
    } else {
        format!("{n:.2}")
    }
}

/// One-line summary of an event, using only structured fields.
pub fn summarize_event(kind: &str, payload: &Value) -> String {
    let run_id = payload
        .get("run_id")
        .or_else(|| payload.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let short_run: String = run_id.chars().take(8).collect();
    match kind {
        "daemon_start" => {
            let pid = num(payload, "pid").unwrap_or(0.0);
            let version = str_at(payload, "version");
            if version.is_empty() {
                format!("Daemon started · pid {}", number_text(pid))
            } else {
                format!("Daemon v{version} started · pid {}", number_text(pid))
            }
        }
        "daemon_stop" => format!(
            "Daemon stopped · pid {}",
            number_text(num(payload, "pid").unwrap_or(0.0))
        ),
        "capture_run" => {
            let status = payload
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let Some(diff) = payload.get("diff").filter(|d| !d.is_null()) else {
                return if run_id.is_empty() {
                    format!("Capture run {status}")
                } else {
                    format!("Capture {short_run} · {status}")
                };
            };
            let pixels = num(diff, "changed_pixels").unwrap_or(0.0) as u64;
            let ratio = num(diff, "changed_ratio").unwrap_or(0.0) * 100.0;
            let regions = diff
                .get("regions")
                .and_then(Value::as_array)
                .map(|r| r.len())
                .unwrap_or(0);
            let id = if short_run.is_empty() {
                String::new()
            } else {
                format!("{short_run} · ")
            };
            format!(
                "Capture {id}{status} · {} px ({ratio:.2}%) · {regions} region{}",
                pixels,
                if regions == 1 { "" } else { "s" }
            )
        }
        "focus_observation" => {
            let focus = payload.get("focus").unwrap_or(&Value::Null);
            let class = str_at(focus, "class");
            let title = str_at(focus, "title");
            let workspace = focus
                .get("workspace_id")
                .or_else(|| focus.get("workspace"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let skipped = payload
                .get("skips")
                .and_then(Value::as_array)
                .is_some_and(|skips| {
                    skips
                        .iter()
                        .any(|s| s.get("skipped").and_then(Value::as_bool) == Some(true))
                });
            let label = if !title.is_empty() {
                truncate(title, 70)
            } else if !class.is_empty() {
                class.to_string()
            } else {
                "Focus observation".into()
            };
            let class_part = if !class.is_empty() && !title.is_empty() {
                format!(" · {class}")
            } else {
                String::new()
            };
            let skip_part = if skipped { " · skipped window" } else { "" };
            format!("{label}{class_part} · workspace {workspace}{skip_part}")
        }
        "focus_unavailable" => format!("Focus unavailable · {}", str_at(payload, "reason")),
        "capture_skipped" => format!("Capture skipped · {}", skipped_reason(payload)),
        "capture_description" => {
            let desc = str_at(payload, "description");
            let source = str_at(payload, "source");
            let source = if source.is_empty() { "caption" } else { source };
            format!("{source} caption · {}", truncate(desc, 90))
        }
        "frame" => format!(
            "Frame {}×{} · {}",
            number_text(num(payload, "width").unwrap_or(0.0)),
            number_text(num(payload, "height").unwrap_or(0.0)),
            str_at(payload, "backend")
        ),
        "capture_processed" => {
            let outcome = payload
                .get("outcome")
                .and_then(Value::as_str)
                .unwrap_or("processed");
            let run = if short_run.is_empty() {
                "Capture".to_string()
            } else {
                format!("Capture {short_run}")
            };
            match outcome {
                "processed" | "complete" => format!("{run} processed"),
                "failed" | "dropped" => {
                    let reason = str_at(payload, "reason");
                    if reason.is_empty() {
                        format!("{run} {outcome}")
                    } else {
                        format!("{run} {outcome} · {}", truncate(reason, 60))
                    }
                }
                other => format!("{run} processing {other}"),
            }
        }
        "diff_result" => {
            let stats = payload.get("stats").unwrap_or(&Value::Null);
            let changed = num(stats, "changed_pixels").unwrap_or(0.0) as u64;
            let regions = stats
                .get("regions")
                .and_then(Value::as_array)
                .map(|r| r.len())
                .unwrap_or(0);
            let crops = payload
                .get("crops")
                .and_then(Value::as_array)
                .map(|c| c.len())
                .unwrap_or(0);
            format!("Diff · {changed} px · {regions} region(s) · {crops} crop(s)")
        }
        "idle" => format!(
            "Idle frame · {} px changed (threshold {:.3}%)",
            num(payload, "changed_pixels").unwrap_or(0.0) as u64,
            num(payload, "threshold").unwrap_or(0.0) * 100.0
        ),
        "ocr_result" => {
            let text = str_at(payload, "text");
            let confidence = num(payload, "confidence").unwrap_or(0.0) * 100.0;
            let language = str_at(payload, "language");
            if text.trim().is_empty() {
                format!("OCR · no text · {confidence:.0}% · {language}")
            } else {
                format!(
                    "OCR ({language}, {confidence:.0}%): {}",
                    truncate(text.trim(), 80)
                )
            }
        }
        "embedding" => format!(
            "Embedded {} dims · {}",
            num(payload, "dimensions").unwrap_or(0.0) as u64,
            str_at(payload, "id")
        ),
        "project_inference" => {
            let fields = project_fields(payload);
            format!(
                "{} · {:.0}% {} · {}",
                fields.name,
                fields.confidence * 100.0,
                if fields.accepted {
                    "accepted"
                } else {
                    "below threshold"
                },
                truncate(&fields.reason, 70)
            )
        }
        "summary" => {
            let period = payload
                .get("period")
                .and_then(Value::as_str)
                .unwrap_or("summary");
            format!("{period} summary: {}", truncate(&summary_text(payload), 90))
        }
        "capture_manifest" => {
            let focus = payload.get("focus").unwrap_or(&Value::Null);
            let class = str_at(focus, "class");
            let title = str_at(focus, "title");
            let trigger = str_at(payload, "trigger");
            let trigger = if trigger.is_empty() {
                "capture"
            } else {
                trigger
            };
            let crops = payload
                .get("crops")
                .and_then(Value::as_array)
                .map(|crops| crops.len())
                .unwrap_or(0);
            let stored = payload
                .get("original")
                .and_then(|original| original.get("stored"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let label = if !title.is_empty() {
                truncate(title, 50)
            } else if !class.is_empty() {
                class.to_string()
            } else {
                "window".into()
            };
            let id = if short_run.is_empty() {
                "Capture".to_string()
            } else {
                format!("Capture {short_run}")
            };
            format!(
                "{id} · {trigger} · {label} · {crops} crop{} · {}",
                if crops == 1 { "" } else { "s" },
                if stored {
                    "original kept"
                } else {
                    "original not stored"
                }
            )
        }
        "capture_deleted" => {
            let scope = str_at(payload, "scope");
            let scope = if scope.is_empty() { "artifact" } else { scope };
            let reason = str_at(payload, "reason");
            let id = if short_run.is_empty() {
                "capture".to_string()
            } else {
                format!("capture {short_run}")
            };
            if reason.is_empty() {
                format!("Deleted {scope} for {id}")
            } else {
                format!("Deleted {scope} for {id} · {}", truncate(reason, 60))
            }
        }
        "capture_curation" => {
            let decision = str_at(payload, "decision");
            let outcome = str_at(payload, "outcome");
            let applied = payload
                .get("applied")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            format!(
                "Curation {} for {} · {} · {}",
                if decision.is_empty() {
                    "skip"
                } else {
                    decision
                },
                if short_run.is_empty() {
                    "capture"
                } else {
                    &short_run
                },
                outcome,
                if applied { "applied" } else { "not applied" }
            )
        }
        "memory_insight" => {
            let patterns = payload
                .get("patterns")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if patterns.is_empty() {
                "Memory insight · no patterns above threshold".into()
            } else {
                let names: Vec<String> = patterns
                    .iter()
                    .take(3)
                    .filter_map(|pattern| {
                        pattern
                            .get("title")
                            .or_else(|| pattern.get("pattern"))
                            .and_then(Value::as_str)
                            .map(|name| truncate(name, 40))
                    })
                    .collect();
                format!(
                    "Memory insight · {} pattern{} · {}",
                    patterns.len(),
                    if patterns.len() == 1 { "" } else { "s" },
                    names.join(", ")
                )
            }
        }
        "inference_error" | "daemon_error" | "postgres_error" => {
            format!(
                "{}: {}",
                kind_label(kind),
                truncate(str_at(payload, "error"), 100)
            )
        }
        "postgres_write" => format!("Postgres write · run {}", truncate(&short_run, 12)),
        "work_dropped" => format!("Work dropped · {}", str_at(payload, "reason")),
        "api_call" => format!(
            "{} {} · {} · {} ms",
            str_at(payload, "adapter"),
            str_at(payload, "method"),
            str_at(payload, "status"),
            num(payload, "duration_ms").unwrap_or(0.0) as u64
        ),
        _ => {
            let mut parts = Vec::new();
            if let Some(obj) = payload.as_object() {
                for (key, value) in obj.iter().take(3) {
                    let part = match value {
                        Value::String(s) => {
                            format!("{}: {}", key.replace('_', " "), truncate(s, 40))
                        }
                        Value::Number(n) => format!("{}: {}", key.replace('_', " "), n),
                        Value::Bool(b) => format!(
                            "{}: {}",
                            key.replace('_', " "),
                            if *b { "yes" } else { "no" }
                        ),
                        _ => continue,
                    };
                    parts.push(part);
                }
            }
            if parts.is_empty() {
                "No details".into()
            } else {
                parts.join(" · ")
            }
        }
    }
}

/// Extract readable text from a string, a content object or an OpenAI-style
/// response without dumping raw JSON.
pub fn llm_text(value: &Value) -> String {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if (trimmed.starts_with('{') || trimmed.starts_with('['))
                && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
            {
                let nested = llm_text(&parsed);
                if !nested.is_empty() && nested != trimmed {
                    return nested;
                }
            }
            text.clone()
        }
        Value::Array(items) => items
            .iter()
            .map(llm_text)
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => {
            if let Some(choices) = map.get("choices").and_then(Value::as_array) {
                let joined = choices
                    .iter()
                    .filter_map(|choice| choice.get("message").or_else(|| choice.get("text")))
                    .map(|message| {
                        message
                            .get("content")
                            .map(llm_text)
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| llm_text(message))
                    })
                    .filter(|s| !s.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                if !joined.is_empty() {
                    return joined;
                }
            }
            for key in ["content", "summary", "text", "description", "message"] {
                if let Some(inner) = map.get(key) {
                    let text = llm_text(inner);
                    if !text.trim().is_empty() {
                        return text;
                    }
                }
            }
            if let Some(response) = map.get("response") {
                let text = llm_text(response);
                if !text.trim().is_empty() {
                    return text;
                }
            }
            let name = map.get("name").and_then(Value::as_str).unwrap_or("");
            let reason = map.get("reason").and_then(Value::as_str).unwrap_or("");
            if !name.is_empty() || !reason.is_empty() {
                return match (name.is_empty(), reason.is_empty()) {
                    (false, false) => format!("{name} — {reason}"),
                    (false, true) => name.to_string(),
                    (true, false) => reason.to_string(),
                    _ => String::new(),
                };
            }
            String::new()
        }
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Null => String::new(),
    }
}

pub fn summary_text(payload: &Value) -> String {
    let content = payload.get("content").unwrap_or(&Value::Null);
    let text = llm_text(content);
    if text.trim().is_empty() {
        "No summary text".into()
    } else {
        text
    }
}

pub struct ProjectFields {
    pub name: String,
    pub confidence: f32,
    pub reason: String,
    pub accepted: bool,
    pub threshold: f32,
}

/// Project inferences have appeared in a few response shapes; read them all.
pub fn project_fields(payload: &Value) -> ProjectFields {
    let response = payload.get("response").unwrap_or(payload);
    let parsed = match response {
        Value::String(text) => serde_json::from_str::<Value>(text).ok(),
        other => Some(other.clone()),
    };
    let source = parsed.as_ref().unwrap_or(response);
    let content = source
        .get("content")
        .and_then(Value::as_str)
        .and_then(|text| serde_json::from_str::<Value>(text).ok());
    let source = content.as_ref().unwrap_or(source);

    let name = source
        .get("project")
        .and_then(|p| p.get("name").or_else(|| p.as_str().map(|_| p)))
        .and_then(Value::as_str)
        .or_else(|| source.get("name").and_then(Value::as_str))
        .or_else(|| source.get("project_name").and_then(Value::as_str))
        .or_else(|| {
            payload
                .get("project")
                .and_then(|p| p.get("name").or_else(|| p.as_str().map(|_| p)))
                .and_then(Value::as_str)
        })
        .or_else(|| payload.get("project_name").and_then(Value::as_str))
        .unwrap_or("(unnamed project)")
        .to_string();
    let confidence = source
        .get("confidence")
        .and_then(Value::as_f64)
        .or_else(|| payload.get("confidence").and_then(Value::as_f64))
        .unwrap_or(0.0) as f32;
    let reason = source
        .get("reason")
        .and_then(Value::as_str)
        .or_else(|| payload.get("reason").and_then(Value::as_str))
        .or_else(|| source.get("evidence").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    let threshold = payload
        .get("threshold")
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as f32;
    let accepted = payload
        .get("accepted")
        .and_then(Value::as_bool)
        .unwrap_or(confidence >= threshold);
    ProjectFields {
        name,
        confidence,
        reason,
        accepted,
        threshold,
    }
}

/// Read the latest value of a capture run by id, accepting both record shapes.
pub fn find_capture_run<'a>(events: &'a [Value], run_id: &str) -> Option<&'a Value> {
    events.iter().rev().find_map(|event| {
        if kind(event) != "capture_run" {
            return None;
        }
        let payload = payload(event);
        let id = payload
            .get("run_id")
            .or_else(|| payload.get("id"))
            .and_then(Value::as_str)?;
        (id == run_id).then_some(event)
    })
}
