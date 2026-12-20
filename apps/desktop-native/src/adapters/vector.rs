//! Local vector store: append-only JSONL with cosine similarity search.
//!
//! Used when `vector_store.adapter = "local"` (the default). The store keeps
//! only data already derived from OCR text and never leaves the data
//! directory. Search streams the file so memory stays bounded by `top_k`, and
//! malformed or dimension-mismatched lines are ignored. Records older than
//! the retention cutoff are rewritten out during retention cleanup.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};
use tokio::io::AsyncWriteExt;

/// Hard bound for one stored record line (a 1536-dim vector plus context).
const MAX_LINE_BYTES: usize = 512 * 1024;
/// Maximum characters from a record's text kept in metadata.
const MAX_METADATA_TEXT_CHARS: usize = 1_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VectorRecord {
    pub id: String,
    pub vector: Vec<f32>,
    pub metadata: Value,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VectorMatch {
    pub id: String,
    pub score: f32,
    pub metadata: Value,
}

/// Deterministic file name for a collection. Collection names are validated
/// non-empty; unsafe characters become `_` so a name cannot escape the
/// vector directory.
pub fn collection_file_name(collection: &str) -> String {
    let mut out = String::new();
    for ch in collection.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
        if out.len() >= 64 {
            break;
        }
    }
    if out.is_empty() || out.chars().all(|c| c == '_') {
        out = "default".to_string();
    }
    out
}

/// Path of the local JSONL store for a collection under a resolved data
/// directory. The data directory comes from the composition root.
pub fn path_in(data_dir: &Path, collection: &str) -> PathBuf {
    data_dir
        .join("vectors")
        .join(format!("{}.jsonl", collection_file_name(collection)))
}

pub fn metadata_text(metadata: &Value) -> Option<&str> {
    metadata.get("text").and_then(Value::as_str)
}

/// Bound metadata before writing so one record cannot bloat the vector file.
/// Returns the input unchanged when no truncation is needed.
fn bounded_metadata(metadata: &Value) -> Cow<'_, Value> {
    let Some(raw) = metadata
        .as_object()
        .and_then(|object| object.get("text"))
        .and_then(Value::as_str)
    else {
        return Cow::Borrowed(metadata);
    };
    if raw.chars().count() <= MAX_METADATA_TEXT_CHARS {
        return Cow::Borrowed(metadata);
    }
    let truncated: String = raw.chars().take(MAX_METADATA_TEXT_CHARS).collect();
    let mut owned = metadata.clone();
    if let Some(object) = owned.as_object_mut() {
        object.insert("text".to_string(), Value::String(truncated));
    }
    Cow::Owned(owned)
}

/// Borrowed view of a record so a large embedding vector is not cloned on
/// every upsert, while the serialized JSON shape stays identical.
#[derive(Serialize)]
struct BorrowedVectorRecord<'a> {
    id: &'a str,
    vector: &'a [f32],
    metadata: &'a Value,
    created_at_ms: i64,
}

/// Append one vector record to a local JSONL store.
pub async fn upsert_local(path: &Path, record: &VectorRecord) -> Result<()> {
    if record.id.trim().is_empty() {
        bail!("vector record id must not be empty");
    }
    if record.vector.is_empty() {
        bail!("vector must not be empty");
    }
    if let Some(bad) = record.vector.iter().find(|v| !v.is_finite()) {
        bail!("vector contains non-finite value {bad}");
    }
    let metadata = bounded_metadata(&record.metadata);
    let borrowed = BorrowedVectorRecord {
        id: &record.id,
        vector: &record.vector,
        metadata: metadata.as_ref(),
        created_at_ms: record.created_at_ms,
    };
    let mut line = serde_json::to_vec(&borrowed)?;
    if line.len() > MAX_LINE_BYTES {
        bail!("vector record exceeds {MAX_LINE_BYTES} bytes");
    }
    line.push(b'\n');
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(path)
        .await
        .with_context(|| format!("opening local vector store {}", path.display()))?;
    file.write_all(&line).await?;
    file.flush().await?;
    Ok(())
}

fn cosine(query: &[f32], candidate: &[f32]) -> Option<f32> {
    if query.len() != candidate.len() || query.is_empty() {
        return None;
    }
    let mut dot = 0.0f32;
    let mut qnorm = 0.0f32;
    let mut cnorm = 0.0f32;
    for (q, c) in query.iter().zip(candidate) {
        if !q.is_finite() || !c.is_finite() {
            return None;
        }
        dot += q * c;
        qnorm += q * q;
        cnorm += c * c;
    }
    let denom = qnorm.sqrt() * cnorm.sqrt();
    if denom <= f32::EPSILON {
        return None;
    }
    Some(dot / denom)
}

