//! The lock file of a run in the background: one at a time.
//!
//! Who starts the run claims the file and lets go of it again; the run itself
//! takes it over and keeps it until it ends. A run holds a lock of the operating
//! system on its file, which goes with the process, however it ends. So the file
//! of a long run is never free, not even after the computer has slept, and that
//! of a run that was killed is, once it is older than [`CLAIM`].

use std::fs::{File, TryLockError};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{json, Value};

use crate::hook_brain::{open_lock_file, same_file};

/// A file that nobody holds counts for so long: the run may be about to start.
/// Where the filesystem has no locks, that is all there is.
const CLAIM: Duration = Duration::from_secs(300);
const TRIES: usize = 4;

/// A lock file of this process. It goes when this is dropped.
pub(crate) struct RunLock {
    path: PathBuf,
    /// Open for as long as the lock is held.
    file: Option<File>,
}

/// Why there is no lock.
#[derive(Debug)]
pub(crate) enum NotClaimed {
    /// Another run has it.
    Taken {
        pid: Option<u32>,
        age_secs: u64,
    },
    Failed(io::Error),
}

impl From<io::Error> for NotClaimed {
    fn from(error: io::Error) -> Self {
        NotClaimed::Failed(error)
    }
}

impl NotClaimed {
    /// What a command prints that leaves the work to the run that has the lock.
    pub(crate) fn skipped(self) -> io::Result<Value> {
        match self {
            NotClaimed::Taken { pid, age_secs } => Ok(json!({
                "ok": true,
                "skipped": true,
                "reason": "already_running",
                "lock_pid": pid,
                "lock_age_seconds": age_secs,
            })),
            NotClaimed::Failed(error) => Err(error),
        }
    }
}

impl RunLock {
    /// Get the lock at `path` unless another run has it.
    pub(crate) fn claim(path: &Path) -> Result<Self, NotClaimed> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Again if the file goes, or is replaced, between two steps.
        for _ in 0..TRIES {
            let (file, is_new) = match open_lock_file(path, true) {
                Ok(file) => (file, true),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    match open_lock_file(path, false) {
                        Ok(file) => (file, false),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(e.into()),
                    }
                }
                Err(e) => return Err(e.into()),
            };
            if !is_new {
                // The age comes first: a lock taken just to look would be in the
                // way of the one that is about to take it over.
                if age(&file) < CLAIM || is_held(&file) {
                    return Err(taken(&file));
                }
                // Someone else may have found it free in the meantime.
                if age(&file) < CLAIM {
                    return Err(taken(&file));
                }
            }
            if !same_file(&file, path) {
                continue;
            }
            return Ok(Self::held(path, file)?);
        }
        Err(io::Error::from(io::ErrorKind::ResourceBusy).into())
    }

    /// Let go of the lock, for the run that this process starts next. The file
    /// stays, and is the run's for [`CLAIM`].
    pub(crate) fn hand_over(mut self) {
        self.file = None;
        std::mem::forget(self);
    }

    /// For the run: the lock that was claimed for it. If the run comes so late
    /// that another one was started meanwhile, that one keeps it.
    pub(crate) fn take_over(path: &Path) -> Result<Self, NotClaimed> {
        for _ in 0..TRIES {
            let file = match open_lock_file(path, false) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Self::claim(path),
                Err(e) => return Err(e.into()),
            };
            if is_held(&file) {
                return Err(taken(&file));
            }
            if same_file(&file, path) {
                return Ok(Self::held(path, file)?);
            }
        }
        Err(io::Error::from(io::ErrorKind::ResourceBusy).into())
    }

    fn held(path: &Path, mut file: File) -> io::Result<Self> {
        file.set_len(0)?;
        file.rewind()?;
        file.write_all(std::process::id().to_string().as_bytes())?;
        file.set_modified(SystemTime::now())?;
        // Now that the file is new again, nobody takes it. The lock from the check
        // of `claim` becomes a shared one: others can read the file then, on
        // Windows too. Someone who found the file old may be looking just now.
        let _ = file.unlock();
        for _ in 0..100 {
            match file.try_lock_shared() {
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
                _ => break,
            }
        }
        Ok(Self {
            path: path.to_path_buf(),
            file: Some(file),
        })
    }
}

