//! Full-desktop overlay for choosing what to capture.
//!
//! It shows a frozen, dimmed snapshot of all monitors. Dragging selects an
//! area; a plain click takes the monitor under the pointer.

use crate::{
    agent::show_error,
    bitmap::{Bitmap, fill},
    preview,
    util::{point_from, register_class, state, wide},
};
use std::{
    cell::Cell,
    io,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    w,
};

const CLASS: windows_sys::core::PCWSTR = w!("ScreenCaptureOverlay");
const ACCENT: u32 = 0x00ff_a030; // 0x00BBGGRR
const LABEL_BG: u32 = 0x0020_2020;
const HINT: &str = "Drag to capture an area   •   Click to capture this screen   •   Esc to cancel";
/// Pointer travel, in pixels, that turns a click into a drag.
const DRAG_THRESHOLD: i32 = 4;

thread_local!(static CURRENT: Cell<HWND> = const { Cell::new(null_mut()) });

struct Overlay {
    bright: Bitmap,
    dim: Bitmap,
    back: Bitmap,
    /// Desktop coordinates of the snapshot's top-left corner.
    origin: POINT,
    cursor: Cell<POINT>,
    press: Cell<Option<POINT>>,
    dragging: Cell<bool>,
}

pub fn register(instance: HINSTANCE) -> io::Result<()> {
    unsafe {
        register_class(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_CROSS),
            lpszClassName: CLASS,
            ..std::mem::zeroed()
        })
    }
}

/// Opens the overlay, or cancels it if it is already open.
pub fn toggle() -> io::Result<()> {
    let open = CURRENT.get();
    if !open.is_null() {
        unsafe { DestroyWindow(open) };
        return Ok(());
    }
    let (bright, x, y) = Bitmap::of_desktop()?;
    let (w, h) = (bright.width, bright.height);
    let mut p = POINT { x, y };
    unsafe { GetCursorPos(&mut p) };
    let overlay = Box::new(Overlay {
        dim: bright.dimmed()?,
        back: Bitmap::new(w, h)?,
        bright,
        origin: POINT { x, y },
        cursor: Cell::new(POINT {
            x: p.x - x,
            y: p.y - y,
        }),
        press: Cell::new(None),
        dragging: Cell::new(false),
    });
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS,
            w!("Select an area"),
            WS_POPUP,
            x,
            y,
            w,
            h,
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(overlay) as isize);
        CURRENT.set(hwnd);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        UpdateWindow(hwnd);
    }
    Ok(())
}

/// Rectangle spanned by two pixels, both included.
fn span(a: POINT, b: POINT) -> RECT {
    RECT {
        left: a.x.min(b.x),
        top: a.y.min(b.y),
        right: a.x.max(b.x) + 1,
        bottom: a.y.max(b.y) + 1,
    }
}

fn is_drag(a: POINT, b: POINT) -> bool {
    (a.x - b.x).abs() >= DRAG_THRESHOLD || (a.y - b.y).abs() >= DRAG_THRESHOLD
}

impl Overlay {
    fn clamp(&self, p: POINT) -> POINT {
        POINT {
            x: p.x.clamp(0, self.bright.width - 1),
            y: p.y.clamp(0, self.bright.height - 1),
        }
    }

    /// The monitor under the pointer and its area within the snapshot.
    fn monitor(&self) -> (HMONITOR, RECT) {
        let (c, o) = (self.cursor.get(), self.origin);
        unsafe {
            let at = POINT {
                x: c.x + o.x,
                y: c.y + o.y,
            };
            let monitor = MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = size_of::<MONITORINFO>() as u32;
            GetMonitorInfoW(monitor, &mut info);
            let r = info.rcMonitor;
            let area = RECT {
                left: r.left - o.x,
                top: r.top - o.y,
                right: r.right - o.x,
                bottom: r.bottom - o.y,
            };
            (monitor, area)
        }
    }

    /// What would be captured if the button were released now.
    fn target(&self) -> RECT {
        match self.press.get() {
            Some(p) if self.dragging.get() => span(p, self.cursor.get()),
            _ => self.monitor().1,
        }
    }

    fn move_to(&self, hwnd: HWND, p: POINT) {
        let before = self.target();
        self.cursor.set(self.clamp(p));
        if self
            .press
            .get()
            .is_some_and(|s| is_drag(s, self.cursor.get()))
        {
            self.dragging.set(true);
        }
        self.refresh(hwnd, before);
    }

    /// Repaints whatever differs between the `before` target and the current one.
    fn refresh(&self, hwnd: HWND, before: RECT) {
        let after = self.target();
        let key = |r: &RECT| (r.left, r.top, r.right, r.bottom);
        if key(&before) == key(&after) {
            return;
        }
        for r in [before, after] {
            // Leave room for the border and the size label.
            let r = RECT {
                left: r.left - 300,
                top: r.top - 100,
                right: r.right + 300,
                bottom: r.bottom + 100,
            };
            unsafe { InvalidateRect(hwnd, &r, 0) };
        }
    }

