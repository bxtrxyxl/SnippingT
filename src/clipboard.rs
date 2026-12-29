use std::io::Cursor;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5};

fn put_u16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn put_u32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn put_i32(v: &mut Vec<u8>, x: i32) {
    v.extend_from_slice(&x.to_le_bytes());
}

fn bgra_bottom_up(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0u8; (w * h * 4) as usize];
    let row = (w * 4) as usize;
    for y in 0..h as usize {
        let src = y * row;
        let dst = (h as usize - 1 - y) * row;
        for x in 0..w as usize {
            let s = src + x * 4;
            let d = dst + x * 4;
            out[d] = rgba[s + 2];
            out[d + 1] = rgba[s + 1];
            out[d + 2] = rgba[s];
            out[d + 3] = rgba[s + 3];
        }
    }
    out
}

fn make_dib(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(40 + (w * h * 4) as usize);
    put_u32(&mut v, 40);
    put_i32(&mut v, w as i32);
    put_i32(&mut v, h as i32);
    put_u16(&mut v, 1);
    put_u16(&mut v, 32);
    put_u32(&mut v, 0); // BI_RGB
    put_u32(&mut v, w * h * 4);
    put_i32(&mut v, 0);
    put_i32(&mut v, 0);
    put_u32(&mut v, 0);
    put_u32(&mut v, 0);
    v.extend_from_slice(&bgra_bottom_up(rgba, w, h));
    v
}

fn make_dibv5(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(124 + (w * h * 4) as usize);
    put_u32(&mut v, 124);
    put_i32(&mut v, w as i32);
    put_i32(&mut v, h as i32);
    put_u16(&mut v, 1);
    put_u16(&mut v, 32);
    put_u32(&mut v, 3); // BI_BITFIELDS
    put_u32(&mut v, w * h * 4);
    put_i32(&mut v, 0);
    put_i32(&mut v, 0);
    put_u32(&mut v, 0);
    put_u32(&mut v, 0);
    put_u32(&mut v, 0x00FF0000);
    put_u32(&mut v, 0x0000FF00);
    put_u32(&mut v, 0x000000FF);
    put_u32(&mut v, 0xFF000000);
    put_u32(&mut v, 0x73524742); // 'sRGB'
    for _ in 0..9 {
        put_u32(&mut v, 0);
    }
    put_u32(&mut v, 0);
    put_u32(&mut v, 0);
    put_u32(&mut v, 0);
    put_u32(&mut v, 4); // LCS_GM_IMAGES
    put_u32(&mut v, 0);
    put_u32(&mut v, 0);
    put_u32(&mut v, 0);
    v.extend_from_slice(&bgra_bottom_up(rgba, w, h));
    v
}

unsafe fn set_bytes(format: u32, data: &[u8]) -> bool {
    let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, data.len()) else {
        return false;
    };
    let ptr = GlobalLock(h);
    if ptr.is_null() {
        return false;
    }
    std::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len());
    let _ = GlobalUnlock(h);
    SetClipboardData(format, Some(HANDLE(h.0))).is_ok()
}

fn open_clipboard_retry() -> bool {
    for _ in 0..30 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    false
}

/// Robust image copy: sets CF_DIB, CF_DIBV5 and PNG with retries around OpenClipboard.
pub fn copy_image(rgba: &[u8], w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 || rgba.len() < (w * h * 4) as usize {
        return Err("bad image".into());
    }
    let dib = make_dib(rgba, w, h);
    let dibv5 = make_dibv5(rgba, w, h);
    let png = {
        let img = image::RgbaImage::from_raw(w, h, rgba.to_vec()).ok_or("bad image")?;
        let mut cur = Cursor::new(Vec::new());
        img.write_to(&mut cur, image::ImageFormat::Png).map_err(|e| e.to_string())?;
        cur.into_inner()
    };
    let png_name: Vec<u16> = "PNG\0".encode_utf16().collect();
    let png_fmt = unsafe { RegisterClipboardFormatW(PCWSTR(png_name.as_ptr())) };

    if !open_clipboard_retry() {
        return Err("OpenClipboard failed".into());
    }
    let result = (|| -> Result<(), String> {
        unsafe { EmptyClipboard() }.map_err(|e| format!("EmptyClipboard: {e}"))?;
        let mut any = false;
        unsafe {
            if set_bytes(CF_DIB.0 as u32, &dib) {
                any = true;
            }
            if set_bytes(CF_DIBV5.0 as u32, &dibv5) {
                any = true;
            }
            if png_fmt != 0 && set_bytes(png_fmt, &png) {
                any = true;
            }
        }
        if any {
            Ok(())
        } else {
            Err("SetClipboardData failed".into())
        }
    })();
    unsafe {
        let _ = CloseClipboard();
    }
    result
}

