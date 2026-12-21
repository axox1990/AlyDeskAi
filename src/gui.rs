//! Floating always-on-top GUI: a small bubble that expands into a chat
//! panel, so Aly can type commands, watch replies stream in, stop/resume
//! the session and answer gate confirmations without a console window.
//!
//! The Win32 implementation lives in [`windows`]; everything platform
//! independent (transcript building, status labels, expand/collapse and
//! submit decisions) lives here so it is unit-tested on any OS. Arabic
//! strings are stored in logical order and never reversed by hand: the
//! Win32 EDIT controls do bidi shaping themselves.

use std::fmt;

use crate::control::{ControlHandle, SessionState};

#[cfg(windows)]
mod settings;
#[cfg(windows)]
mod windows;

/// First-run API-key setup (blocking). Windows only; elsewhere keys
/// come from the environment / env file as before.
pub fn run_first_run_setup() {
    #[cfg(windows)]
    settings::run_blocking();
}

/// How the GUI should present voice input.
#[derive(Clone, Debug, Default)]
pub struct GuiOptions {
    /// `None` = voice input is available. `Some(note)` = voice is
    /// unavailable; the note is a human explanation shown in the panel
    /// (for example a missing `GEMINI_API_KEY`) and the mic is disabled.
    pub voice_note: Option<String>,
    /// Active provider + fallbacks, e.g. "Gemini ← NVIDIA عند نفاد الحصة".
    pub provider_note: Option<String>,
}

/// The GUI could not start or died unexpectedly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuiError(pub String);

impl fmt::Display for GuiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GuiError {}

/// Run the floating GUI until the user closes it. Returns `Ok(())` on a
/// clean close (the ✕ button); the session itself is left running for the
/// caller to stop or keep.
pub async fn run_gui(control: ControlHandle, options: GuiOptions) -> Result<(), GuiError> {
    #[cfg(windows)]
    {
        windows::run(control, options).await
    }
    #[cfg(not(windows))]
    {
        let _ = (control, options);
        Err(GuiError(
            "The floating GUI is Windows-only for now; use `alydeskai run` on this platform."
                .to_string(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Pure logic (unit-tested on Linux; used by the Win32 layer on Windows).
// On non-Windows builds only the tests reference it.
// ---------------------------------------------------------------------------

/// Arabic status label for the panel title line and bubble tooltip text.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn status_label(state: SessionState) -> &'static str {
    match state {
        SessionState::Ready => "جاهز",
        SessionState::Listening => "بيسمعك",
        SessionState::Running => "شغال",
        SessionState::Paused => "واقف — إنت المتحكم",
        SessionState::Editing => "بيكتب",
        SessionState::Reviewing => "مستني تأكيدك",
        SessionState::Terminated => "اتوقف",
    }
}

/// Full title line. While the mic is live it says so plainly, because that
/// is the one state Aly must never have to guess about.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn title_line(state: SessionState, voice_available: bool) -> String {
    if state == SessionState::Listening && voice_available {
        "🎙 الصوت شغال — اتكلم".to_string()
    } else {
        format!("AlyDeskAi — {}", status_label(state))
    }
}

/// Bubble / accent colour per state, as `(r, g, b)`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn status_rgb(state: SessionState) -> (u8, u8, u8) {
    match state {
        SessionState::Ready => (52, 199, 123),
        SessionState::Listening => (64, 156, 255),
        SessionState::Running => (245, 176, 65),
        SessionState::Paused => (235, 87, 87),
        SessionState::Editing => (171, 110, 214),
        SessionState::Reviewing => (255, 107, 53),
        SessionState::Terminated => (120, 124, 133),
    }
}

/// Initial transcript: how the widget works, the voice situation, and the
/// data disclosure (double-click launch hides the console, so this panel
/// is where Aly reads it).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn welcome_text(voice_note: Option<&str>, provider_note: Option<&str>) -> String {
    // Short by design (Aly 2026-12-21: the old 10-line manual filled
    // the panel and clipped at both edges). Disclosure stays: this
    // panel is where Aly reads it. Latin runs are bidi-isolated so
    // spaces/punctuation do not jump sides in the RTL EDIT control.
    let mut text = String::from("أهلاً بيك 👋 أنا AlyDeskAi. اكتب أو اتكلم وأنا أنفذ.\n");
    if let Some(provider) = provider_note {
        text.push_str(&format!("النموذج: {}\n", isolate_ltr(provider)));
    }
    match voice_note {
        None => text.push_str("🎙 الصوت شغال، دوس 🎙 عشان توقفه. ⏹ إيقاف بيوقفني فورًا.\n"),
        Some(note) => text.push_str(&format!("🎙 الصوت مش متاح: {note}\n")),
    }
    text.push_str(&format!(
        "تنبيه: أوامرك ولقطات الشاشة بتتبعت للنموذج المختار. ملف التشخيص: {}\n",
        isolate_ltr(&crate::diag::log_path_display())
    ));
    text
}

/// Wrap a Latin run in Unicode bidi isolates (FSI..PDI) so an RTL
/// paragraph cannot glue it to neighbouring Arabic or move its
/// spaces/punctuation to the wrong side ("AlyDeskAiBrave").
pub(crate) fn isolate_ltr(s: &str) -> String {
    format!("\u{2066}{s}\u{2069}")
}

/// Builds the conversation transcript and hands back the exact chunk to
/// append to the EDIT control for each event, so the GUI never has to
/// rewrite (and flicker) the whole text. A streaming reply is prefixed
/// with `AlyDeskAi: ` once per turn.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct Transcript {
    text: String,
    reply_open: bool,
    user_open: bool,
}

