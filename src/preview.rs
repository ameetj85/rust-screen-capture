//! Window that shows a finished capture and saves it as PNG.

use crate::{
    APP_NAME,
    agent::show_error,
    bitmap::{Bitmap, fill},
    util::{known_folder, register_class, state, wide},
};
use std::{
    cell::Cell,
    ffi::OsString,
    io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, SystemInformation::GetLocalTime},
        UI::{
            Controls::Dialogs::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::FOLDERID_Pictures,
            WindowsAndMessaging::*,
        },
    },
    w,
};

const CLASS_NAME: &str = "ScreenCapturePreview";
const CLASS: windows_sys::core::PCWSTR = w!("ScreenCapturePreview");
const STYLE: u32 = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
// IDOK/IDCANCEL let IsDialogMessageW map Enter to Save and Esc to Close.
const ID_SAVE: i32 = IDOK;
const ID_CLOSE: i32 = IDCANCEL;
const TOOLBAR: i32 = 52;
const CANVAS_BG: u32 = 0x0030_2c2a;
const TOOLBAR_BG: u32 = 0x00f3_f3f3;

struct Preview {
    image: Bitmap,
    font: Cell<HFONT>,
    /// True while the save dialog runs its own message loop.
    saving: Cell<bool>,
}

pub fn register(instance: HINSTANCE) -> io::Result<()> {
    unsafe {
        register_class(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hIcon: LoadIconW(null_mut(), IDI_APPLICATION),
            lpszClassName: CLASS,
            ..std::mem::zeroed()
        })
    }
}

pub fn ui_font(height: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -height,
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as _,
            OUT_DEFAULT_PRECIS as _,
            CLIP_DEFAULT_PRECIS as _,
            CLEARTYPE_QUALITY as _,
            0,
            w!("Segoe UI"),
        )
    }
}

pub fn monitor_dpi(monitor: HMONITOR) -> u32 {
    let (mut x, mut y) = (96, 96);
    unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) };
    x
}

