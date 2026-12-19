//! Session memory/resumption was frozen OFF until the basic control
//! path was proven on Aly's laptop; it executed in Excel in front of
//! him on 2026-12-19, and unreliable conversation memory was his next
//! reported defect, so memory is now ON by default
//! (`ALYDESKAI_ENABLE_SESSION_MEMORY=0` opts out). Provider failover
//! stays frozen OFF by default and can be re-enabled explicitly:
//! - `ALYDESKAI_ENABLE_PROVIDER_FAILOVER=1` — automatic switch to the
//!   next configured provider when the primary brain fails before
//!   responding.
//!
//! The diagnostics log and the Arabic floating GUI are NOT frozen; they
//! stay on and decoupled from the execution loop.

fn flag(name: &str) -> bool {
    // Pre-rename MUSADESK_* spellings are read as aliases.
    let legacy = name.replacen("ALYDESKAI_", "MUSADESK_", 1);
    [name, legacy.as_str()].iter().any(|var| {
        std::env::var(var).is_ok_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
    })
}

/// Gemini Live conversation memory / session resumption / transcript
/// replay. ON by default since basic execution was proven on Aly's
/// laptop (2026-12-19); `ALYDESKAI_ENABLE_SESSION_MEMORY=0` opts out.
pub fn session_memory_enabled() -> bool {
    MEMORY_OVERRIDE.with(|cell| cell.get()).unwrap_or_else(|| {
        !matches!(
            std::env::var("ALYDESKAI_ENABLE_SESSION_MEMORY")
                .or_else(|_| std::env::var("MUSADESK_ENABLE_SESSION_MEMORY"))
                .map(|value| value.trim().to_ascii_lowercase())
                .as_deref(),
            Ok("0" | "false" | "no" | "off")
        )
    })
}

thread_local! {
    static MEMORY_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Test-only: enable the frozen session-memory path on this thread so
/// its regression tests keep covering the code while it ships OFF.
#[doc(hidden)]
pub fn override_session_memory_for_tests(enabled: bool) {
    MEMORY_OVERRIDE.with(|cell| cell.set(Some(enabled)));
}

/// Automatic provider failover (FallbackBrain). Frozen OFF by default:
/// one primary provider, failures surface immediately instead of
/// switching mid-session.
pub fn provider_failover_enabled() -> bool {
    flag("ALYDESKAI_ENABLE_PROVIDER_FAILOVER")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_on_failover_frozen_by_default() {
        // The test environment sets neither flag.
        assert!(session_memory_enabled());
        assert!(!provider_failover_enabled());
    }
}
