//! Whether other copies of the application are open.
use anyhow::{Context, Result, bail};
use std::{fs, path::Path, time::Duration};

/// A share of a lock file that every running copy holds until it exits. The
/// system releases it however the process ends.
pub(crate) struct RunningCopy(fs::File);

impl RunningCopy {
    /// Join the copies started from the installation that keeps its packages
    /// in `folder`.
    pub(crate) fn register(folder: &Path) -> Result<Self> {
        fs::create_dir_all(folder)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(folder.join(".supersolid-running"))
            .context("Could not open the lock file")?;
        // Another copy holds the lock alone only for the moment it takes to
        // look, so a few short tries are enough.
        for _ in 0..50 {
            if file.try_lock_shared().is_ok() {
                return Ok(Self(file));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        bail!("The lock file is busy")
    }

    /// Whether no other copy is running. An unclear answer counts as no.
    pub(crate) fn is_only(&self) -> bool {
        // On Windows a process's own share also blocks taking the lock alone.
        if self.0.unlock().is_err() {
            return false;
        }
        let only = self.0.try_lock().is_ok();
        if only {
            let _ = self.0.unlock();
        }
        let _ = self.0.lock_shared();
        only
    }
}

#[cfg(test)]
mod tests {
    use super::RunningCopy;

    #[test]
    fn a_copy_knows_whether_others_are_open() {
        let folder = tempfile::tempdir().unwrap();
        let packages = folder.path().join("packages");
        let first = RunningCopy::register(&packages).unwrap();
        assert!(first.is_only());
        let second = RunningCopy::register(&packages).unwrap();
        // Looking must not give up a copy's own share.
        for _ in 0..2 {
            assert!(!first.is_only());
            assert!(!second.is_only());
        }
        drop(second);
        assert!(first.is_only());
        let third = RunningCopy::register(&packages).unwrap();
        assert!(!third.is_only());

        let elsewhere = RunningCopy::register(&folder.path().join("other install")).unwrap();
        assert!(elsewhere.is_only());
    }
}
