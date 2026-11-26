//! One Cyclops per user session, like most Windows image viewers: opening an image while Cyclops
//! is running hands the path to the running window (and brings it to the front) instead of
//! starting a second copy.
//!
//! The first instance owns a named mutex and a message-only window; later launches find that
//! window and send it their command-line path with `WM_COPYDATA`, then exit.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};

/// Path from a later launch; `None` when it had no argument (just bring the window forward).
pub type Request = Option<PathBuf>;

#[cfg(windows)]
mod imp {
    use super::Request;
    use std::ffi::OsStr;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;
    use std::sync::mpsc::Sender;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowExW, GetMessageW,
        GetWindowThreadProcessId, HWND_MESSAGE, MSG, RegisterClassW, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
        WINDOW_EX_STYLE, WINDOW_STYLE, WM_COPYDATA, WNDCLASSW,
    };
    use windows::core::{PCWSTR, w};

    const MUTEX: PCWSTR = w!("Local\\Cyclops.SingleInstance");
    const CLASS: PCWSTR = w!("Cyclops.SingleInstance");
    /// Identifies our `WM_COPYDATA` payload ("CYOP").
    const TAG: usize = 0x4359_4F50;


    static SINK: OnceLock<Mutex<(Sender<Request>, Option<egui::Context>)>> = OnceLock::new();

    /// True if another instance is running and took `path`; this process should then exit.
    pub fn forward(path: Option<&OsStr>) -> bool {
        // SAFETY: plain Win32 calls; the mutex handle is deliberately kept open for the
        // lifetime of the process so it marks this instance as the running one.
        unsafe {
            let Ok(_mutex) = CreateMutexW(None, false, MUTEX) else { return false };
            if GetLastError() != ERROR_ALREADY_EXISTS {
                return false;
            }
            // The running instance may still be starting up: give it a moment to open its window.
            let deadline = Instant::now() + Duration::from_secs(5);
            let target = loop {
                if let Ok(hwnd) = FindWindowExW(Some(HWND_MESSAGE), None, CLASS, PCWSTR::null()) {
                    break hwnd;
                }
                if Instant::now() > deadline {
                    // Running but unresponsive: start normally rather than do nothing.
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            // We were launched by the user (e.g. from Explorer), so we may hand the right to come to
            // the foreground on to the running instance.
            let mut pid = 0;
            GetWindowThreadProcessId(target, Some(&mut pid));
            if pid != 0 {
                let _ = AllowSetForegroundWindow(pid);
            }
            let text: Vec<u16> = path
                .map(|p| std::path::absolute(p).map(|p| p.into_os_string()).unwrap_or_else(|_| p.to_owned()))
                .map(|p| p.encode_wide().collect())
                .unwrap_or_default();
            let data = COPYDATASTRUCT {
                dwData: TAG,
                cbData: (text.len() * 2) as u32,
                lpData: text.as_ptr() as *mut _,
            };
            let mut result = 0;
            let sent = SendMessageTimeoutW(
                target,
                WM_COPYDATA,
                WPARAM(0),
                LPARAM(&data as *const _ as isize),
                SMTO_ABORTIFHUNG,
                5000,
                Some(&mut result),
            );
            sent.0 != 0 && result == 1
        }
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_COPYDATA {
            // SAFETY: for WM_COPYDATA, lparam points at a COPYDATASTRUCT valid during the call.
            let data = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
            if data.dwData != TAG {
                return LRESULT(0);
            }
            let len = data.cbData as usize / 2;
            let path = if len == 0 || data.lpData.is_null() {
                None
            } else {
                // SAFETY: cbData bytes at lpData, copied by the system into our process.
                let wide = unsafe { std::slice::from_raw_parts(data.lpData as *const u16, len) };
                Some(PathBuf::from(std::ffi::OsString::from_wide(wide)))
            };
            if let Some(sink) = SINK.get() {
                let sink = sink.lock().unwrap_or_else(|e| e.into_inner());
                let _ = sink.0.send(path);
                if let Some(ctx) = &sink.1 {
                    ctx.request_repaint();
                }
            }
            return LRESULT(1);
        }
        // SAFETY: default handling for everything else.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    pub fn listen(tx: Sender<Request>) {
        let _ = SINK.set(Mutex::new((tx, None)));
        std::thread::Builder::new()
            .name("single-instance".into())
            .spawn(|| {
                // SAFETY: a message-only window owned and pumped by this thread.
                unsafe {
                    let Ok(module) = GetModuleHandleW(None) else { return };
                    let class = WNDCLASSW {
                        lpfnWndProc: Some(wndproc),
                        hInstance: module.into(),
                        lpszClassName: CLASS,
                        ..Default::default()
                    };
                    if RegisterClassW(&class) == 0 {
                        return;
                    }
                    let Ok(_hwnd) = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        CLASS,
                        PCWSTR::null(),
                        WINDOW_STYLE(0),
                        0,
                        0,
                        0,
                        0,
                        Some(HWND_MESSAGE),
                        None,
                        Some(module.into()),
                        None,
                    ) else {
                        return;
                    };
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                        DispatchMessageW(&msg);
                    }
                }
            })
            .ok();
    }

    pub fn set_context(ctx: egui::Context) {
        if let Some(sink) = SINK.get() {
            sink.lock().unwrap_or_else(|e| e.into_inner()).1 = Some(ctx);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Request;
    use std::sync::mpsc::Sender;
    pub fn forward(_path: Option<&std::ffi::OsStr>) -> bool {
        false
    }
    pub fn listen(_tx: Sender<Request>) {}
    pub fn set_context(_ctx: egui::Context) {}
}

/// If Cyclops is already running, passes `path` to it and returns true (exit this process).
pub fn forward_to_running(path: Option<&std::ffi::OsStr>) -> bool {
    imp::forward(path)
}

/// Starts receiving paths from later launches.
pub fn listen() -> Receiver<Request> {
    let (tx, rx): (Sender<Request>, Receiver<Request>) = std::sync::mpsc::channel();
    imp::listen(tx);
    rx
}

/// The UI context to wake when a path arrives.
pub fn set_context(ctx: egui::Context) {
    imp::set_context(ctx);
}