/// Stream the local store and return the best `top_k` matches by cosine
/// similarity. Later records with the same id supersede earlier ones when
/// their score is higher; memory stays bounded by `top_k`.
pub fn query_local(path: &Path, query: &[f32], top_k: usize) -> Result<Vec<VectorMatch>> {
    if query.is_empty() {
        bail!("query vector must not be empty");
    }
    let top_k = top_k.clamp(1, 64);
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("opening {}", path.display())),
    };
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    // Best matches sorted ascending by score; the first is the worst kept.
    let mut best: Vec<VectorMatch> = Vec::with_capacity(top_k + 1);
    loop {
        line.clear();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        if read > MAX_LINE_BYTES + 1 {
            continue;
        }
        // A concurrent writer may leave a partial trailing line; skip it and
        // any malformed line instead of failing the whole query.
        let Ok(record) = serde_json::from_str::<VectorRecord>(line.trim_end()) else {
            continue;
        };
        if record.id.is_empty() {
            continue;
        }
        let Some(score) = cosine(query, &record.vector) else {
            continue;
        };
        // A later record for an id already in the result supersedes it when
        // the new score is better.
        if let Some(existing) = best.iter_mut().find(|m| m.id == record.id) {
            if score > existing.score {
                existing.score = score;
                existing.metadata = record.metadata;
                best.sort_by(|a, b| a.score.total_cmp(&b.score));
            }
            continue;
        }
        if best.len() < top_k || best.first().is_some_and(|worst| score > worst.score) {
            best.push(VectorMatch {
                id: record.id,
                score,
                metadata: record.metadata,
            });
            best.sort_by(|a, b| a.score.total_cmp(&b.score));
            if best.len() > top_k {
                best.remove(0);
            }
        }
    }
    best.sort_by(|a, b| b.score.total_cmp(&a.score));
    Ok(best)
}

/// Remove local vector records older than `cutoff_ms` by rewriting the file
/// atomically. Returns the number of dropped records. Missing files are fine.
pub async fn prune_local(path: &Path, cutoff_ms: i64) -> Result<usize> {
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e.into()),
    };
    let mut kept = Vec::with_capacity(bytes.len());
    let mut dropped = 0usize;
    for line in bytes.split(|b| *b == b'\n') {
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice::<VectorRecord>(line) {
            Ok(record) if record.created_at_ms >= cutoff_ms => {
                kept.extend_from_slice(line);
                kept.push(b'\n');
            }
            Ok(_) | Err(_) => dropped += 1,
        }
    }
    if dropped == 0 {
        return Ok(0);
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    tokio::fs::write(&tmp, &kept).await?;
    tokio::fs::rename(&tmp, path).await?;
    Ok(dropped)
}

/// Build query results as the JSON shape chat tools already expect
/// (`{"matches": [...]}`).
pub fn matches_json(matches: &[VectorMatch]) -> Value {
    json!({ "matches": matches })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(id: &str, vector: Vec<f32>, created_at_ms: i64) -> VectorRecord {
        VectorRecord {
            id: id.to_string(),
            vector,
            metadata: json!({"run_id": id, "text": format!("text for {id}")}),
            created_at_ms,
        }
    }

    #[test]
    fn collection_file_names_are_safe() {
        assert_eq!(collection_file_name("hyprrecal"), "hyprrecal");
        assert_eq!(collection_file_name("../etc/passwd"), "___etc_passwd");
        assert_eq!(collection_file_name("  "), "default");
        assert!(collection_file_name(&"a".repeat(200)).len() <= 64);
    }

    #[tokio::test]
    async fn upsert_and_query_rank_and_dedupe() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("vectors.jsonl");
        upsert_local(&path, &record("a", vec![1.0, 0.0, 0.0], 100))
            .await
            .unwrap();
        upsert_local(&path, &record("b", vec![0.0, 1.0, 0.0], 100))
            .await
            .unwrap();
        // Replace "a" with a vector closer to the query, which must supersede
        // the earlier record for the same id instead of duplicating it.
        upsert_local(&path, &record("a", vec![0.2, 1.0, 0.0], 200))
            .await
            .unwrap();
        let matches = query_local(&path, &[0.2, 1.0, 0.0], 5).unwrap();
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].id, "a");
        assert_eq!(matches[1].id, "b");
        assert_eq!(matches[0].metadata["run_id"], "a");
        assert!(matches[0].score >= matches[1].score);
    }

    #[test]
    fn malformed_lines_and_dimension_mismatches_are_ignored() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("vectors.jsonl");
        let good = serde_json::to_string(&record("a", vec![1.0, 0.0], 1)).unwrap();
        let wrong_dim = serde_json::to_string(&record("b", vec![1.0, 0.0, 0.0], 1)).unwrap();
        let non_finite = r#"{"id":"c","vector":[1.0,null],"metadata":{},"created_at_ms":1}"#;
        std::fs::write(
            &path,
            format!("{good}\nnot json\n{wrong_dim}\n{non_finite}\ntruncated"),
        )
        .unwrap();
        let matches = query_local(&path, &[1.0, 0.0], 8).unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].id, "a");
        assert!(
            query_local(&dir.path().join("missing"), &[1.0], 4)
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn prune_keeps_recent_records_and_removes_old() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("vectors.jsonl");
        upsert_local(&path, &record("old", vec![1.0], 100))
            .await
            .unwrap();
        upsert_local(&path, &record("new", vec![1.0], 500))
            .await
            .unwrap();
        assert_eq!(prune_local(&path, 300).await.unwrap(), 1);
        let matches = query_local(&path, &[1.0], 4).unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].id, "new");
        assert_eq!(prune_local(&path, 0).await.unwrap(), 0);
        assert_eq!(
            prune_local(&dir.path().join("missing"), 0).await.unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn metadata_text_is_bounded() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("vectors.jsonl");
        let mut rec = record("a", vec![1.0], 1);
        rec.metadata = json!({"text": "x".repeat(5000)});
        upsert_local(&path, &rec).await.unwrap();
        let matches = query_local(&path, &[1.0], 1).unwrap();
        assert_eq!(
            metadata_text(&matches[0].metadata).unwrap().chars().count(),
            MAX_METADATA_TEXT_CHARS
        );
    }
}
