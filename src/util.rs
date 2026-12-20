//! Small Win32 helpers.

use std::{ffi::OsString, io, os::windows::ffi::OsStringExt, path::PathBuf, ptr::null_mut};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT},
        System::Com::CoTaskMemFree,
        UI::{
            Shell::SHGetKnownFolderPath,
            WindowsAndMessaging::{GWLP_USERDATA, GetWindowLongPtrW, RegisterClassW, WNDCLASSW},
        },
    },
    core::GUID,
};

/// NUL-terminated UTF-16 copy of `s`.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Resolves a known folder such as Pictures, honouring OneDrive redirection.
pub fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let mut p = null_mut();
        let hr = SHGetKnownFolderPath(id, 0, null_mut(), &mut p);
        let path = (hr >= 0 && !p.is_null()).then(|| {
            let len = (0..).take_while(|&i| *p.add(i) != 0).count();
            OsString::from_wide(std::slice::from_raw_parts(p, len)).into()
        });
        CoTaskMemFree(p as _);
        path
    }
}

pub fn register_class(class: &WNDCLASSW) -> io::Result<()> {
    if unsafe { RegisterClassW(class) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Mouse position carried in a message's LPARAM (signed 16-bit halves).
pub fn point_from(l: LPARAM) -> POINT {
    POINT {
        x: l as i16 as i32,
        y: (l >> 16) as i16 as i32,
    }
}

/// State attached to a window through GWLP_USERDATA; None before it is set.
///
/// # Safety
/// The slot must be empty or hold a `T` that outlives the returned reference.
pub unsafe fn state<'a, T>(hwnd: HWND) -> Option<&'a T> {
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const T).as_ref() }
}

/// Empty folder for one test, deleted afterwards.
#[cfg(test)]
pub struct TempDir(pub PathBuf);

#[cfg(test)]
impl TempDir {
    pub fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("screen-capture-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

#[cfg(test)]
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_positions_keep_their_sign() {
        // Dragging beyond the window's top-left gives negative coordinates.
        let p = point_from(((-5i16 as u16 as isize) << 16) | (-3i16 as u16 as isize));
        assert_eq!((p.x, p.y), (-3, -5));
        let p = point_from((1600 << 16) | 30720);
        assert_eq!((p.x, p.y), (30720, 1600));
    }
}
