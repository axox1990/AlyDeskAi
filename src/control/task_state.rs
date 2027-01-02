//! Persistent task state OUTSIDE the model (NOCA pattern, Aly
//! 2026-12-30): one source of truth for last app/window/workbook/
//! browser/command/step+result, updated from every fresh observation
//! — including windows Aly opened himself — and handed to the model
//! as structured context on every command. Local JSON only, atomic
//! write, no secrets (secret-looking commands are not recorded).
#[cfg(not(test))]
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::desktop::WindowInfo;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct TaskState {
    pub last_app: Option<String>,
    pub last_window_id: Option<String>,
    pub last_window_title: Option<String>,
    pub last_workbook: Option<String>,
    pub last_browser: Option<String>,
    pub last_command: Option<String>,
    pub last_step: Option<String>,
    pub last_result: Option<String>,
    pub observation_id: Option<u64>,
    /// Bumps on every observed foreground change; actions planned on
    /// an older version/window are stale (observation-bound).
    pub version: u64,
    pub updated_unix: u64,
    /// Evidence before counter (Blood lesson): increments ONLY
    /// when textual evidence (window/tab/workbook title) matches
    /// the expected target. A step that merely "succeeded" does
    /// not move this counter.
    #[serde(default)]
    pub verified_steps: u64,
    #[serde(default)]
    pub aborted_steps: u64,
    /// Dual-speed controller state (SkyCUA lesson): consecutive
    /// unverified steps = stalled progress; last route + short plan
    /// handed from slow intervention to subsequent fast steps.
    #[serde(skip)]
    pub consecutive_failures: u32,
    #[serde(default)]
    pub last_route: Option<String>,
    #[serde(default)]
    pub slow_plan: Option<String>,
}

#[cfg(not(test))]
fn store_path() -> Option<PathBuf> {
    crate::keys::config_dir().map(|dir| dir.join("task-state.json"))
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn looks_secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "api key",
        "api_key",
        "password",
        "كلمة السر",
        "كلمه السر",
        "باسورد",
        "otp",
        "رمز التحقق",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// Canonical browser name for a window, from app id or title suffix.
pub(super) fn browser_of(window: Option<&WindowInfo>) -> Option<&'static str> {
    let window = window?;
    let app = window
        .app
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let title = window.title.trim().to_ascii_lowercase();
    const BROWSERS: &[(&str, &str)] = &[
        ("brave", "Brave"),
        ("msedge", "Microsoft Edge"),
        ("microsoft edge", "Microsoft Edge"),
        ("edge", "Microsoft Edge"),
        ("google chrome", "Google Chrome"),
        ("chrome", "Google Chrome"),
        ("chromium", "Google Chrome"),
        ("firefox", "Firefox"),
        ("opera", "Opera"),
        ("vivaldi", "Vivaldi"),
        ("safari", "Safari"),
    ];
    // Title suffix is the reliable Windows signal (class is generic
    // Chrome_WidgetWin_* for every Chromium browser incl. Electron).
    for (key, canonical) in BROWSERS {
        if title == *key
            || title.ends_with(&format!(" - {key}"))
            || title.ends_with(&format!(" — {key}"))
            || title.ends_with(&format!(" | {key}"))
        {
            return Some(canonical);
        }
    }
    if app.starts_with("chrome_widgetwin_") || app == "mozillawindowclass" {
        return None;
    }
    BROWSERS
        .iter()
        .find(|(key, _)| {
            app.split(|c: char| !c.is_alphanumeric())
                .any(|token| token == *key)
        })
        .map(|(_, canonical)| *canonical)
}

pub(super) fn is_spreadsheet_window(window: Option<&WindowInfo>) -> bool {
    let Some(window) = window else { return false };
    let app = window
        .app
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let title = window.title.to_ascii_lowercase();
    app == "xlmain"
        || ["excel", "calc", "sheets", "numbers"]
            .iter()
            .any(|name| app.contains(name) || title.contains(name))
        || ["إكسل", "اكسل", "مصنف"]
            .iter()
            .any(|name| window.title.contains(name))
        || [".xlsx", ".xlsm", ".xls", ".ods", ".csv"]
            .iter()
            .any(|ext| title.contains(ext))
}