/// Opens a preview centred on `monitor`.
pub fn open(image: Bitmap, monitor: HMONITOR) -> io::Result<()> {
    unsafe {
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(monitor, &mut info);
        let work = info.rcWork;
        let dpi = monitor_dpi(monitor);
        let px = |v: i32| v * dpi as i32 / 96;

        // Shrink large captures to 80% of the work area; never enlarge small ones.
        let (work_w, work_h) = (work.right - work.left, work.bottom - work.top);
        let (iw, ih) = fit(
            image.width,
            image.height,
            work_w * 8 / 10,
            work_h * 8 / 10 - px(TOOLBAR),
        );
        let mut r = RECT {
            left: 0,
            top: 0,
            right: (iw + px(32)).max(px(420)),
            bottom: (ih + px(32)).max(px(160)) + px(TOOLBAR),
        };
        AdjustWindowRectExForDpi(&mut r, STYLE, 0, 0, dpi);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let title = format!("{APP_NAME} - {} × {}", image.width, image.height);
        let instance = GetModuleHandleW(null());
        let hwnd = CreateWindowExW(
            0,
            CLASS,
            wide(&title).as_ptr(),
            STYLE,
            work.left + (work_w - w) / 2,
            work.top + (work_h - h) / 2,
            w,
            h,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let preview = Preview {
            image,
            font: Cell::new(null_mut()),
            saving: Cell::new(false),
        };
        SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            Box::into_raw(Box::new(preview)) as isize,
        );
        for (id, text, style) in [
            (ID_SAVE, w!("Save as PNG..."), BS_DEFPUSHBUTTON),
            (ID_CLOSE, w!("Close"), BS_PUSHBUTTON),
        ] {
            CreateWindowExW(
                0,
                w!("BUTTON"),
                text,
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | style as u32,
                0,
                0,
                0,
                0,
                hwnd,
                id as usize as _,
                instance,
                null(),
            );
        }
        if let Some(p) = state::<Preview>(hwnd) {
            p.layout(hwnd);
        }
        // Unlike a first ShowWindow call, this cannot be overridden by the "start
        // hidden" setting of whatever launched the process.
        SetWindowPos(
            hwnd,
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        SetForegroundWindow(hwnd);
        SetFocus(GetDlgItem(hwnd, ID_SAVE));
    }
    Ok(())
}

/// Keyboard handling for preview windows; true if the message was consumed.
pub fn handle_key(msg: &MSG) -> bool {
    unsafe {
        let root = GetAncestor(msg.hwnd, GA_ROOT);
        let mut name = [0u16; 64];
        let len = GetClassNameW(root, name.as_mut_ptr(), 64) as usize;
        if String::from_utf16_lossy(&name[..len]) != CLASS_NAME {
            return false;
        }
        let ctrl_s = msg.message == WM_KEYDOWN
            && msg.wParam == b'S' as usize
            && GetKeyState(VK_CONTROL as i32) < 0;
        if ctrl_s {
            SendMessageW(root, WM_COMMAND, ID_SAVE as usize, 0);
        }
        ctrl_s || IsDialogMessageW(root, msg) != 0
    }
}

/// Largest size with the image's proportions that fits, without enlarging.
fn fit(w: i32, h: i32, max_w: i32, max_h: i32) -> (i32, i32) {
    let scale = (max_w as f64 / w as f64)
        .min(max_h as f64 / h as f64)
        .clamp(0.0, 1.0);
    (
        ((w as f64 * scale) as i32).max(1),
        ((h as f64 * scale) as i32).max(1),
    )
}

impl Preview {
    fn layout(&self, hwnd: HWND) {
        unsafe {
            let dpi = GetDpiForWindow(hwnd) as i32;
            let px = |v: i32| v * dpi / 96;
            let font = ui_font(px(15));
            let mut x = px(12);
            for (id, width) in [(ID_SAVE, 140), (ID_CLOSE, 90)] {
                let button = GetDlgItem(hwnd, id);
                MoveWindow(button, x, px(10), px(width), px(32), 1);
                SendMessageW(button, WM_SETFONT, font as usize, 1);
                x += px(width + 8);
            }
            DeleteObject(self.font.replace(font));
            InvalidateRect(hwnd, null(), 0);
        }
    }

    fn paint(&self, hwnd: HWND) {
        unsafe {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut c: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut c);
            let bar = TOOLBAR * GetDpiForWindow(hwnd) as i32 / 96;
            fill(dc, &RECT { bottom: bar, ..c }, TOOLBAR_BG);

            let img = &self.image;
            let (w, h) = fit(img.width, img.height, c.right, c.bottom - bar);
            let (x, y) = ((c.right - w) / 2, bar + (c.bottom - bar - h) / 2);
            // Fill around the image rather than beneath it, to avoid flicker.
            fill(
                dc,
                &RECT {
                    top: bar,
                    bottom: y,
                    ..c
                },
                CANVAS_BG,
            );
            fill(dc, &RECT { top: y + h, ..c }, CANVAS_BG);
            fill(
                dc,
                &RECT {
                    left: 0,
                    top: y,
                    right: x,
                    bottom: y + h,
                },
                CANVAS_BG,
            );
            fill(
                dc,
                &RECT {
                    left: x + w,
                    top: y,
                    right: c.right,
                    bottom: y + h,
                },
                CANVAS_BG,
            );
            SetStretchBltMode(dc, HALFTONE);
            SetBrushOrgEx(dc, 0, 0, null_mut());
            StretchBlt(dc, x, y, w, h, img.dc, 0, 0, img.width, img.height, SRCCOPY);
            EndPaint(hwnd, &ps);
        }
    }

    fn save(&self, hwnd: HWND) {
        if self.saving.replace(true) {
            return;
        }
        if let Some(path) = ask_path(hwnd) {
            let target = png_path(&path);
            // The dialog only confirmed overwriting the name it was given.
            match self.image.save_png(&target, target == path) {
                Ok(()) => {
                    let title = wide(&format!("{APP_NAME} - Saved to {}", target.display()));
                    unsafe { SetWindowTextW(hwnd, title.as_ptr()) };
                }
                Err(e) => show_error(hwnd, &format!("Could not save {}:\n{e}", target.display())),
            }
        }
        self.saving.set(false);
    }
}

