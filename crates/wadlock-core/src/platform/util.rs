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

/// Native blocking error dialog for headless launches on Windows (release
/// builds are GUI-subsystem binaries with no console to print into).
#[cfg(target_os = "windows")]
pub(crate) fn notify_failure(summary: &str, body: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MessageBoxW,
    };

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let text = wide(body);
    let caption = wide(summary);
    // SAFETY: both strings are NUL-terminated UTF-16 buffers that outlive the
    // synchronous MessageBoxW call; a null owner window is allowed.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR | MB_TOPMOST | MB_SETFOREGROUND,
        );
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub(crate) fn notify_failure(_summary: &str, _body: &str) {}

/// Best-effort check whether a process id still refers to a live process.
/// Used to avoid reconciling active game sessions owned by another running
/// WADlock process (for example a headless shortcut launch).
#[cfg(target_os = "linux")]
pub(crate) fn process_is_alive(pid: u32) -> bool {
    pid != 0 && std::path::Path::new("/proc").join(pid.to_string()).exists()
}

#[cfg(target_os = "windows")]
pub(crate) fn process_is_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid == 0 {
        return false;
    }
    // SAFETY: the handle is closed before returning and the PID came from
    // WADlock's own state/lock files. OpenProcess fails for processes we
    // cannot query (including non-existent PIDs), so treat that as not alive.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut code);
        CloseHandle(handle);
        ok != 0 && code == STILL_ACTIVE as u32
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub(crate) fn process_is_alive(_pid: u32) -> bool {
    true
}
