//! One copy of the app at a time, on Linux: starting it again asks the copy
//! already running to open ZOOMRIYA. macOS and Windows have their own way.
//!
//! | File in the app's folder | What |
//! |---|---|
//! | `running.lock` | Locked by the running copy. The system lets go of it when that copy ends, however it ends |
//! | `running.sock` | The running copy listens here; a connection is the whole message |

use std::{
    fs::{File, Permissions, TryLockError},
    io,
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    time::Duration,
};

const LOCK: &str = "running.lock";
const SOCKET: &str = "running.sock";
/// Tries to reach the running copy, which may only just have started.
const TRIES: u32 = 20;
const BETWEEN: Duration = Duration::from_millis(100);

/// This is the only copy, for as long as this lives.
#[derive(Debug)]
pub struct Only {
    lock: File,
    listener: UnixListener,
}

/// Takes the place of the running copy in `dir`. `None` if there is one: it
/// has been asked to open.
pub fn only(dir: &Path) -> io::Result<Option<Only>> {
    std::fs::create_dir_all(dir)?;
    let lock = File::create(dir.join(LOCK))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return ask(&dir.join(SOCKET)).map(|()| None),
        Err(TryLockError::Error(e)) => return Err(e),
    }
    // Left by a copy that ended without cleaning up: nobody holds the lock.
    match std::fs::remove_file(dir.join(SOCKET)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = UnixListener::bind(dir.join(SOCKET))?;
    std::fs::set_permissions(dir.join(SOCKET), Permissions::from_mode(0o600))?;
    Ok(Some(Only { lock, listener }))
}

fn ask(socket: &Path) -> io::Result<()> {
    let mut tried = 0;
    loop {
        match UnixStream::connect(socket) {
            Ok(_) => return Ok(()),
            Err(e) if tried == TRIES => return Err(e),
            Err(_) => std::thread::sleep(BETWEEN),
        }
        tried += 1;
    }
}

impl Only {
    /// Calls `again` each time the app is started once more, until the app
    /// ends.
    pub fn listen(self, again: impl Fn() + Send + 'static) {
        std::thread::spawn(move || {
            let _held = self.lock;
            for c in self.listener.incoming() {
                match c {
                    Ok(_) => again(),
                    // Out of files, for one: not in a tight loop.
                    Err(_) => std::thread::sleep(BETWEEN),
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_second_copy_asks_the_first() {
        let dir = tempfile::tempdir().expect("dir");
        // A socket left by a copy that crashed.
        drop(UnixListener::bind(dir.path().join(SOCKET)).expect("socket"));
        let first = only(dir.path()).expect("starts").expect("the only one");
        let (tx, rx) = std::sync::mpsc::channel();
        first.listen(move || tx.send(()).expect("test waits"));
        for _ in 0..3 {
            assert!(only(dir.path()).expect("asks").is_none());
            rx.recv_timeout(Duration::from_secs(5)).expect("asked");
        }
    }

    #[test]
    fn of_many_at_once_one_runs() {
        let dir = tempfile::tempdir().expect("dir");
        let all: Vec<_> = (0..8)
            .map(|_| {
                let d = dir.path().to_owned();
                std::thread::spawn(move || only(&d).expect("starts or asks"))
            })
            .collect();
        // Kept until all have started.
        let all: Vec<_> = all.into_iter().map(|t| t.join().expect("ends")).collect();
        assert_eq!(all.iter().flatten().count(), 1);
    }
}
