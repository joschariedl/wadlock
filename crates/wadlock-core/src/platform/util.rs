//! Desktop integration helpers: opening files/URLs with the default handler
//! and surfacing failures when there is no GUI or terminal to show them.

use std::ffi::OsStr;

use anyhow::Result;

#[cfg(target_os = "linux")]
pub(crate) fn open_external(target: &OsStr, description: &str) -> Result<()> {
    use std::process::{Command, Stdio};
    Command::new("xdg-open")
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| anyhow::anyhow!("{description}"))?;
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn open_external(target: &OsStr, description: &str) -> Result<()> {
    use std::process::{Command, Stdio};
    Command::new("open")
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| anyhow::anyhow!("{description}"))?;
    Ok(())
}

/// Uses the Windows shell's default handler (`ShellExecuteW open`) for both
/// files/folders and HTTPS URLs; no shell command line is constructed.
#[cfg(target_os = "windows")]
pub(crate) fn open_external(target: &OsStr, description: &str) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn wide(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    }

    let operation = wide(OsStr::new("open"));
    let file = wide(target);
    // SAFETY: both strings are NUL-terminated UTF-16 buffers that outlive the
    // call, and the remaining arguments are the documented null defaults.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW returns a value greater than 32 on success.
    if (result as isize) <= 32 {
        anyhow::bail!("{description}");
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub(crate) fn open_external(_target: &OsStr, _description: &str) -> Result<()> {
    anyhow::bail!("Opening external targets is not supported on this platform");
}

#[cfg(target_os = "linux")]
pub(crate) fn notify_failure(summary: &str, body: &str) {
    use std::process::{Command, Stdio};
    let _ = Command::new("notify-send")
        .arg("--app-name=WADlock")
        .arg(summary)
        .arg(body)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn notify_failure(_summary: &str, _body: &str) {}
