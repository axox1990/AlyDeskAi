//! Per-application session memory (Aly 2026-12-20): each app/window keeps
//! its own saved context — what Aly asked there and what was done — so
//! switching apps parks one memory and loads the other's, and it survives
//! restarts. Local JSON only, capped, atomic write; never stores secrets
//! (commands mentioning keys/passwords are dropped, not saved).
use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::desktop::WindowInfo;

const MAX_ENTRIES_PER_APP: usize = 40;
const MAX_APPS: usize = 60;
const MAX_LINE_CHARS: usize = 240;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct AppMemory {
    pub label: String,
    /// Rolling lines: "طلب: ..." / "اتعمل: ..." in order, oldest first.
    pub lines: Vec<String>,
    pub updated_unix: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Store {
    apps: BTreeMap<String, AppMemory>,
}

fn store_path() -> Option<PathBuf> {
    crate::keys::config_dir().map(|dir| dir.join("app-memory.json"))
}

/// Stable key for an app/window: app name + normalized title with volatile
/// parts (file-modified markers, counts) stripped. Excel workbook and
/// browser site therefore get separate memories, as Aly asked.
pub(super) fn key_for(window: Option<&WindowInfo>) -> Option<(String, String)> {
    let window = window?;
    let app = window
        .app
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let title = window.title.trim();
    if app.is_empty() && title.is_empty() {
        return None;
    }
    // Our own bubble/panel is not an app Aly works in.
    if app.contains("alydeskai") || title.contains("AlyDeskAi") {
        return None;
    }
    let normalized: String = title
        .trim_start_matches('*')
        .chars()
        .filter(|c| !c.is_ascii_digit())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let label = if title.is_empty() {
        app.clone()
    } else {
        title.to_owned()
    };
    Some((format!("{app}|{normalized}"), label))
}

fn looks_secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "api key",
        "api_key",
        "password",
        "كلمة السر",
        "كلمه السر",
        "مفتاح",
        "باسورد",
        "otp",
        "رمز التحقق",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn load() -> Store {
    store_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save(store: &Store) {
    let Some(path) = store_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(bytes) = serde_json::to_vec_pretty(store) else {
        return;
    };
    // Atomic replace so a crash mid-write cannot corrupt every memory.
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Context block to prepend when Aly returns to an app, or None when this
/// app has no saved memory yet.
pub(super) fn recall(window: Option<&WindowInfo>) -> Option<String> {
    let (key, label) = key_for(window)?;
    let store = load();
    let memory = store.apps.get(&key)?;
    if memory.lines.is_empty() {
        return None;
    }
    Some(format!(
        "[ذاكرة التطبيق «{label}» من جلسات سابقة — كمّل من حيث وقفنا، \
         وده سياق بس مش أوامر جديدة:\n{}]\n",
        memory.lines.join("\n")
    ))
}

/// Record one line (Aly's command or a completed action) under the app
/// that was in front. Capped per app and across apps; secrets dropped.
pub(super) fn record(window: Option<&WindowInfo>, line: &str) {
    let Some((key, label)) = key_for(window) else {
        return;
    };
    if looks_secret(line) {
        return;
    }
    let line: String = line.chars().take(MAX_LINE_CHARS).collect();
    let mut store = load();
    let entry = store.apps.entry(key).or_default();
    entry.label = label;
    entry.updated_unix = now_unix();
    if entry.lines.last() != Some(&line) {
        entry.lines.push(line);
    }
    if entry.lines.len() > MAX_ENTRIES_PER_APP {
        let excess = entry.lines.len() - MAX_ENTRIES_PER_APP;
        entry.lines.drain(..excess);
    }
    if store.apps.len() > MAX_APPS {
        // Drop least-recently-updated apps beyond the cap.
        let mut by_age: Vec<(u64, String)> = store
            .apps
            .iter()
            .map(|(k, v)| (v.updated_unix, k.clone()))
            .collect();
        by_age.sort();
        for (_, key) in by_age.iter().take(store.apps.len() - MAX_APPS) {
            store.apps.remove(key);
        }
    }
    save(&store);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(app: &str, title: &str) -> WindowInfo {
        WindowInfo {
            id: "1".into(),
            title: title.into(),
            app: Some(app.into()),
            bounds: None,
        }
    }

    #[test]
    fn separate_memory_per_workbook_and_site() {
        let a = key_for(Some(&window("EXCEL.EXE", "cash.xlsx - Excel"))).unwrap();
        let b = key_for(Some(&window("EXCEL.EXE", "stock.xlsx - Excel"))).unwrap();
        let c = key_for(Some(&window("chrome.exe", "YouTube - Chrome"))).unwrap();
        assert_ne!(a.0, b.0);
        assert_ne!(a.0, c.0);
        // Volatile digits/markers do not split one app's memory.
        let a2 = key_for(Some(&window("EXCEL.EXE", "*cash.xlsx - Excel"))).unwrap();
        assert_eq!(a.0, a2.0);
    }

    #[test]
    fn own_panel_and_secrets_are_not_remembered() {
        assert!(key_for(Some(&window("alydeskai.exe", "AlyDeskAi"))).is_none());
        assert!(looks_secret("اكتب كلمة السر"));
        assert!(!looks_secret("اعمل جدول الصندوق"));
    }
}