/// Keep at most this many bytes of history; older lines are dropped from
/// the front so a long session cannot grow the EDIT control without bound.
const TRANSCRIPT_CAP: usize = 256 * 1024;

#[cfg_attr(not(windows), allow(dead_code))]
impl Transcript {
    pub(crate) fn new(welcome: String) -> Self {
        Self {
            text: welcome,
            reply_open: false,
            user_open: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    fn line_start(&self) -> &'static str {
        if self.text.is_empty() || self.text.ends_with('\n') {
            ""
        } else {
            "\n"
        }
    }

    /// Streaming deltas often arrive without the joining space,
    /// gluing Arabic to Latin ("AlyDeskAiموقع"). Insert it when both
    /// sides are word characters.
    fn spaced(&self, delta: &str) -> String {
        let prev = self.text.chars().last();
        let next = delta.chars().next();
        if prev.is_some_and(|c| c.is_alphanumeric()) && next.is_some_and(|c| c.is_alphanumeric()) {
            format!(" {delta}")
        } else {
            delta.to_string()
        }
    }

    fn commit(&mut self, chunk: String) -> String {
        self.text.push_str(&chunk);
        if self.text.len() > TRANSCRIPT_CAP {
            let mut cut = self.text.len() - TRANSCRIPT_CAP / 2;
            while !self.text.is_char_boundary(cut) {
                cut += 1;
            }
            // Prefer cutting at a line boundary so no half-line remains.
            if let Some(pos) = self.text[cut..].find('\n') {
                cut += pos + 1;
            }
            self.text.drain(..cut);
        }
        chunk
    }

    /// A command Aly typed. Ends any reply still streaming.
    pub(crate) fn user(&mut self, text: &str) -> String {
        let chunk = format!("{}إنت: {text}\n", self.line_start());
        self.reply_open = false;
        self.user_open = false;
        self.commit(chunk)
    }

    /// One streaming delta of Aly's own spoken words (input transcription).
    pub(crate) fn user_delta(&mut self, delta: &str) -> String {
        let chunk = if self.user_open {
            self.spaced(delta)
        } else {
            self.user_open = true;
            self.reply_open = false;
            format!("{}إنت: {delta}", self.line_start())
        };
        self.commit(chunk)
    }

    /// One streaming delta of the model's reply.
    pub(crate) fn reply_delta(&mut self, delta: &str) -> String {
        let chunk = if self.reply_open {
            self.spaced(delta)
        } else {
            self.reply_open = true;
            self.user_open = false;
            format!("{}{}: {delta}", self.line_start(), isolate_ltr("AlyDeskAi"))
        };
        self.commit(chunk)
    }

    /// The current reply turn is over (state settled back to
    /// Ready/Listening/Paused, or a note/error/user line interrupts it).
    pub(crate) fn end_reply(&mut self) -> String {
        if !self.reply_open && !self.user_open {
            return String::new();
        }
        self.reply_open = false;
        self.user_open = false;
        let chunk = self.line_start().to_string();
        self.commit(chunk)
    }

    /// A standalone note line (not from Aly, not from the model).
    pub(crate) fn note(&mut self, text: &str) -> String {
        // `end_reply` commits its own chunk; commit only the note line
        // itself, but hand back both so the GUI appends them together.
        let mut chunk = self.end_reply();
        let rest = format!("{}{text}\n", self.line_start());
        self.commit(rest.clone());
        chunk.push_str(&rest);
        chunk
    }

    /// An error event from the session.
    pub(crate) fn error(&mut self, error: &str) -> String {
        self.note(&format!("⚠ {error}"))
    }
}

/// Expand/collapse state of the bubble/panel.
///
/// Rules: hover or click expands; leaving collapses after a grace period
/// unless pinned, a review confirmation is pending, or the input box
/// contains text. Clicking the bubble expands *and* pins; the panel has a
/// pin toggle. A review always expands and blocks collapsing until it is
/// answered or expires.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Panel {
    pub expanded: bool,
    pub pinned: bool,
    pub review_pending: bool,
    pub input_has_text: bool,
    /// Paused/Terminated: panel is force-expanded and held open so a
    /// collapsed bubble can never hide a dead session.
    pub attention_pending: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Panel {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Mouse entered the bubble. Returns whether `expanded` changed.
    pub(crate) fn hover(&mut self) -> bool {
        let was = self.expanded;
        self.expanded = true;
        !was
    }

    /// Plain click (no drag) on the collapsed bubble: expand and pin so
    /// the panel stays while Aly types.
    pub(crate) fn click_bubble(&mut self) -> bool {
        let was = self.expanded;
        self.expanded = true;
        self.pinned = true;
        !was
    }

    /// Pin toggle inside the panel. Unpinning does not collapse on the
    /// spot; the next mouse-leave grace check decides.
    pub(crate) fn toggle_pin(&mut self) {
        self.pinned = !self.pinned;
        if self.pinned {
            self.expanded = true;
        }
    }

    /// The mouse has been outside for the grace period. Collapses unless
    /// something must keep the panel open. Returns whether it collapsed.
    pub(crate) fn leave_grace_elapsed(&mut self) -> bool {
        if !self.expanded
            || self.pinned
            || self.review_pending
            || self.attention_pending
            || self.input_has_text
        {
            return false;
        }
        self.expanded = false;
        true
    }

    /// A gate confirmation is waiting: force the panel open.
    /// Returns whether `expanded` changed.
    pub(crate) fn review_started(&mut self) -> bool {
        self.review_pending = true;
        let was = self.expanded;
        self.expanded = true;
        !was
    }

    pub(crate) fn review_cleared(&mut self) {
        self.review_pending = false;
    }

    /// Session paused/terminated: force the panel open and hold it.
    /// Returns whether `expanded` changed.
    pub(crate) fn attention_started(&mut self) -> bool {
        self.attention_pending = true;
        let was = self.expanded;
        self.expanded = true;
        !was
    }

    pub(crate) fn attention_cleared(&mut self) {
        self.attention_pending = false;
    }

    pub(crate) fn set_input_has_text(&mut self, has_text: bool) {
        self.input_has_text = has_text;
    }
}

/// What a typed submit should do, given the session state.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubmitAction {
    /// Send it; resume first when Aly had paused/edited (typing a command
    /// is itself the instruction to go again).
    Send { resume_first: bool },
    /// A confirmation is pending; show a note instead of submitting.
    BlockedReviewing,
    /// The session is over; show a note instead of submitting.
    BlockedTerminated,
    /// Nothing but whitespace; do nothing.
    Empty,
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn submit_action(state: SessionState, text: &str) -> SubmitAction {
    if text.trim().is_empty() {
        return SubmitAction::Empty;
    }
    match state {
        SessionState::Paused | SessionState::Editing => SubmitAction::Send { resume_first: true },
        SessionState::Reviewing => SubmitAction::BlockedReviewing,
        SessionState::Terminated => SubmitAction::BlockedTerminated,
        SessionState::Ready | SessionState::Listening | SessionState::Running => {
            SubmitAction::Send {
                resume_first: false,
            }
        }
    }
}

/// What clicking the mic button should do.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MicAction {
    /// Mic is live: stop listening (pause, Aly takes control).
    Pause,
    /// Paused/editing: start listening again.
    Resume,
    /// Voice unavailable, or a state where toggling makes no sense.
    None,
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn mic_action(state: SessionState, voice_available: bool) -> MicAction {
    if !voice_available {
        return MicAction::None;
    }
    match state {
        SessionState::Listening => MicAction::Pause,
        // Ready too: capture may have died or never started, and the mic
        // button must restart it instead of doing nothing.
        SessionState::Paused | SessionState::Editing | SessionState::Ready => MicAction::Resume,
        _ => MicAction::None,
    }
}

/// Whether the Resume button should be enabled.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn resume_enabled(state: SessionState) -> bool {
    matches!(state, SessionState::Paused | SessionState::Editing)
}