fn mask_channel(v: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    let m = (v & mask) >> shift;
    if bits >= 8 {
        (m >> (bits - 8)) as u8
    } else {
        ((m * 255) / ((1u32 << bits) - 1)) as u8
    }
}

fn read_u16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn read_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn read_i32(b: &[u8], o: usize) -> i32 {
    i32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn decode_dib(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if data.len() < 40 {
        return None;
    }
    let hdr = read_u32(data, 0) as usize;
    if hdr < 40 || data.len() < hdr {
        return None;
    }
    let width = read_i32(data, 4);
    let height = read_i32(data, 8);
    let bpp = read_u16(data, 14) as u32;
    let compression = read_u32(data, 16);
    if width <= 0 || height == 0 {
        return None;
    }
    let w = width as u32;
    let h = height.unsigned_abs();
    let top_down = height < 0;
    if bpp != 24 && bpp != 32 {
        return None;
    }
    let mut rmask = 0x00FF0000u32;
    let mut gmask = 0x0000FF00u32;
    let mut bmask = 0x000000FFu32;
    let mut amask = 0xFF000000u32;
    let mut offset = hdr;
    if compression == 3 {
        if hdr >= 52 {
            rmask = read_u32(data, 40);
            gmask = read_u32(data, 44);
            bmask = read_u32(data, 48);
            amask = if hdr >= 56 { read_u32(data, 52) } else { 0 };
        } else if data.len() >= hdr + 12 {
            rmask = read_u32(data, hdr);
            gmask = read_u32(data, hdr + 4);
            bmask = read_u32(data, hdr + 8);
            amask = 0;
            offset = hdr + 12;
        }
    } else if compression != 0 {
        return None;
    }
    let stride = (((w * bpp + 31) / 32) * 4) as usize;
    let need = offset + stride * h as usize;
    if data.len() < need {
        return None;
    }
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let mut any_alpha = false;
    for row in 0..h as usize {
        let src_row = if top_down { row } else { h as usize - 1 - row };
        let src = offset + src_row * stride;
        let dst = row * w as usize * 4;
        for col in 0..w as usize {
            let (r, g, b, a) = if bpp == 32 {
                let v = read_u32(data, src + col * 4);
                if compression == 3 {
                    (mask_channel(v, rmask), mask_channel(v, gmask), mask_channel(v, bmask), if amask != 0 { mask_channel(v, amask) } else { 255 })
                } else {
                    let a = (v >> 24) as u8;
                    if a != 0 {
                        any_alpha = true;
                    }
                    ((v >> 16) as u8, (v >> 8) as u8, v as u8, a)
                }
            } else {
                let p = src + col * 3;
                (data[p + 2], data[p + 1], data[p], 255)
            };
            let d = dst + col * 4;
            rgba[d] = r;
            rgba[d + 1] = g;
            rgba[d + 2] = b;
            rgba[d + 3] = a;
        }
    }
    if bpp == 32 && compression == 0 && !any_alpha {
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
    Some((w, h, rgba))
}

unsafe fn read_format_bytes(format: u32) -> Option<Vec<u8>> {
    let h = GetClipboardData(format).ok()?;
    let hg = HGLOBAL(h.0);
    let size = GlobalSize(hg);
    if size == 0 {
        return None;
    }
    let ptr = GlobalLock(hg);
    if ptr.is_null() {
        return None;
    }
    let slice = std::slice::from_raw_parts(ptr as *const u8, size);
    let out = slice.to_vec();
    let _ = GlobalUnlock(hg);
    Some(out)
}

/// Read an image from the clipboard (RGBA) using CF_DIBV5 / CF_DIB / PNG with retries.
pub fn read_image() -> Option<(u32, u32, Vec<u8>)> {
    if !open_clipboard_retry() {
        return None;
    }
    let png_name: Vec<u16> = "PNG\0".encode_utf16().collect();
    let png_fmt = unsafe { RegisterClipboardFormatW(PCWSTR(png_name.as_ptr())) };
    let mut result: Option<(u32, u32, Vec<u8>)> = None;
    unsafe {
        for fmt in [CF_DIBV5.0 as u32, CF_DIB.0 as u32] {
            if let Some(bytes) = read_format_bytes(fmt) {
                if let Some(img) = decode_dib(&bytes) {
                    result = Some(img);
                    break;
                }
            }
        }
        if result.is_none() && png_fmt != 0 {
            if let Some(bytes) = read_format_bytes(png_fmt) {
                if let Ok(img) = image::load_from_memory(&bytes) {
                    let rgba = img.to_rgba8();
                    result = Some((rgba.width(), rgba.height(), rgba.into_raw()));
                }
            }
        }
        let _ = CloseClipboard();
    }
    result
}
