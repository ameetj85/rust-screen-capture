//! An in-memory 32-bit image that GDI can draw to and Rust can read.

use std::{
    fs::File,
    io::{self, Write},
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi::*, UI::WindowsAndMessaging::*};

pub struct Bitmap {
    pub dc: HDC,
    handle: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u32,
    pub width: i32,
    pub height: i32,
}

impl Bitmap {
    pub fn new(width: i32, height: i32) -> io::Result<Self> {
        if width <= 0 || height <= 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return Err(io::Error::other("could not create a drawing context"));
            }
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..info.bmiHeader
            };
            let mut bits = null_mut();
            let handle = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if handle.is_null() {
                DeleteDC(dc);
                return Err(io::Error::other("not enough memory for the image"));
            }
            let previous = SelectObject(dc, handle);
            Ok(Self {
                dc,
                handle,
                previous,
                bits: bits as _,
                width,
                height,
            })
        }
    }

    /// Snapshot of every monitor, plus the desktop coordinates of its top-left.
    pub fn of_desktop() -> io::Result<(Self, i32, i32)> {
        unsafe {
            let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let bmp = Self::new(
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )?;
            let screen = GetDC(null_mut());
            let rop = SRCCOPY | CAPTUREBLT;
            let ok = BitBlt(bmp.dc, 0, 0, bmp.width, bmp.height, screen, x, y, rop);
            let err = io::Error::last_os_error();
            ReleaseDC(null_mut(), screen);
            if ok == 0 { Err(err) } else { Ok((bmp, x, y)) }
        }
    }

    pub fn crop(&self, r: &RECT) -> io::Result<Self> {
        let out = Self::new(r.right - r.left, r.bottom - r.top)?;
        let ok = unsafe {
            BitBlt(
                out.dc, 0, 0, out.width, out.height, self.dc, r.left, r.top, SRCCOPY,
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(out)
        }
    }

    /// Copy at half brightness.
    pub fn dimmed(&self) -> io::Result<Self> {
        let mut out = Self::new(self.width, self.height)?;
        for (d, s) in out.pixels_mut().iter_mut().zip(self.pixels()) {
            *d = (s >> 1) & 0x007f_7f7f;
        }
        Ok(out)
    }

    fn len(&self) -> usize {
        self.width as usize * self.height as usize
    }

    /// Pixels as 0x00RRGGBB, top row first.
    fn pixels(&self) -> &[u32] {
        unsafe {
            GdiFlush(); // finish batched drawing before touching the memory
            std::slice::from_raw_parts(self.bits, self.len())
        }
    }

    fn pixels_mut(&mut self) -> &mut [u32] {
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, self.len())
        }
    }

    /// Writes a PNG. With `overwrite` off, an existing file is an error.
    pub fn save_png(&self, path: &Path, overwrite: bool) -> io::Result<()> {
        // Encode first, so an encoding failure cannot leave a partial file.
        let png = self.encode_png()?;
        let mut options = File::options();
        options.write(true);
        if overwrite {
            options.create(true).truncate(true);
        } else {
            options.create_new(true);
        }
        options.open(path)?.write_all(&png)
    }

    fn encode_png(&self) -> io::Result<Vec<u8>> {
        // GDI leaves the fourth byte undefined, so store plain RGB.
        let rgb: Vec<u8> = self
            .pixels()
            .iter()
            .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8])
            .collect();
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, self.width as u32, self.height as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&rgb)?;
        writer.finish()?;
        Ok(out)
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.handle);
            DeleteDC(self.dc);
        }
    }
}

/// Fills `r` with a solid colour (0x00BBGGRR).
pub fn fill(dc: HDC, r: &RECT, color: u32) {
    unsafe {
        SetBkColor(dc, color);
        ExtTextOutW(dc, 0, 0, ETO_OPAQUE, r, null(), 0, null());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_and_png_preserve_pixels() {
        let mut b = Bitmap::new(5, 4).unwrap();
        for (i, p) in b.pixels_mut().iter_mut().enumerate() {
            *p = 0xff10_2000 + i as u32; // junk in the undefined byte
        }
        let c = b
            .crop(&RECT {
                left: 1,
                top: 2,
                right: 4,
                bottom: 4,
            })
            .unwrap();
        let png = c.encode_png().unwrap();
        let mut reader = png::Decoder::new(io::Cursor::new(png)).read_info().unwrap();
        let mut buf = vec![0; 18];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (3, 2));
        assert_eq!(&buf[..6], &[0x10, 0x20, 11, 0x10, 0x20, 12]);
        assert_eq!(&buf[9..12], &[0x10, 0x20, 16]);
    }

    #[test]
    fn saving_overwrites_only_when_allowed() {
        let temp = crate::util::TempDir::new("save");
        let path = temp.0.join("a.png");
        let b = Bitmap::new(2, 2).unwrap();
        b.save_png(&path, false).unwrap();
        std::fs::write(&path, "existing").unwrap();
        assert_eq!(
            b.save_png(&path, false).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"existing");
        b.save_png(&path, true).unwrap();
        assert!(std::fs::read(&path).unwrap().starts_with(b"\x89PNG"));
        assert!(
            b.save_png(&temp.0.join("missing").join("a.png"), true)
                .is_err()
        );
    }

    #[test]
    fn rejects_empty() {
        assert!(Bitmap::new(0, 5).is_err());
    }
}
