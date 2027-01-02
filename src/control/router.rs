//! Dual-speed controller (SkyCUA lesson, Aly 2027-01-02): known
//! deterministic commands stay on the fast path; the slow model is
//! invoked only for uncertainty, stalled progress, or verification
//! failure. No SkyCUA model/code is used — only the routing idea.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Route {
    Fast,
    Slow,
}
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Signals {
    pub known_command: bool,
    pub ambiguous: bool,
    pub missing_context: bool,
    pub consecutive_failures: u32,
    pub verification_failed: bool,
}
pub(super) const UNCERTAINTY_THRESHOLD: u32 = 2;
pub(super) const STALL_THRESHOLD: u32 = 2;
impl Signals {
    pub(super) fn uncertainty(self) -> u32 {
        u32::from(!self.known_command) * 2
            + u32::from(self.ambiguous)
            + u32::from(self.missing_context)
    }
    pub(super) fn route(self) -> Route {
        if self.verification_failed
            || self.consecutive_failures >= STALL_THRESHOLD
            || self.uncertainty() >= UNCERTAINTY_THRESHOLD
        {
            Route::Slow
        } else {
            Route::Fast
        }
    }
    pub(super) fn reason(self) -> &'static str {
        if self.verification_failed {
            "verification-failure"
        } else if self.consecutive_failures >= STALL_THRESHOLD {
            "stalled-progress"
        } else if !self.known_command {
            "unknown-command"
        } else if self.ambiguous && self.missing_context {
            "ambiguous+missing-context"
        } else {
            "known-deterministic"
        }
    }
}
pub(super) fn looks_ambiguous(text: &str) -> bool {
    let flat = super::instant::normalize_command(text);
    let verbs = ["افتح", "اكتب", "ارجع", "open", "write", "go to"];
    verbs
        .iter()
        .filter(|v| flat.matches(**v).count() > 0)
        .count()
        >= 2
        && (flat.contains(" و") || flat.contains(" ثم ") || flat.contains(" and "))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn known_command_stays_fast() {
        let s = Signals {
            known_command: true,
            ..Default::default()
        };
        assert_eq!(s.route(), Route::Fast);
    }
    #[test]
    fn slow_only_on_uncertainty_stall_or_verification_failure() {
        assert_eq!(Signals::default().route(), Route::Slow); // unknown
        assert_eq!(
            Signals {
                known_command: true,
                ambiguous: true,
                ..Default::default()
            }
            .route(),
            Route::Fast
        );
        assert_eq!(
            Signals {
                known_command: true,
                ambiguous: true,
                missing_context: true,
                ..Default::default()
            }
            .route(),
            Route::Slow
        );
        assert_eq!(
            Signals {
                known_command: true,
                consecutive_failures: 2,
                ..Default::default()
            }
            .route(),
            Route::Slow
        );
        assert_eq!(
            Signals {
                known_command: true,
                verification_failed: true,
                ..Default::default()
            }
            .route(),
            Route::Slow
        );
    }
    #[test]
    fn compound_command_is_ambiguous_but_value_is_not() {
        assert!(looks_ambiguous("افتح Excel واكتب 99 في A1"));
        assert!(!looks_ambiguous("اكتب علي و محمد في B2"));
    }
}
