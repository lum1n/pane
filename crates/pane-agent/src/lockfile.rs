//! `run.lock`: detects a second instance and a previous run that died.
//!
//! The running instance holds an exclusive `flock` on the file for its whole
//! life; the kernel drops it when the process exits, however it exits. So
//! "is Pane running?" is "is the file locked?", never "is the pid in it
//! alive?": after a crash or reboot that pid may belong to another process.
//! The pid in the file is only for messages. The file outliving its lock
//! means the last run did not exit cleanly (a clean exit removes it).

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The held lock. Dropping it releases the lock but leaves the file, as a
/// crash would; [`Lock::release`] is the clean exit.
#[derive(Debug)]
pub struct Lock {
    file: File,
    path: PathBuf,
}

impl Lock {
    /// Clean exit: remove the file, then let go of the lock.
    pub fn release(self) {
        let _ = std::fs::remove_file(&self.path);
        drop(self.file);
    }
}

#[derive(Debug)]
pub enum LockOutcome {
    /// No previous run, or it exited cleanly.
    Clean(Lock),
    /// A previous run died without cleaning up.
    Stale { pid: i32, lock: Lock },
    /// Another instance is running.
    Busy { pid: i32 },
}

/// The lock as an outsider (`pane doctor`) sees it, without taking it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum LockState {
    /// No lock: Pane is not running and last exited cleanly.
    Absent,
    /// A running instance holds it.
    Held { pid: i32 },
    /// Nobody holds it: the last run did not exit cleanly.
    Stale { pid: i32 },
}

/// The pid at the start of the lock text (0 if unreadable).
fn parse_pid(text: &str) -> i32 {
    text.split_whitespace()
        .next()
        .and_then(|p| p.parse().ok())
        .unwrap_or(0)
}

fn read_pid(file: &mut File) -> i32 {
    let mut t = String::new();
    let _ = file.seek(SeekFrom::Start(0));
    let _ = file.read_to_string(&mut t);
    parse_pid(&t)
}

pub fn inspect(path: &Path) -> LockState {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return LockState::Absent,
        // Unreadable: say what we can rather than claim it is held.
        Err(_) => return LockState::Stale { pid: 0 },
    };
    let pid = read_pid(&mut file);
    // A shared probe, dropped at once; `acquire` retries briefly in case it
    // races this.
    match file.try_lock_shared() {
        Ok(()) => LockState::Stale { pid },
        Err(TryLockError::WouldBlock) => LockState::Held { pid },
        Err(TryLockError::Error(_)) => LockState::Stale { pid },
    }
}

/// Attempts at the lock before calling it busy, so `pane doctor`'s
/// momentary shared probe is not mistaken for a running instance.
const BUSY_TRIES: u32 = 5;
const BUSY_WAIT: Duration = Duration::from_millis(20);

pub fn acquire(path: &Path) -> std::io::Result<LockOutcome> {
    let mut busy = 0;
    loop {
        let (mut file, existed) = match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(f) => (f, false),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                match OpenOptions::new().read(true).write(true).open(path) {
                    Ok(f) => (f, true),
                    // Removed in between by an instance exiting: start over.
                    Err(e) if e.kind() == ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        };
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                busy += 1;
                if busy >= BUSY_TRIES {
                    return Ok(LockOutcome::Busy {
                        pid: read_pid(&mut file),
                    });
                }
                std::thread::sleep(BUSY_WAIT);
                continue;
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
        // The holder we waited on may have removed the file as it exited;
        // a lock on an unlinked file guards nothing.
        let same = match (file.metadata(), std::fs::metadata(path)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        };
        if !same {
            continue;
        }
        let prev = existed.then(|| read_pid(&mut file));

        let me = std::process::id();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(format!("{me} {now}\n").as_bytes())?;
        let _ = file.sync_all();

        let lock = Lock {
            file,
            path: path.to_path_buf(),
        };
        return Ok(match prev {
            Some(pid) => LockOutcome::Stale { pid, lock },
            None => LockOutcome::Clean(lock),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pane-lock-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("run.lock")
    }

    #[test]
    fn clean_then_busy_then_released() {
        let p = temp("cycle");
        assert_eq!(inspect(&p), LockState::Absent);
        let LockOutcome::Clean(lock) = acquire(&p).unwrap() else {
            panic!("expected clean")
        };
        let me = std::process::id() as i32;
        assert_eq!(inspect(&p), LockState::Held { pid: me });
        assert!(matches!(acquire(&p).unwrap(), LockOutcome::Busy { pid } if pid == me));
        lock.release();
        assert!(!p.exists());
        assert_eq!(inspect(&p), LockState::Absent);
        assert!(matches!(acquire(&p).unwrap(), LockOutcome::Clean(_)));
    }

    #[test]
    fn unlocked_file_is_stale_whatever_its_pid() {
        let p = temp("stale");
        // Our own pid, certainly alive: without the lock it is still stale.
        let me = std::process::id() as i32;
        std::fs::write(&p, format!("{me} 0\n")).unwrap();
        assert_eq!(inspect(&p), LockState::Stale { pid: me });
        let LockOutcome::Stale { pid, lock } = acquire(&p).unwrap() else {
            panic!("expected stale")
        };
        assert_eq!(pid, me);
        assert_eq!(inspect(&p), LockState::Held { pid: me });
        drop(lock);
        // Dropped without release, as in a crash: the file stays.
        assert_eq!(inspect(&p), LockState::Stale { pid: me });
    }

    #[test]
    fn garbage_reads_as_pid_zero() {
        let p = temp("garbage");
        std::fs::write(&p, "nonsense").unwrap();
        assert_eq!(inspect(&p), LockState::Stale { pid: 0 });
        assert!(matches!(
            acquire(&p).unwrap(),
            LockOutcome::Stale { pid: 0, .. }
        ));
    }
}
