use std::sync::{Mutex, MutexGuard};

/// Lock a [`Mutex`], recovering the inner guard if a previous holder panicked
/// instead of cascading the panic across the daemon or request loop.
pub fn lock_or_recover<'a, T>(mutex: &'a Mutex<T>, label: &str) -> MutexGuard<'a, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            eprintln!("agent-bench: mutex '{label}' envenenado; recuperando estado");
            poisoned.into_inner()
        }
    }
}
