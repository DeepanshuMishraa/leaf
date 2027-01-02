//! Locks on files that keep two leaf processes from the same work. A lock is
//! taken without waiting and is let go when its guard drops.

use std::fs::{File, TryLockError};

/// An exclusive lock on a file, held until this drops.
#[derive(Debug)]
pub struct FileLock(File);

impl FileLock {
    /// Locks `file`, or says why it can't, such as another holder.
    pub fn try_new(file: File) -> Result<Self, TryLockError> {
        file.try_lock()?;
        Ok(Self(file))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // Closing the file isn't enough: a child being started has a copy of
        // it until its program runs, and the lock stays with that copy.
        let _ = self.0.unlock();
    }
}

/// A shared lock on a file, held until this drops. Multiple callers can hold
/// shared locks at once while an exclusive `FileLock` waits until all drop.
#[derive(Debug)]
pub struct SharedLock(File);

impl SharedLock {
    /// Takes a shared lock on `file`, or says why it can't.
    pub fn try_new(file: File) -> Result<Self, TryLockError> {
        file.try_lock_shared()?;
        Ok(Self(file))
    }
}

impl Drop for SharedLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_locks_coexist_and_block_exclusive_locks_until_all_drop() {
        let dir = tempfile::tempdir().unwrap();
        let open = || {
            File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.path().join("shared"))
                .unwrap()
        };
        let first = SharedLock::try_new(open()).unwrap();
        let second = SharedLock::try_new(open()).unwrap();
        assert!(matches!(
            FileLock::try_new(open()),
            Err(TryLockError::WouldBlock)
        ));
        drop(first);
        assert!(matches!(
            FileLock::try_new(open()),
            Err(TryLockError::WouldBlock)
        ));
        drop(second);
        FileLock::try_new(open()).expect("exclusive lock succeeds once all shared locks drop");
    }

    #[test]
    fn a_dropped_lock_can_be_taken_again_while_a_starting_child_has_a_copy_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let open = || {
            File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.path().join("lock"))
                .unwrap()
        };
        let held = FileLock::try_new(open()).unwrap();
        // Shares the lock as a child's copy does until the child runs its program.
        let _copy = held.0.try_clone().unwrap();
        assert!(matches!(
            FileLock::try_new(open()),
            Err(TryLockError::WouldBlock)
        ));
        drop(held);
        FileLock::try_new(open()).expect("the lock is free");
    }
}
