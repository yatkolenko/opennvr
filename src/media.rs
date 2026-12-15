//! Durable H.264/H.265 recording. The archive index may only publish a successful
//! finish or recovery. A dropped or failed writer leaves a recoverable part.

mod mp4;
mod recovery;

pub use mp4::{Sample, fragment, init};
pub use recovery::snapshot;
pub(crate) use recovery::verify_header;
use rustix::fs::{self, AtFlags, FlockOperation, Mode, OFlags, RenameFlags};
use std::{
    fs::File,
    io::{self, Write},
    os::unix::fs::MetadataExt,
    path::{Component, Path},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Info {
    pub duration_ms: u64,
    pub size: u64,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid OpenNVR recording")
}

// Walk beneath the trusted archive directory without following substituted
// symlinks. Keep the final directory descriptor throughout publication.
fn directory(path: &Path) -> io::Result<File> {
    // On Darwin the standard temporary directories use these OS aliases.
    #[cfg(target_os = "macos")]
    let path = [("/var", "/private/var"), ("/tmp", "/private/tmp")]
        .iter()
        .find_map(|(alias, real)| {
            path.strip_prefix(alias)
                .ok()
                .map(|p| Path::new(real).join(p))
        })
        .unwrap_or_else(|| path.to_owned());

    let mut dir = File::open(if path.is_absolute() { "/" } else { "." })?;
    for part in path.components() {
        match part {
            Component::Normal(name) => {
                let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::DIRECTORY;
                dir = fs::openat(&dir, name, flags, Mode::empty())?.into();
            }
            Component::CurDir | Component::RootDir => {}
            _ => return Err(invalid()),
        }
    }
    Ok(dir)
}

struct Entry {
    dir: File,
    file: File,
    name: String,
}

impl Drop for Entry {
    fn drop(&mut self) {
        // A concurrent fork can briefly retain this open description until
        // exec. Release the advisory lock before exposing the file to readers.
        let _ = self.file.unlock();
    }
}

impl Entry {
    fn open(path: &Path, mode: OFlags) -> io::Result<Self> {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(invalid)?;
        let writable = mode.contains(OFlags::RDWR);
        if writable && !name.ends_with(".mp4.part") {
            return Err(invalid());
        }
        let dir = directory(path.parent().ok_or_else(invalid)?)?;
        let flags = mode | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let file: File = fs::openat(&dir, name, flags, Mode::RUSR | Mode::WUSR)?.into();
        let meta = file.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 {
            return Err(invalid());
        }
        fs::flock(
            &file,
            if writable {
                FlockOperation::NonBlockingLockExclusive
            } else {
                FlockOperation::NonBlockingLockShared
            },
        )?;
        Ok(Self {
            dir,
            file,
            name: name.into(),
        })
    }

    fn publish(self, ticks: u64, size: u64) -> io::Result<Info> {
        if ticks == 0 {
            return Err(invalid());
        }
        self.file.sync_all()?;
        let meta = self.file.metadata()?;
        let at_name = fs::statat(&self.dir, &self.name, AtFlags::SYMLINK_NOFOLLOW)?;
        if meta.len() != size || meta.nlink() != 1 || meta.ino() != at_name.st_ino {
            return Err(invalid());
        }
        let target = self.name.strip_suffix(".part").ok_or_else(invalid)?;
        fs::renameat_with(
            &self.dir,
            &self.name,
            &self.dir,
            target,
            RenameFlags::NOREPLACE,
        )?;
        fs::fsync(&self.dir)?;
        Ok(info(ticks, size))
    }
}

fn info(ticks: u64, size: u64) -> Info {
    Info {
        duration_ms: ticks.div_ceil(u64::from(mp4::TIMESCALE / 1000)),
        size,
    }
}

pub struct Writer {
    entry: Entry,
    ticks: u64,
    size: u64,
    failed: bool,
}

impl Writer {
    pub fn create(part: &Path, init: &[u8]) -> io::Result<Self> {
        recovery::check_init(init)?;
        let mut entry = Entry::open(part, OFlags::CREATE | OFlags::EXCL | OFlags::RDWR)?;
        entry.file.write_all(init)?;
        entry.file.sync_all()?;
        fs::fsync(&entry.dir)?;
        Ok(Self {
            entry,
            ticks: 0,
            size: init.len() as u64,
            failed: false,
        })
    }

    /// One fragment per durability boundary. A failed write must be recovered
    /// on disk, never retried by blindly appending to a possibly torn fragment.
    pub fn append(&mut self, frag: &[u8]) -> io::Result<()> {
        if self.failed {
            return Err(invalid());
        }
        let ticks = recovery::check_fragment(frag, self.ticks)?;
        self.failed = true;
        self.entry.file.write_all(frag)?;
        self.entry.file.sync_data()?;
        self.ticks = ticks;
        self.size += frag.len() as u64;
        self.failed = false;
        Ok(())
    }

    pub fn finish(self) -> io::Result<Info> {
        if self.failed {
            return Err(invalid());
        }
        self.entry.publish(self.ticks, self.size)
    }
}

/// Validate the complete recording, including payload checksums, without writing.
pub fn inspect(path: &Path) -> io::Result<Info> {
    let mut entry = Entry::open(path, OFlags::RDONLY)?;
    let (ticks, size) = recovery::scan(&mut entry.file, false)?;
    Ok(info(ticks, size))
}

/// Restore a playable prefix and atomically publish it. Empty parts and files
/// with no verifiable random-access frame remain untouched for diagnosis.
pub fn recover(part: &Path) -> io::Result<Info> {
    let mut entry = Entry::open(part, OFlags::RDWR)?;
    let (ticks, size) = recovery::scan(&mut entry.file, true)?;
    entry.file.set_len(size)?;
    entry.publish(ticks, size)
}

#[cfg(test)]
mod tests;
