//! Declared effects (Blood lesson, Aly 2026-12-30): every instant
//! command handler declares what it may touch — Fs / Net / Clock /
//! Desktop — and the dispatcher rejects a handler whose actual use
//! exceeds its declaration, before anything runs. In Blood this is
//! a compiler law (`needs { Net }`); in Rust this table + guard is
//! the enforced convention, covered by tests with mock handlers.

use super::{Action, Update};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Effect {
    Fs,
    Net,
    Clock,
    Desktop,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Effects(u8);

impl Effects {
    pub(super) const NONE: Self = Self(0);
    pub(super) const FS: Self = Self(1);
    pub(super) const NET: Self = Self(2);
    pub(super) const CLOCK: Self = Self(4);
    pub(super) const DESKTOP: Self = Self(8);

    pub(super) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    pub(super) fn contains(self, effect: Effect) -> bool {
        let bit = match effect {
            Effect::Fs => Self::FS,
            Effect::Net => Self::NET,
            Effect::Clock => Self::CLOCK,
            Effect::Desktop => Self::DESKTOP,
        };
        self.0 & bit.0 != 0
    }
    pub(super) fn is_subset_of(self, declared: Self) -> bool {
        self.0 & !declared.0 == 0
    }
    fn names(self) -> String {
        [Effect::Fs, Effect::Net, Effect::Clock, Effect::Desktop]
            .into_iter()
            .filter(|e| self.contains(*e))
            .map(|e| format!("{e:?}"))
            .collect::<Vec<_>>()
            .join("+")
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct HandlerSpec {
    pub(super) name: &'static str,
    pub(super) declared: Effects,
    pub(super) uses: Effects,
}

/// The declaration table. Adding a handler without a row here, or
/// widening `uses` past `declared`, fails dispatch (and tests).
pub(super) fn spec_for(update: &Update) -> HandlerSpec {
    let d = Effects::DESKTOP;
    let dc = d.union(Effects::CLOCK);
    let (name, declared, uses) = match update {
        Update::Ready(Action::Scroll { .. }) => ("scroll", dc, dc),
        Update::Ready(Action::Key { .. }) => ("browser_key", dc, dc),
        Update::Ready(Action::Clear) => ("clear", d, d),
        Update::SemanticAction { intent, .. } => match intent.as_str() {
            // Keyboard-only inside Excel; Clock for settle pauses.
            "write_cell" | "cash_table" | "new_workbook" => ("spreadsheet", dc, dc),
            // Launching an app touches Desktop + Clock (polling);
            // opening a site also Net. Fs is never declared here:
            // instant handlers must not read/write files.
            "launch_app" => ("launch_app", dc, dc),
            "open_site" | "open_url" | "open_url_in_app" => {
                ("open_site", dc.union(Effects::NET), dc.union(Effects::NET))
            }
            _ => ("unknown", Effects::NONE, d),
        },
        _ => ("unsupported", Effects::NONE, d),
    };
    HandlerSpec {
        name,
        declared,
        uses,
    }
}

/// Dispatcher gate: reject undeclared effects before execution.
/// Returns abort evidence text on rejection.
pub(super) fn authorize(spec: HandlerSpec) -> Result<(), String> {
    if spec.uses.is_subset_of(spec.declared) {
        Ok(())
    } else {
        Err(format!(
            "ABORT effects: handler {} uses {} but declared {} — ما نفذتش حاجة.",
            spec.name,
            spec.uses.names(),
            spec.declared.names()
        ))
    }
}

pub(super) fn authorize_update(update: &Update) -> Result<HandlerSpec, String> {
    let spec = spec_for(update);
    authorize(spec).map(|()| spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn semantic(intent: &str) -> Update {
        Update::SemanticAction {
            intent: intent.into(),
            target: String::new(),
            expected_effect: String::new(),
        }
    }

    #[test]
    fn declared_handlers_pass_and_unknown_is_rejected() {
        for intent in [
            "write_cell",
            "cash_table",
            "new_workbook",
            "launch_app",
            "open_site",
            "open_url",
        ] {
            assert!(authorize_update(&semantic(intent)).is_ok(), "{intent}");
        }
        // Unknown intent has no declaration: Desktop use is undeclared.
        let err = authorize_update(&semantic("delete_everything")).unwrap_err();
        assert!(err.contains("ABORT"), "{err}");
    }

    #[test]
    fn mock_handler_using_undeclared_net_is_rejected() {
        // Blood's compile-time rejection, as a dispatcher test:
        // a handler that touches Net without declaring it never runs.
        let mock = HandlerSpec {
            name: "mock_net",
            declared: Effects::DESKTOP,
            uses: Effects::DESKTOP.union(Effects::NET),
        };
        let err = authorize(mock).unwrap_err();
        assert!(err.contains("Net"), "{err}");
        let mock_fs = HandlerSpec {
            name: "mock_fs",
            declared: Effects::NONE,
            uses: Effects::FS,
        };
        assert!(authorize(mock_fs).is_err());
        // Declared correctly: passes (mock clock/desktop handler).
        let ok = HandlerSpec {
            name: "mock_ok",
            declared: Effects::DESKTOP.union(Effects::CLOCK),
            uses: Effects::DESKTOP,
        };
        assert!(authorize(ok).is_ok());
    }

    #[test]
    fn instant_handlers_never_declare_fs() {
        for intent in ["write_cell", "new_workbook", "open_site", "launch_app"] {
            let spec = spec_for(&semantic(intent));
            assert!(!spec.declared.contains(Effect::Fs), "{intent}");
            assert!(!spec.uses.contains(Effect::Fs), "{intent}");
        }
    }
}