    fn paint(&self, hwnd: HWND) {
        unsafe {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            let (p, back) = (ps.rcPaint, self.back.dc);
            let (w, h) = (p.right - p.left, p.bottom - p.top);
            BitBlt(
                back,
                p.left,
                p.top,
                w,
                h,
                self.dim.dc,
                p.left,
                p.top,
                SRCCOPY,
            );

            let t = self.target();
            let (tw, th) = (t.right - t.left, t.bottom - t.top);
            let (monitor, area) = self.monitor();
            let dpi = preview::monitor_dpi(monitor);
            let px = |v: i32| v * dpi as i32 / 96;

            if self.dragging.get() {
                BitBlt(
                    back,
                    t.left,
                    t.top,
                    tw,
                    th,
                    self.bright.dc,
                    t.left,
                    t.top,
                    SRCCOPY,
                );
                outline(back, t, px(1).max(1), true);
                let above = t.top - px(30);
                let y = if above >= area.top {
                    above
                } else {
                    t.top + px(6)
                };
                label(back, &format!("{tw} × {th}"), px(16), t.left, y, false);
            } else {
                outline(back, t, px(4), false);
                label(
                    back,
                    HINT,
                    px(20),
                    (t.left + t.right) / 2,
                    t.top + px(40),
                    true,
                );
            }
            BitBlt(dc, p.left, p.top, w, h, back, p.left, p.top, SRCCOPY);
            EndPaint(hwnd, &ps);
        }
    }

    fn release(&self, hwnd: HWND) {
        let Some(press) = self.press.get() else {
            return;
        };
        // Dragged back to the start: a change of mind, not a tiny capture.
        if self.dragging.get() && !is_drag(press, self.cursor.get()) {
            let before = self.target();
            self.press.set(None);
            self.dragging.set(false);
            unsafe { ReleaseCapture() };
            self.refresh(hwnd, before);
            return;
        }
        let (monitor, result) = (self.monitor().0, self.bright.crop(&self.target()));
        // Frees `self`; only locals may be used from here on.
        unsafe { DestroyWindow(hwnd) };
        if let Err(e) = result.and_then(|image| preview::open(image, monitor)) {
            show_error(null_mut(), &format!("Could not capture the selection: {e}"));
        }
    }
}

/// Border of thickness `t`, just outside or just inside `r`.
fn outline(dc: HDC, r: RECT, t: i32, outside: bool) {
    let o = if outside {
        RECT {
            left: r.left - t,
            top: r.top - t,
            right: r.right + t,
            bottom: r.bottom + t,
        }
    } else {
        r
    };
    fill(
        dc,
        &RECT {
            bottom: o.top + t,
            ..o
        },
        ACCENT,
    );
    fill(
        dc,
        &RECT {
            top: o.bottom - t,
            ..o
        },
        ACCENT,
    );
    fill(
        dc,
        &RECT {
            right: o.left + t,
            ..o
        },
        ACCENT,
    );
    fill(
        dc,
        &RECT {
            left: o.right - t,
            ..o
        },
        ACCENT,
    );
}

fn label(dc: HDC, text: &str, size: i32, x: i32, y: i32, centered: bool) {
    let text = wide(text);
    let len = text.len() as i32 - 1;
    unsafe {
        let font = preview::ui_font(size);
        let old = SelectObject(dc, font);
        let mut s = SIZE { cx: 0, cy: 0 };
        GetTextExtentPoint32W(dc, text.as_ptr(), len, &mut s);
        let (pad_x, pad_y) = (size / 2, size / 6);
        let x = if centered { x - s.cx / 2 - pad_x } else { x };
        let r = RECT {
            left: x,
            top: y,
            right: x + s.cx + 2 * pad_x,
            bottom: y + s.cy + 2 * pad_y,
        };
        fill(dc, &r, LABEL_BG);
        SetBkMode(dc, TRANSPARENT as _);
        SetTextColor(dc, 0x00ff_ffff);
        TextOutW(dc, x + pad_x, y + pad_y, text.as_ptr(), len);
        SelectObject(dc, old);
        DeleteObject(font);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        let Some(o) = state::<Overlay>(hwnd) else {
            return DefWindowProcW(hwnd, msg, w, l);
        };
        match msg {
            WM_PAINT => o.paint(hwnd),
            WM_ERASEBKGND => return 1,
            WM_MOUSEMOVE => o.move_to(hwnd, point_from(l)),
            WM_LBUTTONDOWN => {
                o.move_to(hwnd, point_from(l));
                o.press.set(Some(o.cursor.get()));
                SetCapture(hwnd);
            }
            WM_LBUTTONUP => {
                o.move_to(hwnd, point_from(l));
                o.release(hwnd);
            }
            WM_KEYDOWN if w == VK_ESCAPE as usize => _ = DestroyWindow(hwnd),
            // A display change makes the snapshot's geometry stale.
            WM_RBUTTONUP | WM_DISPLAYCHANGE => _ = DestroyWindow(hwnd),
            // The overlay spans monitors; it must keep its physical size.
            WM_DPICHANGED => {}
            WM_NCDESTROY => {
                CURRENT.set(null_mut());
                let raw = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Overlay;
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
    fn span_is_direction_independent_and_inclusive() {
        let (a, b) = (POINT { x: 10, y: 50 }, POINT { x: 4, y: 60 });
        for r in [span(a, b), span(b, a)] {
            assert_eq!((r.left, r.top, r.right, r.bottom), (4, 50, 11, 61));
        }
    }

    #[test]
    fn small_movement_is_a_click() {
        let a = POINT { x: 10, y: 10 };
        assert!(!is_drag(a, POINT { x: 13, y: 7 }));
        assert!(is_drag(a, POINT { x: 10, y: 14 }));
    }
}
