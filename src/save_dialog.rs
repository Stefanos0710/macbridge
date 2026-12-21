use anyhow::Result;
use std::path::PathBuf;

/// Ask where to save a file. Cancellation returns None.
#[cfg(windows)]
pub fn choose_destination(suggested_name: &str) -> Result<Option<PathBuf>> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, GetSaveFileNameW, OPENFILENAMEW, OFN_EXPLORER,
        OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
    };

    let mut buffer = vec![0u16; 32768];
    let name: Vec<u16> = suggested_name.encode_utf16().collect();
    anyhow::ensure!(name.len() < buffer.len(), "Selected filename is too long");
    buffer[..name.len()].copy_from_slice(&name);
    let title: Vec<u16> = "Save Mac file to Windows\0".encode_utf16().collect();
    let filter: Vec<u16> = "All files\0*.*\0\0".encode_utf16().collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: filter.as_ptr(),
        nFilterIndex: 1,
        lpstrFile: buffer.as_mut_ptr(),
        nMaxFile: buffer.len() as u32,
        lpstrTitle: title.as_ptr(),
        Flags: OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    // All pointers refer to buffers kept alive until the dialog returns.
    let accepted = unsafe { GetSaveFileNameW(&mut dialog) };
    if accepted == 0 {
        let error = unsafe { CommDlgExtendedError() };
        anyhow::ensure!(error == 0, "Windows save dialog failed (error {error:#x})");
        return Ok(None);
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Ok(Some(PathBuf::from(OsString::from_wide(&buffer[..len]))))
}

#[cfg(not(windows))]
pub fn choose_destination(_suggested_name: &str) -> Result<Option<PathBuf>> {
    anyhow::bail!("The save dialog is available on Windows")
}
