//! The shader containers the title passes, kept in memory backed by a file.
//!
//! Each is kept for the run (a variant may be translated from it at any
//! time), and the title passes tens of thousands: 33,661 of them, 348 MB, on
//! the heap, where they could only go to swap. In a view of a file of ours
//! the system writes them out and takes their pages back when it wants them,
//! and reads them in again if one is asked for.
//!
//! The file is in the temporary folder and goes when the process does.
//! `VICTORY_SHADER_SPOOL=0`: on the heap, as before.

/// `bytes`, kept for as long as the process runs.
pub(super) fn keep(bytes: &[u8]) -> &'static [u8] {
    #[cfg(windows)]
    if let Some(kept) = file::keep(bytes) {
        return kept;
    }
    Box::leak(bytes.into())
}

#[cfg(windows)]
mod file {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::sync::Mutex;

    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory as mem;

    /// Bytes of the file mapped at a time (a multiple of 64 KiB).
    const CHUNK: usize = 32 << 20;
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;

    struct Spool {
        file: std::fs::File,
        /// The view being filled (0: none yet), and how much of it is.
        view: usize,
        used: usize,
        /// Bytes of the file mapped so far.
        mapped: u64,
    }

    static SPOOL: Mutex<Option<Option<Spool>>> = Mutex::new(None);

    fn open() -> Option<Spool> {
        if std::env::var("VICTORY_SHADER_SPOOL").is_ok_and(|v| v.trim() == "0") {
            return None;
        }
        let path = std::env::temp_dir().join(format!("victory-shaders-{}.bin", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(DELETE_ON_CLOSE)
            .open(&path);
        match file {
            Ok(file) => Some(Spool { file, view: 0, used: CHUNK, mapped: 0 }),
            Err(error) => {
                tracing::warn!(%error, "no file for the shader containers: they stay on the heap");
                None
            }
        }
    }

    /// Maps the next [`CHUNK`] bytes of the file, which grows to hold them.
    fn grow(spool: &mut Spool) -> Option<()> {
        let end = spool.mapped + CHUNK as u64;
        // SAFETY: a mapping of our own open file; the view keeps it alive
        // after the handle is closed, and is never unmapped.
        let view = unsafe {
            let mapping = mem::CreateFileMappingW(spool.file.as_raw_handle(), std::ptr::null(), mem::PAGE_READWRITE, (end >> 32) as u32, end as u32, std::ptr::null());
            if mapping.is_null() {
                return None;
            }
            let view = mem::MapViewOfFile(mapping, mem::FILE_MAP_WRITE, (spool.mapped >> 32) as u32, spool.mapped as u32, CHUNK).Value as usize;
            CloseHandle(mapping);
            view
        };
        if view == 0 {
            return None;
        }
        (spool.view, spool.used, spool.mapped) = (view, 0, end);
        Some(())
    }

    pub(super) fn keep(bytes: &[u8]) -> Option<&'static [u8]> {
        if bytes.len() > CHUNK {
            return None;
        }
        let mut guard = SPOOL.lock().unwrap_or_else(|e| e.into_inner());
        let spool = guard.get_or_insert_with(open).as_mut()?;
        if bytes.len() > CHUNK - spool.used {
            grow(spool)?;
        }
        let at = (spool.view + spool.used) as *mut u8;
        spool.used = (spool.used + bytes.len()).next_multiple_of(16).min(CHUNK);
        // SAFETY: inside the view just checked, and handed out to no one
        // else; the view lasts as long as the process.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), at, bytes.len());
            Some(std::slice::from_raw_parts(at, bytes.len()))
        }
    }
}

#[cfg(test)]
mod tests {
    /// What is kept reads back, across more than one view of the file.
    #[test]
    fn kept_containers_read_back() {
        let kept: Vec<(u8, &[u8])> = (0..40u8).map(|i| (i, super::keep(&vec![i; (1 << 20) + usize::from(i)]))).collect();
        for (i, bytes) in kept {
            assert_eq!(bytes.len(), (1 << 20) + usize::from(i));
            assert!(bytes.iter().all(|&b| b == i));
        }
        assert!(super::keep(&[]).is_empty());
    }
}
