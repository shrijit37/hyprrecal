use anyhow::{Context, Result};
use hyprrecal_daemon::config::Config;
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    pub id: String,
    pub title: String,
    pub content: String,
    pub project_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub version: u64,
    pub source: String,
}

fn notes_path() -> PathBuf {
    Config::data_dir().join("notes.json")
}

pub fn load_notes() -> Result<Vec<Note>> {
    let path = notes_path();
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let notes: Vec<Note> = serde_json::from_str(&raw).context("invalid notes.json")?;
    Ok(notes)
}

pub fn save_notes(notes: &[Note]) -> Result<()> {
    let path = notes_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, serde_json::to_string_pretty(notes)?)?;
    fs::rename(tmp, path)?;
    Ok(())
}

pub fn upsert_note(mut note: Note) -> Result<Note> {
    let mut notes = load_notes().unwrap_or_default();
    let now = chrono::Utc::now().to_rfc3339();
    if note.id.trim().is_empty() {
        note.id = format!("note_{}", chrono::Utc::now().timestamp_millis());
        note.created_at = now.clone();
        note.version = 1;
        if note.source.is_empty() {
            note.source = "gui".into();
        }
    } else if let Some(existing) = notes.iter().find(|n| n.id == note.id) {
        note.created_at = existing.created_at.clone();
        note.version = existing.version + 1;
        if note.source.is_empty() {
            note.source = existing.source.clone();
        }
    } else {
        if note.created_at.is_empty() {
            note.created_at = now.clone();
        }
        if note.version == 0 {
            note.version = 1;
        }
        if note.source.is_empty() {
            note.source = "gui".into();
        }
    }
    note.updated_at = now;
    if note.title.trim().is_empty() {
        note.title = "Untitled note".into();
    }
    notes.retain(|n| n.id != note.id);
    notes.insert(0, note.clone());
    save_notes(&notes)?;
    Ok(note)
}

pub fn delete_note(id: &str) -> Result<()> {
    let mut notes = load_notes().unwrap_or_default();
    notes.retain(|n| n.id != id);
    save_notes(&notes)?;
    Ok(())
}
