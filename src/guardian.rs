//! Crash-recovery guardian: restore any desktop state AlyDeskAi changed.
//!
//! Pattern adapted from the Win-Lite review (2026-12-23): a panic hook
//! plus an RAII guard that reverts changed state on exit or crash, so a
//! failure never strands Aly's desktop (e.g. foreground stolen by the
//! panel and never handed back). Ideas only — no Win-Lite code copied.
//!
//! Anything that changes shared desktop state registers a restore action
//! while the change is in effect and unregisters it when it reverts the
//! change itself. The panic hook runs every still-registered action
//! (newest first) before the previous hook prints the panic. Actions must
//! be quick, must not panic, and must not register/unregister actions.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, Once};

type RestoreAction = Box<dyn FnOnce() + Send>;

static REGISTRY: Mutex<Vec<(u64, &'static str, RestoreAction)>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static HOOK: Once = Once::new();

/// Install the panic hook once. Safe to call from every entry point.
pub fn install_panic_hook() {
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_all();
            previous(info);
        }));
    });
}

/// Register a restore action for state that is currently changed.
/// Returns an id for [`unregister`] once the change is reverted normally.
pub fn register(label: &'static str, action: impl FnOnce() + Send + 'static) -> u64 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut registry) = REGISTRY.lock() {
        registry.push((id, label, Box::new(action)));
    }
    id
}

/// Drop a registered action without running it (change already reverted).
pub fn unregister(id: u64) {
    if let Ok(mut registry) = REGISTRY.lock() {
        registry.retain(|(entry, _, _)| *entry != id);
    }
}

/// Run every registered restore action, newest first. Idempotent: the
/// registry is drained, so a second call (drop after panic, say) is a no-op.
/// A panicking action never blocks the remaining ones.
pub fn restore_all() {
    let actions = match REGISTRY.lock() {
        Ok(mut registry) => std::mem::take(&mut *registry),
        Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
    };
    for (_, label, action) in actions.into_iter().rev() {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(action));
        if result.is_err() {
            eprintln!("AlyDeskAi guardian: restore action '{label}' panicked");
        }
    }
}

/// RAII guard: registers a restore action and unregisters it on drop,
/// unless [`StateGuard::restore_now`] runs it first. Use for scoped
/// changes; use bare [`register`]/[`unregister`] when the changed state's
/// lifetime is managed elsewhere (e.g. the overlay's editing session).
pub struct StateGuard {
    id: Option<u64>,
}

impl StateGuard {
    pub fn new(label: &'static str, action: impl FnOnce() + Send + 'static) -> Self {
        Self {
            id: Some(register(label, action)),
        }
    }

    /// Revert the change now instead of waiting for drop or a crash.
    pub fn restore_now(mut self) {
        if let Some(id) = self.id.take() {
            let action = REGISTRY.lock().ok().and_then(|mut registry| {
                registry
                    .iter()
                    .position(|(entry, _, _)| *entry == id)
                    .map(|index| registry.remove(index))
            });
            if let Some((_, _, action)) = action {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(action));
            }
        }
    }
}

impl Drop for StateGuard {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            unregister(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    // The registry is process-global; serialize these tests.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn counter() -> Arc<AtomicUsize> {
        Arc::new(AtomicUsize::new(0))
    }

    #[test]
    fn restore_all_runs_newest_first_and_only_once() {
        let _serial = SERIAL.lock().unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        for label in ["first", "second"] {
            let order = order.clone();
            register("test-order", move || order.lock().unwrap().push(label));
        }
        restore_all();
        restore_all();
        assert_eq!(*order.lock().unwrap(), ["second", "first"]);
    }

    #[test]
    fn unregistered_action_never_runs() {
        let _serial = SERIAL.lock().unwrap();
        let hits = counter();
        let hits2 = hits.clone();
        let id = register("test-unregister", move || {
            hits2.fetch_add(1, Ordering::Relaxed);
        });
        unregister(id);
        restore_all();
        assert_eq!(hits.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn guard_drop_unregisters_and_restore_now_runs() {
        let _serial = SERIAL.lock().unwrap();
        let hits = counter();
        let hits2 = hits.clone();
        {
            let _guard = StateGuard::new("test-guard-drop", move || {
                hits2.fetch_add(1, Ordering::Relaxed);
            });
        }
        restore_all();
        assert_eq!(hits.load(Ordering::Relaxed), 0);

        let hits3 = hits.clone();
        StateGuard::new("test-guard-now", move || {
            hits3.fetch_add(1, Ordering::Relaxed);
        })
        .restore_now();
        restore_all();
        assert_eq!(hits.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn panicking_action_does_not_block_the_rest() {
        let _serial = SERIAL.lock().unwrap();
        let hits = counter();
        let hits2 = hits.clone();
        register("test-survivor", move || {
            hits2.fetch_add(1, Ordering::Relaxed);
        });
        register("test-panicker", || panic!("restore boom"));
        restore_all();
        assert_eq!(hits.load(Ordering::Relaxed), 1);
    }
}
