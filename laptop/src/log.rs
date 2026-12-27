//! The app's log, in its own folder: what to read when the box was not
//! reached. Two files of at most [`MOST`] bytes, the newer one
//! `connect.log`; it stays on this laptop.

use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

/// The log's name in the app's folder.
pub const NAME: &str = "connect.log";
const OLDER: &str = "connect.old.log";
const MOST: u64 = 1024 * 1024;

/// The open log.
#[derive(Debug)]
pub struct Log {
    dir: PathBuf,
    file: File,
    size: u64,
}

fn open(dir: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(dir.join(NAME))
}

impl Log {
    /// Goes on with the log in `dir`.
    pub fn open(dir: &Path) -> io::Result<Mutex<Self>> {
        std::fs::create_dir_all(dir)?;
        let file = open(dir)?;
        let size = file.metadata()?.len();
        Ok(Mutex::new(Self {
            dir: dir.to_path_buf(),
            file,
            size,
        }))
    }
}

impl Write for Log {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.size > MOST {
            // Windows renames no open file: copied, then emptied. It also
            // lets no file opened for appending be emptied, so another
            // opening does that.
            std::fs::copy(self.dir.join(NAME), self.dir.join(OLDER))?;
            File::create(self.dir.join(NAME))?;
            self.size = 0;
        }
        let n = self.file.write(b)?;
        self.size += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_never_grows_past_two_files() {
        let dir = tempfile::tempdir().expect("dir");
        let line = [b'x'; 1024];
        for _ in 0..2 {
            // Opened again, it goes on.
            let log = Log::open(dir.path()).expect("log");
            for _ in 0..1500 {
                log.lock().expect("lock").write_all(&line).expect("write");
            }
        }
        let size = |n| std::fs::metadata(dir.path().join(n)).expect("file").len();
        assert!(size(NAME) <= MOST + 1024, "{}", size(NAME));
        assert!(size(OLDER) <= MOST + 1024, "{}", size(OLDER));
        assert_eq!(std::fs::read_dir(dir.path()).expect("dir").count(), 2);
    }
}