/// Whether a state change ends the streaming reply turn.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn ends_reply(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::Ready
            | SessionState::Listening
            | SessionState::Paused
            | SessionState::Terminated
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_labels_cover_every_state() {
        assert_eq!(status_label(SessionState::Ready), "جاهز");
        assert_eq!(status_label(SessionState::Listening), "بيسمعك");
        assert_eq!(status_label(SessionState::Running), "شغال");
        assert_eq!(status_label(SessionState::Paused), "واقف — إنت المتحكم");
        assert_eq!(status_label(SessionState::Editing), "بيكتب");
        assert_eq!(status_label(SessionState::Reviewing), "مستني تأكيدك");
        assert_eq!(status_label(SessionState::Terminated), "اتوقف");
    }

    #[test]
    fn title_line_calls_out_a_live_mic() {
        assert_eq!(
            title_line(SessionState::Listening, true),
            "🎙 الصوت شغال — اتكلم"
        );
        assert_eq!(
            title_line(SessionState::Listening, false),
            "AlyDeskAi — بيسمعك"
        );
        assert_eq!(title_line(SessionState::Ready, true), "AlyDeskAi — جاهز");
    }

    #[test]
    fn welcome_explains_voice_stop_no_confirmations_and_disclosure() {
        let with_voice = welcome_text(None, None);
        assert!(with_voice.contains("الصوت شغال"));
        assert!(with_voice.contains("إيقاف"));
        assert!(
            with_voice.chars().count() < 400,
            "welcome stays short: {with_voice}"
        );
        assert!(with_voice.contains("لقطات الشاشة بتتبعت للنموذج المختار"));

        assert!(with_voice.contains("alydeskai.log"), "{with_voice}");

        let without_voice = welcome_text(Some("مفتاح GEMINI_API_KEY مش موجود"), None);
        assert!(without_voice.contains("الصوت مش متاح: مفتاح GEMINI_API_KEY مش موجود"));
        assert!(!without_voice.contains("الصوت شغال: اتكلم"));
        // Disclosure is present either way.
        assert!(without_voice.contains("لقطات الشاشة بتتبعت"));
    }

    #[test]
    fn transcript_prefixes_each_reply_turn_once() {
        let mut t = Transcript::new(String::new());
        assert_eq!(t.user("افتح الإكسل"), "إنت: افتح الإكسل\n");
        assert_eq!(t.reply_delta("تمام، "), "\u{2066}AlyDeskAi\u{2069}: تمام، ");
        assert_eq!(t.reply_delta("فتحته."), "فتحته.");
        assert_eq!(t.end_reply(), "\n");
        assert_eq!(t.end_reply(), "");
        // Next turn gets its own prefix.
        assert_eq!(
            t.reply_delta("حاجة تانية؟"),
            "\u{2066}AlyDeskAi\u{2069}: حاجة تانية؟"
        );
        assert_eq!(
            t.text(),
            "إنت: افتح الإكسل\n\u{2066}AlyDeskAi\u{2069}: تمام، فتحته.\n\u{2066}AlyDeskAi\u{2069}: حاجة تانية؟"
        );
    }

    #[test]
    fn transcript_notes_and_errors_break_the_reply() {
        let mut t = Transcript::new("أهلاً\n".to_string());
        assert_eq!(t.reply_delta("بشتغل"), "\u{2066}AlyDeskAi\u{2069}: بشتغل");
        assert_eq!(t.error("حصلت مشكلة"), "\n⚠ حصلت مشكلة\n");
        assert_eq!(t.note("ملحوظة"), "ملحوظة\n");
        // A user line mid-reply starts cleanly on its own line.
        assert_eq!(t.reply_delta("لسه"), "\u{2066}AlyDeskAi\u{2069}: لسه");
        assert_eq!(t.user("وقف"), "\nإنت: وقف\n");
        assert_eq!(
            t.text(),
            "أهلاً\n\u{2066}AlyDeskAi\u{2069}: بشتغل\n⚠ حصلت مشكلة\nملحوظة\n\u{2066}AlyDeskAi\u{2069}: لسه\nإنت: وقف\n"
        );
    }

    #[test]
    fn transcript_reply_ending_with_newline_adds_no_blank_line() {
        let mut t = Transcript::new(String::new());
        t.reply_delta("خلصت\n");
        assert_eq!(t.end_reply(), "");
        assert_eq!(t.note("تمام"), "تمام\n");
    }

    #[test]
    fn transcript_history_is_capped() {
        let mut t = Transcript::new(String::new());
        for _ in 0..2000 {
            t.note(&"سطر طويل للتجربة ".repeat(20));
        }
        assert!(t.text().len() <= TRANSCRIPT_CAP);
        assert!(t.text().ends_with('\n'));
    }

    #[test]
    fn panel_hover_expands_and_leave_collapses() {
        let mut p = Panel::new();
        assert!(!p.expanded);
        assert!(p.hover());
        assert!(p.expanded);
        assert!(!p.hover(), "already expanded: no change");
        assert!(p.leave_grace_elapsed());
        assert!(!p.expanded);
        assert!(!p.leave_grace_elapsed(), "already collapsed");
    }

    #[test]
    fn panel_click_pins_and_pin_blocks_collapse() {
        let mut p = Panel::new();
        assert!(p.click_bubble());
        assert!(p.expanded && p.pinned);
        assert!(!p.leave_grace_elapsed());
        assert!(p.expanded);
        p.toggle_pin();
        assert!(!p.pinned);
        assert!(p.expanded, "unpinning does not collapse on the spot");
        assert!(p.leave_grace_elapsed());
    }

    #[test]
    fn panel_review_and_input_text_block_collapse() {
        let mut p = Panel::new();
        assert!(p.review_started(), "review forces the panel open");
        assert!(!p.leave_grace_elapsed());
        p.review_cleared();
        p.set_input_has_text(true);
        assert!(!p.leave_grace_elapsed(), "typed text keeps it open");
        p.set_input_has_text(false);
        assert!(p.leave_grace_elapsed());
    }

    #[test]
    fn panel_attention_force_expands_and_holds_open() {
        let mut p = Panel::new();
        assert!(!p.expanded);
        assert!(p.attention_started(), "pause/terminate forces it open");
        assert!(p.expanded);
        assert!(!p.leave_grace_elapsed(), "held open while paused/dead");
        p.attention_cleared();
        assert!(p.leave_grace_elapsed());
    }

    #[test]
    fn submit_decisions_follow_state() {
        assert_eq!(
            submit_action(SessionState::Ready, "افتح"),
            SubmitAction::Send {
                resume_first: false
            }
        );
        assert_eq!(
            submit_action(SessionState::Listening, "افتح"),
            SubmitAction::Send {
                resume_first: false
            }
        );
        assert_eq!(
            submit_action(SessionState::Running, "افتح"),
            SubmitAction::Send {
                resume_first: false
            }
        );
        assert_eq!(
            submit_action(SessionState::Paused, "افتح"),
            SubmitAction::Send { resume_first: true }
        );
        assert_eq!(
            submit_action(SessionState::Editing, "افتح"),
            SubmitAction::Send { resume_first: true }
        );
        assert_eq!(
            submit_action(SessionState::Reviewing, "افتح"),
            SubmitAction::BlockedReviewing
        );
        assert_eq!(
            submit_action(SessionState::Terminated, "افتح"),
            SubmitAction::BlockedTerminated
        );
        assert_eq!(
            submit_action(SessionState::Ready, "   "),
            SubmitAction::Empty
        );
        assert_eq!(submit_action(SessionState::Paused, ""), SubmitAction::Empty);
    }

    #[test]
    fn mic_toggle_decisions() {
        assert_eq!(mic_action(SessionState::Listening, true), MicAction::Pause);
        assert_eq!(mic_action(SessionState::Paused, true), MicAction::Resume);
        assert_eq!(mic_action(SessionState::Editing, true), MicAction::Resume);
        // Ready = capture died/never started: mic button restarts it.
        assert_eq!(mic_action(SessionState::Ready, true), MicAction::Resume);
        assert_eq!(mic_action(SessionState::Running, true), MicAction::None);
        assert_eq!(mic_action(SessionState::Terminated, true), MicAction::None);
        assert_eq!(mic_action(SessionState::Listening, false), MicAction::None);
        assert_eq!(mic_action(SessionState::Paused, false), MicAction::None);
    }

    #[test]
    fn resume_and_reply_end_states() {
        assert!(resume_enabled(SessionState::Paused));
        assert!(resume_enabled(SessionState::Editing));
        assert!(!resume_enabled(SessionState::Ready));
        assert!(!resume_enabled(SessionState::Terminated));

        assert!(ends_reply(SessionState::Ready));
        assert!(ends_reply(SessionState::Listening));
        assert!(ends_reply(SessionState::Paused));
        assert!(ends_reply(SessionState::Terminated));
        assert!(!ends_reply(SessionState::Running));
        assert!(!ends_reply(SessionState::Reviewing));
        assert!(!ends_reply(SessionState::Editing));
    }
}
