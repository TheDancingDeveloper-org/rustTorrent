use std::{
    fs::File,
    io::IoSlice,
    ops::{Deref, DerefMut},
    path::PathBuf,
};

use anyhow::Context;
use parking_lot::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::Error;

pub trait OurFileExt {
    fn pwrite_all_vectored(&self, offset: u64, bufs: [IoSlice<'_>; 2]) -> anyhow::Result<usize>;
    fn pread_exact(&self, offset: u64, buf: &mut [u8]) -> anyhow::Result<()>;
    fn pwrite_all(&self, offset: u64, buf: &[u8]) -> anyhow::Result<()>;
}

impl OurFileExt for File {
    #[cfg(unix)]
    fn pwrite_all_vectored(&self, offset: u64, bufs: [IoSlice<'_>; 2]) -> anyhow::Result<usize> {
        let offset_i64: i64 = offset.try_into().with_context(|| {
            format!("file write offset {offset} exceeds i64::MAX, cannot pass to pwritev")
        })?;
        nix::sys::uio::pwritev(self, &bufs, offset_i64).context("error calling pwritev")
    }

    #[cfg(not(unix))]
    fn pwrite_all_vectored(&self, offset: u64, bufs: [IoSlice<'_>; 2]) -> anyhow::Result<usize> {
        match (bufs[0].len(), bufs[1].len()) {
            (len, 0) if len > 0 => {
                self.pwrite_all(offset, &bufs[0])?;
                Ok(len)
            }
            (0, len) if len > 0 => {
                self.pwrite_all(offset, &bufs[1])?;
                Ok(len)
            }
            (0, 0) => Ok(0),
            (l0, l1) => {
                // concatenate the buffers in memory so that we issue one write call instead of 2
                // assumes the message is <= CHUNK_SIZE
                use librtbit_core::constants::CHUNK_SIZE;
                let mut buf = [0u8; CHUNK_SIZE as usize];

                buf.get_mut(..l0)
                    .context("buf too small")?
                    .copy_from_slice(&bufs[0]);
                buf.get_mut(l0..l0 + l1)
                    .context("buf too small")?
                    .copy_from_slice(&bufs[1]);
                self.pwrite_all(offset, &buf[..l0 + l1])?;
                Ok(l0 + l1)
            }
        }
    }

    #[cfg(unix)]
    fn pread_exact(&self, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        use std::os::unix::fs::FileExt;

        Ok(self.read_exact_at(buf, offset)?)
    }

    #[cfg(windows)]
    fn pread_exact(&self, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        use std::os::windows::fs::FileExt;
        self.seek_read(buf, offset)?;
        Ok(())
    }

    #[cfg(not(any(windows, unix)))]
    fn pread_exact(&self, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        anyhow::bail!("pread_exact not implemented for your platform")
    }

    #[cfg(unix)]
    fn pwrite_all(&self, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        use std::os::unix::fs::FileExt;
        Ok(self.write_all_at(buf, offset)?)
    }

    #[cfg(windows)]
    fn pwrite_all(&self, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        use std::os::windows::fs::FileExt;

        let mut remaining = buf.len();
        let mut buf = buf;
        let mut offset = offset;
        while remaining > 0 {
            let written = self.seek_write(&buf[..remaining], offset)?;
            remaining -= written;
            offset += written as u64;
            buf = &buf[written..];
        }
        Ok(())
    }

    #[cfg(not(any(windows, unix)))]
    fn pwrite_all(&self, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        anyhow::bail!("pwrite_all not implemented for your platform")
    }
}

#[derive(Default, Debug)]
struct OpenedFileLocked {
    path: PathBuf,
    fd: Option<File>,
    #[cfg(windows)]
    tried_marking_sparse: bool,
}

impl Deref for OpenedFileLocked {
    type Target = Option<File>;

    fn deref(&self) -> &Self::Target {
        &self.fd
    }
}

impl DerefMut for OpenedFileLocked {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.fd
    }
}

/// Move the file behind an already-write-locked handle to `new_full` and
/// re-point the handle at it. Never clobbers (refuses an existing destination),
/// creates missing parent directories, and fails on a cross-filesystem move
/// rather than copying. A dummy/not-present file just records the new path.
fn rename_locked(g: &mut OpenedFileLocked, new_full: &std::path::Path) -> anyhow::Result<()> {
    use std::fs::OpenOptions;
    if g.fd.is_none() {
        g.path = new_full.to_owned();
        return Ok(());
    }
    if new_full == g.path {
        return Ok(());
    }
    if new_full.try_exists().unwrap_or(true) {
        anyhow::bail!("cannot move to {new_full:?}: destination already exists");
    }
    if let Some(parent) = new_full.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("error creating parent directory for {new_full:?}"))?;
    }
    std::fs::rename(&g.path, new_full)
        .with_context(|| format!("error renaming {:?} -> {new_full:?}", g.path))?;
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(new_full)
        .with_context(|| format!("error reopening {new_full:?} after rename"))?;
    g.fd = Some(f);
    #[cfg(windows)]
    {
        g.tried_marking_sparse = false;
    }
    g.path = new_full.to_owned();
    Ok(())
}

#[derive(Debug)]
pub(crate) struct OpenedFile {
    file: RwLock<OpenedFileLocked>,
}

impl OpenedFile {
    pub fn new(path: PathBuf, f: File) -> Self {
        Self {
            file: RwLock::new(OpenedFileLocked {
                path,
                fd: Some(f),
                #[cfg(windows)]
                tried_marking_sparse: false,
            }),
        }
    }

