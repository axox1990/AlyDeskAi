//! Append-only diagnostics log for field debugging.
//!
//! The latest field failure was silent: a command was accepted and nothing
//! visibly happened, with no trace anywhere Aly could send back. This log
//! records event types, names and codes only — never command text,
//! screenshots, transcripts or key values — at
//! `~/.config/alydeskai/alydeskai.log` (next to the env file), capped at
//! ~512 KB with one rotated generation. Every line is sanitized before it
//! touches disk, and logging is best-effort: a log failure must never break
//! the session it is diagnosing.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_LOG_BYTES: u64 = 512 * 1024;
const MAX_LINE_CHARS: usize = 500;

static LOCK: Mutex<()> = Mutex::new(());

/// `~/.config/alydeskai/alydeskai.log` on every platform, next to the env
/// file and relay.json Aly already knows about.
pub fn log_path() -> Option<PathBuf> {
    Some(
        std::env::home_dir()?
            .join(".config")
            .join("alydeskai")
            .join("alydeskai.log"),
    )
}

/// Path as shown to Aly in the panel welcome text.
pub fn log_path_display() -> String {
    log_path().map_or_else(
        || "~/.config/alydeskai/alydeskai.log".to_string(),
        |path| path.display().to_string(),
    )
}

/// Append one timestamped, sanitized line. Callers pass event names, codes
/// and already-safe summaries only; [`sanitize`] is the second line of
/// defence, not a licence to log content.
pub fn log(message: &str) {
    let Some(path) = log_path() else {
        return;
    };
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let line = format!("{} {}\n", timestamp(), sanitize(message));
    append_line(&path, MAX_LOG_BYTES, &line);
}

fn append_line(path: &std::path::Path, cap: u64, line: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    // Rotate before appending once past the cap, keeping one generation.
    if fs::metadata(path).is_ok_and(|meta| meta.len() > cap) {
        let rotated = path.with_extension("log.1");
        let _ = fs::remove_file(&rotated);
        let _ = fs::rename(path, &rotated);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

/// UTC `YYYY-MM-DDTHH:MM:SSZ` from the system clock, without a date crate.
fn timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default();
    let days = secs.div_euclid(86_400);
    let day_secs = secs.rem_euclid(86_400);
    // Civil-from-days algorithm (Howard Hinnant), proleptic Gregorian.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        day_secs / 3600,
        (day_secs % 3600) / 60,
        day_secs % 60
    )
}

/// Strip anything that looks like a credential from a diagnostic string:
/// long key-like tokens, `name=value` secrets, bearer tokens and URL query
/// strings. Control characters and newlines collapse to spaces so one call
/// is always one line, and the result is truncated.
pub fn sanitize(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut redact_next = false;
    for raw in text.split_whitespace() {
        if redact_next {
            out.push("[redacted]".to_string());
            redact_next = false;
            continue;
        }
        let token: String = raw
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let lower = token.to_ascii_lowercase();
        if lower == "bearer" || lower == "bearer:" {
            out.push(token);
            redact_next = true;
            continue;
        }
        if let Some((name, _value)) = token.split_once('=') {
            let name_lower = name.to_ascii_lowercase();
            if ["key", "token", "secret", "password", "auth", "credential"]
                .iter()
                .any(|marker| name_lower.contains(marker))
            {
                out.push(format!("{name}=[redacted]"));
                continue;
            }
        }
        if token.contains("://")
            && let Some((base, _query)) = token.split_once('?')
        {
            out.push(format!("{base}?[redacted]"));
            continue;
        }
        if is_key_like(&token) {
            out.push("[redacted]".to_string());
            continue;
        }
        out.push(token);
    }
    let joined = out.join(" ");
    if joined.chars().count() > MAX_LINE_CHARS {
        let truncated: String = joined.chars().take(MAX_LINE_CHARS).collect();
        format!("{truncated}…")
    } else {
        joined
    }
}

fn is_key_like(token: &str) -> bool {
    let core = token.trim_matches(|c: char| !c.is_alphanumeric());
    if core.len() < 24 {
        return false;
    }
    // Known credential prefixes are redacted at any plausible length.
    if ["AIza", "sk-", "ghp_", "gho_", "xoxb-", "xoxp-", "AKIA"]
        .iter()
        .any(|prefix| core.starts_with(prefix))
    {
        return true;
    }
    // A long unbroken alphanumeric/-/_/. run mixing letters and digits is
    // treated as a key, handle or token rather than a word worth logging.
    core.chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && core.chars().any(|c| c.is_ascii_digit())
        && core.chars().any(|c| c.is_alphabetic())
}

