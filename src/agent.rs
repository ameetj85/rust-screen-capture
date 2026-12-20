//! Per-user process: registers the hotkey and pumps messages for all windows.

use crate::{
    APP_NAME, EXIT_HOTKEY_TAKEN, EXIT_SETUP_FAILED, HOTKEY_TEXT, overlay, preview,
    util::{register_class, wide},
};
use std::{
    io,
    process::ExitCode,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::{Controls::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    w,
};

const CLASS: windows_sys::core::PCWSTR = w!("ScreenCaptureAgent");

pub fn run() -> ExitCode {
    if let Err(e) = setup() {
        // Under the service nobody sees this text; it logs the exit code instead.
        eprintln!("Could not start: {e}");
        return ExitCode::from(match e.raw_os_error() {
            Some(code) if code == ERROR_HOTKEY_ALREADY_REGISTERED as i32 => EXIT_HOTKEY_TAKEN,
            _ => EXIT_SETUP_FAILED,
        });
    }
    println!("Ready. Press {HOTKEY_TEXT} to capture; Ctrl+C here to quit.");
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if !preview::handle_key(&msg) {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    ExitCode::SUCCESS
}

/// Everything the agent needs before it can react to the hotkey.
fn setup() -> io::Result<()> {
    unsafe {
        // The save dialog hosts shell extensions, which need an STA.
        let hr = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        if hr < 0 {
            return Err(io::Error::from_raw_os_error(hr));
        }
        // Links the themed controls. Plain buttons still work if it fails.
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES,
        });
        let instance = GetModuleHandleW(null());
        register_class(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            lpszClassName: CLASS,
            ..std::mem::zeroed()
        })?;
        overlay::register(instance)?;
        preview::register(instance)?;

        let hwnd = CreateWindowExW(
            0,
            CLASS,
            CLASS,
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mods = MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
        if RegisterHotKey(hwnd, 1, mods, b'S' as u32) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub fn show_error(owner: HWND, text: &str) {
    let flags = MB_OK | MB_ICONERROR | MB_SETFOREGROUND;
    unsafe { MessageBoxW(owner, wide(text).as_ptr(), wide(APP_NAME).as_ptr(), flags) };
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_HOTKEY {
        if let Err(e) = overlay::toggle() {
            show_error(null_mut(), &format!("Could not capture the screen: {e}"));
        }
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}