    pub fn new_dummy() -> Self {
        Self {
            file: RwLock::new(Default::default()),
        }
    }

    pub fn close(&self) {
        self.file.write().fd = None;
    }

    pub fn take_clone(&self) -> anyhow::Result<Self> {
        let f = std::mem::take(&mut *self.file.write());
        Ok(Self {
            file: RwLock::new(f),
        })
    }

    /// Move this file on disk to `new_full` and re-point the cached handle at
    /// the new location. A dummy (padding / not-present) file just records the
    /// new path. Takes the write lock, so it serialises against in-flight I/O.
    pub fn rename_to(&self, new_full: &std::path::Path) -> anyhow::Result<()> {
        let mut g = self.file.write();
        rename_locked(&mut g, new_full)
    }

    /// Move this file from under `old_root` to the same relative location under
    /// `new_root` (whole-torrent relocation). Fails on a cross-filesystem move
    /// (the underlying rename returns an error) rather than copying.
    pub fn rebase(
        &self,
        old_root: &std::path::Path,
        new_root: &std::path::Path,
    ) -> anyhow::Result<()> {
        let mut g = self.file.write();
        // A padding file has no path and nothing on disk.
        if g.path.as_os_str().is_empty() {
            return Ok(());
        }
        let relative = g
            .path
            .strip_prefix(old_root)
            .with_context(|| format!("file {:?} is not under root {old_root:?}", g.path))?
            .to_owned();
        let new_full = new_root.join(&relative);
        rename_locked(&mut g, &new_full)
    }

    pub fn lock_read(&self) -> crate::Result<impl Deref<Target = File>> {
        RwLockReadGuard::try_map(self.file.read(), |f| f.as_ref())
            .ok()
            .ok_or(Error::FsFileIsNone)
    }

    pub fn lock_write(&self) -> crate::Result<impl DerefMut<Target = File>> {
        RwLockWriteGuard::try_map(self.file.write(), |f| f.as_mut())
            .ok()
            .ok_or(Error::FsFileIsNone)
    }

    #[cfg(windows)]
    pub fn try_mark_sparse(&self) -> crate::Result<impl Deref<Target = File>> {
        {
            let g = self.file.read();
            if g.tried_marking_sparse {
                return RwLockReadGuard::try_map(g, |f| f.fd.as_ref())
                    .ok()
                    .ok_or(Error::FsFileIsNone);
            }
        }
        let mut g = self.file.write();
        if !g.tried_marking_sparse {
            g.tried_marking_sparse = true;
            let f = g.fd.as_ref().ok_or(Error::FsFileIsNone)?;
            tracing::debug!(path=?g.path, marked=super::sparse::mark_file_sparse(&f), "marking sparse");
        }
        let g = parking_lot::RwLockWriteGuard::downgrade(g);
        Ok(RwLockReadGuard::try_map(g, |f| f.fd.as_ref()).ok().unwrap())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use librtbit_core::constants::CHUNK_SIZE;
    use peer_binary_protocol::DoubleBufHelper;
    use tempfile::TempDir;

    use crate::storage::filesystem::opened_file::OurFileExt;

    #[test]
    fn test_write_path_large_file_offsets() {
        // Test that offsets exceeding i64::MAX produce a descriptive error
        // instead of panicking with "out of range integral type conversion attempted".
        // This is the root cause of issue #477.
        let td = TempDir::with_prefix("test_write_large_offset").unwrap();
        let path = td.path().join("test_file");
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap();

        let buf = [42u8; 16];
        let bufs = [std::io::IoSlice::new(&buf), std::io::IoSlice::new(&[])];

        // An offset that exceeds i64::MAX should return an error, not panic
        let huge_offset: u64 = i64::MAX as u64 + 1;
        let result = file.pwrite_all_vectored(huge_offset, bufs);
        assert!(result.is_err(), "offset > i64::MAX should return error");
        let err_msg = format!("{:#}", result.unwrap_err());
        assert!(
            err_msg.contains("exceeds i64::MAX"),
            "error should contain descriptive message, got: {err_msg}"
        );

        // u64::MAX should also error
        let result = file.pwrite_all_vectored(
            u64::MAX,
            [std::io::IoSlice::new(&buf), std::io::IoSlice::new(&[])],
        );
        assert!(result.is_err(), "u64::MAX offset should return error");

        // A valid offset should succeed
        let result =
            file.pwrite_all_vectored(0, [std::io::IoSlice::new(&buf), std::io::IoSlice::new(&[])]);
        assert!(result.is_ok(), "offset 0 should succeed");
    }

    #[test]
    fn test_pwrite_all_vectored() {
        let td = TempDir::with_prefix("test_pwrite_all_vectored").unwrap();
        let mut tmp_buf = [0u8; CHUNK_SIZE as usize];
        for bufsize in [10000usize, CHUNK_SIZE as usize] {
            let mut buf = vec![0u8; bufsize];
            rand::fill(&mut buf[..]);
            for split_point in [0, bufsize / 2, bufsize] {
                let path = td.path().join(format!("file_{bufsize}_{split_point}"));
                let file = std::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&path)
                    .unwrap();
                let (first, second) = buf.split_at(split_point);
                let bufs = DoubleBufHelper::new(first, second).as_ioslices(bufsize);
                file.pwrite_all_vectored(0, bufs).unwrap();

                let mut file = std::fs::File::open(&path).unwrap();
                assert_eq!(file.metadata().unwrap().len(), bufsize as u64, "{path:?}");
                file.read_exact(&mut tmp_buf[..bufsize]).unwrap();
                assert_eq!(&tmp_buf[..bufsize], buf);
            }
        }
    }
}
