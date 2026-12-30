//! A picture of the window as a PNG file, for checks that mustn't use the screen.

use std::io::Write;
use std::path::Path;

use anyhow::{Result, ensure};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
    GetDIBits, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

pub fn save(hwnd: HWND, to: &Path) -> Result<()> {
    let mut r = RECT::default();
    let (w, h, mut px);
    // SAFETY: what is made here is given back here, and `px` has room for all lines.
    unsafe {
        GetWindowRect(hwnd, &mut r)?;
        (w, h) = (r.right - r.left, r.bottom - r.top);
        ensure!(w > 0 && h > 0, "an empty window");
        px = vec![0u8; (w * h * 4) as usize];
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(dc, bitmap.into());
        // PW_RENDERFULLCONTENT: as it is composed.
        let _ = PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(2));
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        SelectObject(dc, old);
        GetDIBits(dc, bitmap, 0, h as u32, Some(px.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    for line in px.chunks_exact(w as usize * 4) {
        z.write_all(&[0])?;
        for p in line.as_chunks::<4>().0 {
            z.write_all(&[p[2], p[1], p[0]])?;
        }
    }
    let mut head = Vec::new();
    head.extend_from_slice(&(w as u32).to_be_bytes());
    head.extend_from_slice(&(h as u32).to_be_bytes());
    head.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [(b"IHDR", head), (b"IDAT", z.finish()?), (b"IEND", Vec::new())] {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(&data);
        out.extend_from_slice(kind);
        out.extend_from_slice(&data);
        out.extend_from_slice(&crc.sum().to_be_bytes());
    }
    // (Whoever waits for the picture sees a whole one.)
    let part = to.with_extension("part");
    std::fs::write(&part, out)?;
    Ok(std::fs::rename(part, to)?)
}