/// `path` itself if it names a PNG, otherwise with `.png` added.
fn png_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("png"))
    {
        name.push(".png");
    }
    name.into()
}

fn ask_path(owner: HWND) -> Option<PathBuf> {
    unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        let mut file = wide(&format!(
            "Capture {:04}-{:02}-{:02} {:02}{:02}{:02}.png",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        ));
        file.resize(4096, 0);
        let folder = known_folder(&FOLDERID_Pictures).map(|p| wide(&p.to_string_lossy()));
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = owner;
        ofn.lpstrFilter = w!("PNG image (*.png)\0*.png\0");
        ofn.lpstrFile = file.as_mut_ptr();
        ofn.nMaxFile = file.len() as u32;
        ofn.lpstrInitialDir = folder.as_ref().map_or(null(), |f| f.as_ptr());
        ofn.lpstrDefExt = w!("png");
        ofn.Flags = OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
        if GetSaveFileNameW(&mut ofn) == 0 {
            let code = CommDlgExtendedError(); // 0 means the user cancelled
            if code != 0 {
                show_error(owner, &format!("The save dialog failed (code {code:#x})."));
            }
            return None;
        }
        let len = file.iter().position(|&c| c == 0)?;
        Some(OsString::from_wide(&file[..len]).into())
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        let Some(p) = state::<Preview>(hwnd) else {
            return DefWindowProcW(hwnd, msg, w, l);
        };
        match msg {
            WM_PAINT => p.paint(hwnd),
            WM_ERASEBKGND => return 1,
            WM_SIZE => _ = InvalidateRect(hwnd, null(), 0),
            WM_GETMINMAXINFO => {
                let dpi = GetDpiForWindow(hwnd) as i32;
                let info = &mut *(l as *mut MINMAXINFO);
                info.ptMinTrackSize = POINT {
                    x: 320 * dpi / 96,
                    y: 200 * dpi / 96,
                };
            }
            WM_DPICHANGED => {
                let r = &*(l as *const RECT);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                p.layout(hwnd);
            }
            WM_COMMAND => match (w & 0xffff) as i32 {
                ID_SAVE => p.save(hwnd),
                ID_CLOSE => _ = PostMessageW(hwnd, WM_CLOSE, 0, 0),
                _ => {}
            },
            // `save` still borrows the state while its dialog is open.
            WM_CLOSE if p.saving.get() => {}
            WM_NCDESTROY => {
                DeleteObject(p.font.get());
                let raw = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Preview;
                drop(Box::from_raw(raw));
            }
            _ => return DefWindowProcW(hwnd, msg, w, l),
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_shrinks_but_never_enlarges() {
        assert_eq!(fit(100, 50, 1000, 1000), (100, 50));
        assert_eq!(fit(4000, 2000, 1000, 1000), (1000, 500));
        assert_eq!(fit(1, 5000, 100, 100), (1, 100));
        assert_eq!(fit(1, 1, 100, 100), (1, 1));
        // A window too small for its toolbar leaves no room at all.
        assert_eq!(fit(100, 100, 50, -10), (1, 1));
    }

    #[test]
    fn saved_files_always_end_in_png() {
        for (given, expected) in [
            ("a.png", "a.png"),
            ("a.PNG", "a.PNG"),
            ("a.jpg", "a.jpg.png"),
            ("a", "a.png"),
        ] {
            assert_eq!(png_path(Path::new(given)), Path::new(expected));
        }
    }
}