/// Plain-Arabic panel wording for a raw error, with a short sanitized raw
/// suffix so the exact provider code stays visible (and matchable against
/// the diagnostics log, which records the raw error). Errors already in
/// Arabic pass through unchanged. Applied where `SessionEvent::Error` is
/// rendered (GUI panel, interactive console), so the event itself and the
/// diagnostics log keep the raw provider wording.
pub fn arabic_error(raw: &str) -> String {
    if raw.chars().any(|c| ('\u{0600}'..='\u{06ff}').contains(&c)) {
        return raw.to_string();
    }
    let lower = raw.to_ascii_lowercase();
    let has = |markers: &[&str]| markers.iter().any(|marker| lower.contains(marker));
    // Order matters: specific close codes and empty-response wording win
    // over the generic connect/timeout buckets they also mention.
    let arabic = if has(&["1007", "setup"]) {
        "إعدادات الاتصال بالنموذج اترفضت، جرّب تاني ولو اتكررت ابعت ملف التشخيص."
    } else if has(&[
        "1008",
        "401",
        "403",
        "api key",
        "auth",
        "permission",
        "unauthorized",
        "forbidden",
    ]) {
        "المفتاح مرفوض أو مش مسموح، اتأكد من مفتاح API في ملف الإعدادات."
    } else if has(&[
        "429",
        "1011",
        "quota",
        "resource_exhausted",
        "rate limit",
        "rate_limit",
    ]) {
        "حصة النموذج خلصت أو فيه ضغط مؤقت عليه، استنى شوية وجرّب تاني."
    } else if has(&[
        "empty",
        "no response",
        "without responding",
        "while awaiting",
        "reconnect budget",
        "ended the turn",
    ]) {
        "النموذج قفل أو مردش خالص، جرّب تاني."
    } else if has(&["deadline", "timed out", "timeout"]) {
        "النموذج اتأخر ومردش في الوقت المحدد، جرّب تاني."
    } else if has(&[
        "dns",
        "cannot reach",
        "connection refused",
        "network",
        "connect",
    ]) {
        "مش قادر أوصل للنموذج، اتأكد من الإنترنت وجرّب تاني."
    } else {
        "حصلت مشكلة ومقدرتش أكمل، جرّب تاني."
    };
    let suffix: String = sanitize(raw).chars().take(120).collect();
    if suffix.is_empty() {
        arabic.to_string()
    } else {
        format!("{arabic} ({suffix})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_redacts_key_like_tokens_and_secrets() {
        let key = concat!("AIza", "SyFAKE-TEST-KEY-NOT-REAL-000000000");
        let line = sanitize(&format!(
            "setup failed key={key} Bearer abcdef0123456789abcdef0123456789 \
             api_key=whatever url=wss://example.com/ws?key={key} code=1007"
        ));
        assert!(!line.contains(key), "{line}");
        assert!(!line.contains("abcdef0123456789"), "{line}");
        assert!(!line.contains("whatever"), "{line}");
        assert!(line.contains("code=1007"), "{line}");
        assert!(line.contains("[redacted]"), "{line}");
    }

    #[test]
    fn sanitize_keeps_event_names_codes_and_arabic() {
        assert_eq!(
            sanitize("live_setup_sent compat=false tools=14 schema=parametersJsonSchema"),
            "live_setup_sent compat=false tools=14 schema=parametersJsonSchema"
        );
        assert_eq!(sanitize("ws_close code=1007"), "ws_close code=1007");
        // Newlines collapse: one call, one line.
        assert_eq!(sanitize("a\nb\r\nc"), "a b c");
        // Long lines truncate.
        assert!(sanitize(&"word ".repeat(400)).chars().count() <= MAX_LINE_CHARS + 1);
    }

    #[test]
    fn append_rotates_past_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("alydeskai.log");
        append_line(&path, 64, &"x".repeat(100));
        append_line(&path, 64, "fresh\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), "fresh\n");
        assert!(path.with_extension("log.1").exists());
    }

    #[test]
    fn arabic_error_maps_common_failures_and_passes_arabic_through() {
        let cases = [
            (
                "Model transport failed: WebSocket closed with code 1007: bad setup",
                "إعدادات الاتصال",
            ),
            (
                "Model transport failed: WebSocket closed with code 1008",
                "المفتاح مرفوض",
            ),
            ("HTTP 403", "المفتاح مرفوض"),
            ("HTTP 429 quota", "حصة النموذج"),
            ("WebSocket closed with code 1011", "حصة النموذج"),
            (
                "Gemini Live ended the turn with no response (empty turnComplete)",
                "مردش خالص",
            ),
            (
                "Gemini Live closed the connection while awaiting a response",
                "مردش خالص",
            ),
            ("Model deadline exceeded", "اتأخر"),
            ("Gemini setup timed out after 15s", "إعدادات الاتصال"),
            ("DNS lookup failed for WebSocket endpoint", "مش قادر أوصل"),
            ("Cannot reach WebSocket endpoint", "مش قادر أوصل"),
            ("something entirely different", "حصلت مشكلة"),
        ];
        for (raw, expected) in cases {
            let mapped = arabic_error(raw);
            assert!(mapped.contains(expected), "{raw} -> {mapped}");
            // The raw code stays visible as a short suffix.
            assert!(mapped.contains('('), "{raw} -> {mapped}");
        }
        let arabic = "🎙 الميكروفون وقف: خطأ";
        assert_eq!(arabic_error(arabic), arabic);
    }
}
