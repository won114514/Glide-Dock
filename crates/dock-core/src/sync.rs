//! Small synchronization helpers shared by every Glide-Dock process.

use std::sync::{Mutex, MutexGuard};

/// Locks a [`Mutex`] and recovers the data when another thread panicked while
/// holding it.
///
/// The dock keeps running after a worker thread panics, so a poisoned lock must
/// never turn into a second panic on the UI thread.
pub trait LockRecover<T> {
    /// Acquires the lock, ignoring poisoning.
    fn lock_recover(&self) -> MutexGuard<'_, T>;
}

impl<T> LockRecover<T> for Mutex<T> {
    fn lock_recover(&self) -> MutexGuard<'_, T> {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::LockRecover;

    #[test]
    fn poisoned_lock_is_recovered() {
        let value = Arc::new(Mutex::new(7));
        let clone = Arc::clone(&value);
        let _ = std::thread::spawn(move || {
            let _guard = clone.lock().expect("fresh lock");
            panic!("poison the mutex");
        })
        .join();
        assert!(value.is_poisoned());
        assert_eq!(*value.lock_recover(), 7);
    }
}
