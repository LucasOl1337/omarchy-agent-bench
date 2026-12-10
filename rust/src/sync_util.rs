use std::io::Write;
use std::sync::{Mutex, MutexGuard};

/// Lock a [`Mutex`], clearing poison and recovering the inner guard if a previous holder panicked
/// instead of cascading the panic across the daemon or request loop.
/// Returns `(guard, was_poisoned)` so callers with cached state can invalidate it on recovery.
pub fn lock_or_recover_with_flag<'a, T>(
    mutex: &'a Mutex<T>,
    label: &str,
) -> (MutexGuard<'a, T>, bool) {
    match mutex.lock() {
        Ok(guard) => (guard, false),
        Err(poisoned) => {
            let _ = writeln!(
                std::io::stderr(),
                "agent-bench: mutex '{label}' envenenado; recuperando estado"
            );
            let guard = poisoned.into_inner();
            mutex.clear_poison();
            (guard, true)
        }
    }
}

/// Lock a [`Mutex`], clearing poison and recovering the inner guard if a previous holder panicked
/// instead of cascading the panic across the daemon or request loop.
pub fn lock_or_recover<'a, T>(mutex: &'a Mutex<T>, label: &str) -> MutexGuard<'a, T> {
    lock_or_recover_with_flag(mutex, label).0
}
