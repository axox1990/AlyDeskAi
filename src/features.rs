//! Frozen subsystems (2026-12-19 diagnosis, agreed with Aly): session
//! memory/resumption and provider failover stay in the code but are OFF
//! by default until the basic control path is proven on Aly's laptop
//! (Excel A1=99 in front of him). Each can be re-enabled explicitly:
//!
//! - `ALYDESKAI_ENABLE_SESSION_MEMORY=1` — Gemini Live session
//!   resumption handle, context compression and local transcript replay.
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
/// replay. Frozen OFF by default.
pub fn session_memory_enabled() -> bool {
    MEMORY_OVERRIDE
        .with(|cell| cell.get())
        .unwrap_or_else(|| flag("ALYDESKAI_ENABLE_SESSION_MEMORY"))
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
    fn frozen_by_default() {
        // The test environment sets neither flag.
        assert!(!session_memory_enabled());
        assert!(!provider_failover_enabled());
    }
}