impl Drop for RunLock {
    fn drop(&mut self) {
        let Some(file) = self.file.take() else {
            return;
        };
        // While it is still held, so that nobody gets a file without a name.
        #[cfg(unix)]
        if same_file(&file, &self.path) {
            let _ = std::fs::remove_file(&self.path);
        }
        // An open file can't be removed here. If someone else opens it in between,
        // it stays, and is nobody's. So it is made to look old before it is free.
        #[cfg(not(unix))]
        if let Some(old) = SystemTime::now().checked_sub(CLAIM) {
            let _ = file.set_modified(old);
        }
        drop(file);
        #[cfg(not(unix))]
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Whether a run holds `file`. If not, this process does.
fn is_held(file: &File) -> bool {
    matches!(file.try_lock(), Err(TryLockError::WouldBlock))
}

fn age(file: &File) -> Duration {
    let changed = file.metadata().and_then(|file| file.modified());
    changed.map_or(Duration::ZERO, |changed| {
        changed.elapsed().unwrap_or_default()
    })
}

fn taken(mut file: &File) -> NotClaimed {
    let mut pid = String::new();
    let _ = file.read_to_string(&mut pid);
    NotClaimed::Taken {
        pid: pid.trim().parse().ok(),
        age_secs: age(file).as_secs(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_old(path: &Path) {
        let file = File::options().write(true).open(path).unwrap();
        let old = SystemTime::now() - CLAIM * 2;
        file.set_modified(old).unwrap();
    }

    /// The process id of the one that has the lock.
    fn holder(path: &Path) -> Option<u32> {
        match RunLock::claim(path) {
            Err(NotClaimed::Taken { pid, .. }) => pid,
            Err(NotClaimed::Failed(e)) => panic!("{e}"),
            Ok(_) => panic!("it was free"),
        }
    }

    #[test]
    fn a_run_has_its_lock_until_it_ends_however_long_it_takes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("a.lock");
        let me = Some(std::process::id());
        let claimed = RunLock::claim(&path).unwrap();
        assert_eq!(holder(&path), me);
        claimed.hand_over();
        assert_eq!(holder(&path), me);

        let run = RunLock::take_over(&path).unwrap();
        make_old(&path);
        assert_eq!(holder(&path), me);
        assert_eq!(holder(&path), me, "looking at it takes nothing away");
        drop(run);
        assert!(!path.exists());
        drop(RunLock::claim(&path).unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn a_run_that_comes_too_late_leaves_the_lock_of_another() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.lock");
        // Two were started: the first claim was over before its run began.
        RunLock::claim(&path).unwrap().hand_over();
        make_old(&path);
        RunLock::claim(&path).unwrap().hand_over();
        let run = RunLock::take_over(&path).unwrap();
        for _ in 0..2 {
            let late = RunLock::take_over(&path);
            assert!(matches!(late, Err(NotClaimed::Taken { .. })));
        }
        assert_eq!(holder(&path), Some(std::process::id()));
        drop(run);
        assert!(!path.exists());
        // It has ended: there is nobody to leave it to.
        let run = RunLock::take_over(&path).unwrap();
        assert_eq!(holder(&path), Some(std::process::id()));
        drop(run);
    }

    /// On Windows the file stays then.
    #[test]
    fn a_lock_is_free_after_its_run_though_someone_looks_at_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.lock");
        let run = RunLock::claim(&path).unwrap();
        let looks = open_lock_file(&path, false).unwrap();
        drop(run);
        drop(looks);
        drop(RunLock::claim(&path).unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn a_lock_that_a_killed_run_has_left_is_free() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.lock");
        std::fs::write(&path, "4242").unwrap();
        assert_eq!(holder(&path), Some(4242), "it may be about to start");
        make_old(&path);
        let mine = RunLock::claim(&path).unwrap();
        assert_eq!(holder(&path), Some(std::process::id()));
        drop(mine);
        assert!(!path.exists());
    }

    #[test]
    fn of_many_that_find_an_old_lock_one_gets_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.lock");
        for _ in 0..20 {
            std::fs::write(&path, "4242").unwrap();
            make_old(&path);
            let start = std::sync::Barrier::new(8);
            let claims: Vec<bool> = std::thread::scope(|scope| {
                let claim = || {
                    start.wait();
                    let lock = RunLock::claim(&path);
                    lock.map(RunLock::hand_over).is_ok()
                };
                let claims: Vec<_> = (0..8).map(|_| scope.spawn(claim)).collect();
                claims.into_iter().map(|c| c.join().unwrap()).collect()
            });
            assert_eq!(claims.iter().filter(|got_it| **got_it).count(), 1);
            std::fs::remove_file(&path).unwrap();
        }
    }
}
