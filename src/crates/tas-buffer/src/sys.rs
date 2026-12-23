//! The only module with `unsafe`: the read-only file mapping and the free-space query.
#![allow(unsafe_code)]

use memmap2::Mmap;
use std::{ffi::CString, fs::File, io, mem::MaybeUninit, os::unix::ffi::OsStrExt, path::Path};

/// The bytes of the file as it was at open, memory-mapped read-only.
/// `None` for an empty file, because `mmap` rejects a length of 0.
pub(crate) struct Original(Option<Mmap>);

impl Original {
    pub(crate) fn map(file: &File) -> io::Result<Self> {
        if file.metadata()?.len() == 0 {
            return Ok(Self(None));
        }
        // SAFETY: the mapping is read-only and nothing in this process writes the file.
        // A rename or unlink of the path is safe: the kernel keeps the old inode while it is mapped,
        // and `Buffer::save` replaces the file by rename, never in place.
        // A write or truncate by ANOTHER process is outside our control: reads can then see new bytes,
        // or fault with SIGBUS past a truncated end. This is the documented contract of the crate:
        // the UI checks `Buffer::changed_on_disk` and locks the buffer when it is true.
        unsafe { Mmap::map(file) }.map(|m| Self(Some(m)))
    }

    /// Asks the kernel to read `range` ahead (a hint: errors are ignored).
    pub(crate) fn prefetch(&self, range: std::ops::Range<usize>) {
        if let Some(map) = &self.0 {
            let end = range.end.min(map.len());
            if range.start < end {
                let _ = map.advise_range(memmap2::Advice::WillNeed, range.start, end - range.start);
            }
        }
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        self.0.as_deref().unwrap_or(&[])
    }
}

/// Bytes free for an unprivileged user on the volume that holds `dir`.
pub(crate) fn available_space(dir: &Path) -> io::Result<u64> {
    let path = CString::new(dir.as_os_str().as_bytes())?;
    let mut stat = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is a valid NUL-terminated string and `stat` is a valid, writable out pointer.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `statvfs` returned 0, so it filled `stat`.
    let stat = unsafe { stat.assume_init() };
    #[allow(clippy::unnecessary_cast)] // The field types differ between platforms.
    Ok(stat.f_bavail as u64 * stat.f_frsize as u64)
}