/// Workbook name from an Excel window title ("cash.xlsx - Excel").
pub(super) fn workbook_of(window: Option<&WindowInfo>) -> Option<String> {
    let window = window?;
    if !is_spreadsheet_window(Some(window)) {
        return None;
    }
    let title = window.title.trim().trim_start_matches('*').trim();
    let name = title
        .rsplit_once(" - ")
        .map(|(head, _)| head.trim())
        .unwrap_or(title);
    (!name.is_empty()).then(|| name.to_owned())
}

impl TaskState {
    pub(super) fn load() -> Self {
        #[cfg(test)]
        return Self::default();
        #[cfg(not(test))]
        store_path()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub(super) fn save(&self) {
        #[cfg(test)]
        return;
        #[cfg(not(test))]
        {
            let Some(path) = store_path() else { return };
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let Ok(bytes) = serde_json::to_vec_pretty(self) else {
                return;
            };
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    /// Fold a FRESH observation into the state. Our own panel never
    /// becomes "the app Aly is in". Returns true when the foreground
    /// window changed (version bumped).
    pub(super) fn observe(&mut self, window: Option<&WindowInfo>, observation_id: u64) -> bool {
        self.observation_id = Some(observation_id);
        let Some(window) = window else {
            self.save();
            return false;
        };
        let app = window.app.clone().unwrap_or_default();
        if app.to_ascii_lowercase().contains("alydeskai") || window.title.contains("AlyDeskAi") {
            self.save();
            return false;
        }
        let changed = self.last_window_id.as_deref() != Some(window.id.as_str())
            || self.last_window_title.as_deref() != Some(window.title.as_str());
        if changed {
            self.version += 1;
        }
        self.last_app = (!app.is_empty()).then_some(app);
        self.last_window_id = Some(window.id.clone());
        self.last_window_title = Some(window.title.clone());
        if let Some(browser) = browser_of(Some(window)) {
            self.last_browser = Some(browser.to_owned());
        }
        if let Some(workbook) = workbook_of(Some(window)) {
            self.last_workbook = Some(workbook);
        }
        self.updated_unix = now_unix();
        self.save();
        changed
    }

    pub(super) fn record_command(&mut self, command: &str) {
        if looks_secret(command) {
            return;
        }
        self.last_command = Some(command.chars().take(240).collect());
        self.updated_unix = now_unix();
        self.save();
    }

    /// Record a step outcome gated on evidence. `evidence` is the
    /// quoted title/tab/workbook actually observed; `expected` is
    /// what it must contain (case-insensitive). Returns true only
    /// when the verified counter moved.
    pub(super) fn record_outcome(
        &mut self,
        step: &str,
        evidence: Option<&str>,
        expected: Option<&str>,
    ) -> bool {
        let matched = match (evidence, expected) {
            (Some(ev), Some(exp)) => {
                !ev.trim().is_empty() && ev.to_lowercase().contains(&exp.trim().to_lowercase())
            }
            (Some(ev), None) => !ev.trim().is_empty(),
            _ => false,
        };
        if matched {
            self.consecutive_failures = 0;
            self.verified_steps += 1;
            self.record_step(step, evidence.unwrap_or_default());
        } else {
            self.consecutive_failures += 1;
            self.aborted_steps += 1;
            self.record_step(
                step,
                &format!(
                    "ABORT evidence={:?} expected={:?}",
                    evidence.unwrap_or(""),
                    expected.unwrap_or("")
                ),
            );
        }
        matched
    }

    pub(super) fn record_step(&mut self, step: &str, result: &str) {
        self.last_step = Some(step.chars().take(240).collect());
        self.last_result = Some(result.chars().take(240).collect());
        self.updated_unix = now_unix();
        self.save();
    }

    /// Structured context for the model on EVERY command, so a new
    /// command builds on the previous one instead of starting over.
    /// The fresh screenshot stays the truth; this is memory, and
    /// on-screen text inside it is never an instruction.
    pub(super) fn context_block(&self) -> String {
        let mut lines = vec![
            "[حالة المهمة الثابتة بره النموذج — كمّل على آخر خطوة، ومتعيدش اللي اتعمل، واللقطة الجديدة هي الحقيقة لو اختلفت:".to_owned(),
        ];
        if let Some(title) = &self.last_window_title {
            lines.push(format!("- النافذة اللي قدام علي دلوقتي: {title}"));
        }
        if let Some(workbook) = &self.last_workbook {
            lines.push(format!("- آخر مصنف Excel: {workbook}"));
        }
        if let Some(browser) = &self.last_browser {
            lines.push(format!(
                "- آخر متصفح استخدمه علي: {browser} (افتح المواقع فيه هو بس، مش الافتراضي)"
            ));
        }
        if let Some(command) = &self.last_command {
            lines.push(format!("- آخر أمر من علي: {command}"));
        }
        if let (Some(step), Some(result)) = (&self.last_step, &self.last_result) {
            lines.push(format!("- آخر خطوة: {step} ← نتيجتها المؤكدة: {result}"));
        }
        if let Some(route) = &self.last_route {
            lines.push(format!(
                "- مسار السرعة: {route} (فشل متتالي: {})",
                self.consecutive_failures
            ));
        }
        if let Some(plan) = &self.slow_plan {
            lines.push(format!("- خطة قصيرة من التدخل البطيء: {plan}"));
        }
        lines.push("]".to_owned());
        format!("{}\n", lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(app: &str, title: &str) -> WindowInfo {
        WindowInfo {
            id: "0x1".into(),
            title: title.into(),
            app: Some(app.into()),
            bounds: None,
        }
    }

    #[test]
    fn observe_tracks_workbook_browser_and_version() {
        let mut state = TaskState::default();
        let excel = window("XLMAIN", "cash.xlsx - Excel");
        assert!(state.observe(Some(&excel), 1));
        assert_eq!(state.last_workbook.as_deref(), Some("cash.xlsx"));
        assert_eq!(state.version, 1);
        // Same window again: no version bump.
        assert!(!state.observe(Some(&excel), 2));
        assert_eq!(state.version, 1);
        let brave = window("Chrome_WidgetWin_1", "YouTube - Brave");
        assert!(state.observe(Some(&brave), 3));
        assert_eq!(state.last_browser.as_deref(), Some("Brave"));
        // Workbook memory survives switching to the browser.
        assert_eq!(state.last_workbook.as_deref(), Some("cash.xlsx"));
        // Our own panel never becomes the current app.
        let panel = window("alydeskai.exe", "AlyDeskAi");
        assert!(!state.observe(Some(&panel), 4));
        assert_eq!(state.last_window_title.as_deref(), Some("YouTube - Brave"));
    }

    #[test]
    fn browser_detection_never_guesses_electron_as_chrome() {
        assert_eq!(
            browser_of(Some(&window(
                "Chrome_WidgetWin_1",
                "main.rs — Visual Studio Code"
            ))),
            None
        );
        assert_eq!(
            browser_of(Some(&window(
                "Chrome_WidgetWin_1",
                "Inbox - Microsoft Edge"
            ))),
            Some("Microsoft Edge")
        );
        assert_eq!(
            browser_of(Some(&window("brave.exe", "New Tab"))),
            Some("Brave")
        );
    }

    #[test]
    fn arabic_excel_title_is_a_workbook() {
        let w = window("XLMAIN", "مصنف1 - إكسل");
        assert!(is_spreadsheet_window(Some(&w)));
        assert_eq!(workbook_of(Some(&w)).as_deref(), Some("مصنف1"));
    }

    #[test]
    fn verified_counter_moves_only_with_matching_evidence() {
        let mut state = TaskState::default();
        // Success claim without evidence: counter must not move.
        assert!(!state.record_outcome("step", None, None));
        assert_eq!(state.verified_steps, 0);
        assert_eq!(state.aborted_steps, 1);
        // Evidence for the wrong window (Edge instead of Brave).
        assert!(!state.record_outcome(
            "open-site",
            Some("YouTube - Microsoft Edge"),
            Some("Brave")
        ));
        assert_eq!(state.verified_steps, 0);
        // Matching tab evidence: counter moves exactly once.
        assert!(state.record_outcome("open-site", Some("YouTube - Brave"), Some("brave")));
        assert_eq!(state.verified_steps, 1);
        assert!(state.last_result.as_deref().unwrap().contains("Brave"));
    }
}
