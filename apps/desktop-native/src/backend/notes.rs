use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::PathBuf,
    sync::{Mutex, MutexGuard},
};

use crate::adapters::private_fs;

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
    /// Archived notes stay in the local store but are hidden from the chat
    /// tools and from the active notes list.
    #[serde(default)]
    pub archived: bool,
}

/// Serializes every read-modify-write of `notes.json` in this process (GUI
/// saves and chat tool calls run on different worker threads).
static NOTES_LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    NOTES_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

fn notes_path() -> PathBuf {
    crate::adapters::runtime::paths_from_env()
        .data_dir
        .join("notes.json")
}

fn load_notes_unlocked() -> Result<Vec<Note>> {
    let path = notes_path();
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let notes: Vec<Note> = serde_json::from_str(&raw).context("invalid notes.json")?;
    Ok(notes)
}

fn save_notes_unlocked(notes: &[Note]) -> Result<()> {
    let path = notes_path();
    let serialized = serde_json::to_vec_pretty(notes)?;
    private_fs::write_atomic(&path, &serialized)
}

pub fn load_notes() -> Result<Vec<Note>> {
    let _guard = lock();
    load_notes_unlocked()
}

pub fn upsert_note(mut note: Note) -> Result<Note> {
    let _guard = lock();
    let mut notes = load_notes_unlocked()?;
    let now = chrono::Utc::now().to_rfc3339();
    if note.id.trim().is_empty() {
        note.id = format!("note_{}", chrono::Utc::now().timestamp_millis());
        note.created_at.clone_from(&now);
        note.version = 1;
        if note.source.is_empty() {
            note.source = "gui".into();
        }
    } else if let Some(existing) = notes.iter().find(|n| n.id == note.id) {
        note.created_at.clone_from(&existing.created_at);
        note.version = existing.version + 1;
        if note.source.is_empty() {
            note.source.clone_from(&existing.source);
        }
    } else {
        if note.created_at.is_empty() {
            note.created_at.clone_from(&now);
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
    save_notes_unlocked(&notes)?;
    Ok(note)
}

/// Apply an optimistic-concurrency update for the chat tool: load, reject an
/// archived note, verify the expected version, apply the provided fields,
/// increment the version, and save while holding the notes lock so no
/// concurrent GUI/tool edit slips between check and write.
pub fn update_note_for_chat(
    id: &str,
    expected_version: u64,
    title: Option<&str>,
    content: Option<&str>,
) -> Result<Note> {
    let _guard = lock();
    let mut notes = load_notes_unlocked()?;
    let existing = notes
        .iter()
        .find(|note| note.id == id)
        .with_context(|| format!("no note with id '{id}'"))?;
    if existing.archived {
        bail!("note '{id}' is archived");
    }
    if existing.version != expected_version {
        bail!(
            "note version changed (model saw {expected_version}, current is {})",
            existing.version
        );
    }
    let mut updated = existing.clone();
    if let Some(title) = title {
        updated.title = title.to_string();
    }
    if let Some(content) = content {
        updated.content = content.to_string();
    }
    if updated.title.trim().is_empty() {
        updated.title = "Untitled note".into();
    }
    updated.version = existing.version + 1;
    updated.updated_at = chrono::Utc::now().to_rfc3339();
    notes.retain(|note| note.id != updated.id);
    notes.insert(0, updated.clone());
    save_notes_unlocked(&notes)?;
    Ok(updated)
}

pub fn set_archived(id: &str, archived: bool) -> Result<Note> {
    let _guard = lock();
    let mut notes = load_notes_unlocked()?;
    let existing = notes
        .iter()
        .find(|note| note.id == id)
        .with_context(|| format!("no note with id '{id}'"))?;
    let mut updated = existing.clone();
    updated.archived = archived;
    updated.version = existing.version + 1;
    updated.updated_at = chrono::Utc::now().to_rfc3339();
    notes.retain(|note| note.id != updated.id);
    notes.insert(0, updated.clone());
    save_notes_unlocked(&notes)?;
    Ok(updated)
}

pub fn delete_note(id: &str) -> Result<()> {
    let _guard = lock();
    let mut notes = load_notes_unlocked()?;
    notes.retain(|n| n.id != id);
    save_notes_unlocked(&notes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run `f` with `HYPRRECAL_DATA_DIR` pointing at a fresh temp directory.
    fn with_data_dir<T>(name: &str, f: impl FnOnce() -> T) -> T {
        let _guard = crate::backend::test_env::lock();
        let dir = std::env::temp_dir().join(format!(
            "hyprrecal-notes-test-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let previous = std::env::var_os("HYPRRECAL_DATA_DIR");
        // SAFETY: ENV_LOCK serializes env mutation within this test binary.
        unsafe { std::env::set_var("HYPRRECAL_DATA_DIR", &dir) };
        let result = f();
        match previous {
            Some(value) => {
                // SAFETY: ENV_LOCK is still held.
                unsafe { std::env::set_var("HYPRRECAL_DATA_DIR", value) };
            }
            None => {
                // SAFETY: ENV_LOCK is still held.
                unsafe { std::env::remove_var("HYPRRECAL_DATA_DIR") };
            }
        }
        let _ = fs::remove_dir_all(&dir);
        result
    }

    fn new_note(id: &str) -> Note {
        Note {
            id: id.into(),
            title: "v1".into(),
            content: "one".into(),
            project_id: None,
            created_at: String::new(),
            updated_at: String::new(),
            version: 1,
            source: "gui".into(),
            archived: false,
        }
    }

    #[test]
    fn versioned_update_requires_the_current_version() {
        with_data_dir("cas", || {
            let created = upsert_note(new_note("n1")).unwrap();
            assert_eq!(created.version, 1);

            let updated = update_note_for_chat("n1", 1, Some("v2"), Some("two")).unwrap();
            assert_eq!(updated.version, 2);
            assert_eq!(updated.title, "v2");
            assert_eq!(updated.content, "two");

            let stale = update_note_for_chat("n1", 1, Some("stale"), None)
                .unwrap_err()
                .to_string();
            assert!(stale.contains("version changed"), "{stale}");
            let notes = load_notes().unwrap();
            assert_eq!(notes[0].title, "v2");
            assert_eq!(notes[0].version, 2);
        });
    }

    #[test]
    fn corrupt_notes_file_is_never_overwritten() {
        with_data_dir("corrupt", || {
            let path = notes_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "{not valid json").unwrap();

            let error = upsert_note(new_note("n1")).unwrap_err().to_string();
            assert!(error.contains("invalid notes.json"), "{error}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "{not valid json");

            let error = delete_note("n1").unwrap_err().to_string();
            assert!(error.contains("invalid notes.json"), "{error}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "{not valid json");

            let error = update_note_for_chat("n1", 1, Some("v2"), None)
                .unwrap_err()
                .to_string();
            assert!(error.contains("invalid notes.json"), "{error}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "{not valid json");
        });
    }

    #[test]
    fn archiving_hides_a_note_without_deleting_it() {
        with_data_dir("archive", || {
            upsert_note(new_note("n1")).unwrap();
            let archived = set_archived("n1", true).unwrap();
            assert!(archived.archived);
            assert_eq!(archived.version, 2);
            let notes = load_notes().unwrap();
            assert_eq!(notes.len(), 1);
            assert!(notes[0].archived);
            let restored = set_archived("n1", false).unwrap();
            assert!(!restored.archived);
            assert_eq!(restored.version, 3);
            delete_note("n1").unwrap();
            assert!(load_notes().unwrap().is_empty());
        });
    }

    #[test]
    fn concurrent_updates_with_the_same_version_have_one_winner() {
        with_data_dir("race", || {
            upsert_note(new_note("n1")).unwrap();
            let handles: Vec<_> = (0..4)
                .map(|i| {
                    std::thread::spawn(move || {
                        update_note_for_chat("n1", 1, Some(&format!("edit-{i}")), None)
                    })
                })
                .collect();
            let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
            assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
            assert_eq!(results.iter().filter(|r| r.is_err()).count(), 3);
            assert_eq!(load_notes().unwrap()[0].version, 2);
        });
    }

    #[test]
    fn chat_updates_reject_archived_notes() {
        with_data_dir("chat-archived", || {
            upsert_note(new_note("n1")).unwrap();
            set_archived("n1", true).unwrap();
            let error = update_note_for_chat("n1", 2, Some("changed"), None)
                .unwrap_err()
                .to_string();
            assert!(error.contains("archived"), "{error}");
            let notes = load_notes().unwrap();
            assert_eq!(notes[0].title, "v1");
            assert_eq!(notes[0].version, 2);
            assert!(notes[0].archived);
        });
    }
}
