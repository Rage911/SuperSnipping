//! Буфер обмена: картинка, текст и файл.

use crate::shot::Shot;
use crate::util::w;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use windows::Win32::Foundation::{HANDLE, HWND, POINT};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardOwner, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Shell::DROPFILES;
use windows::core::{Result, w as wide};

struct Open;

/// Сколько раз содержимое меняла сама программа.
static CHANGES: AtomicU32 = AtomicU32::new(0);

/// Отметка о том, что сейчас в буфере обмена. Она меняется, когда программа кладёт туда новое,
/// и пропадает, когда это делает другая программа.
pub fn stamp(owner: HWND) -> Option<u32> {
    let ours = unsafe { GetClipboardOwner() }.is_ok_and(|h| h == owner);
    ours.then(|| CHANGES.load(Relaxed))
}

impl Open {
    /// Открывает буфер обмена и очищает его.
    fn new(owner: HWND) -> Result<Open> {
        let open = Open::more(owner)?;
        unsafe { EmptyClipboard()? };
        CHANGES.fetch_add(1, Relaxed);
        Ok(open)
    }

    /// Открывает буфер обмена, чтобы добавить к тому, что мы в него только что положили.
    fn more(owner: HWND) -> Result<Open> {
        // Буфер может держать другая программа, поэтому пробуем несколько раз.
        let mut tries = 0;
        loop {
            match unsafe { OpenClipboard(Some(owner)) } {
                Ok(()) => break,
                Err(e) if tries >= 10 => return Err(e),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(15)),
            }
            tries += 1;
        }
        Ok(Open)
    }

    fn put(&self, format: u32, parts: &[&[u8]]) -> Result<()> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        unsafe {
            let mem = GlobalAlloc(GMEM_MOVEABLE, len.max(1))?;
            let mut p = GlobalLock(mem) as *mut u8;
            if p.is_null() {
                return Err(windows::core::Error::from_thread());
            }
            for part in parts {
                std::ptr::copy_nonoverlapping(part.as_ptr(), p, part.len());
                p = p.add(part.len());
            }
            let _ = GlobalUnlock(mem);
            SetClipboardData(format, Some(HANDLE(mem.0)))?;
        }
        Ok(())
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn bytes_of<T>(v: &T) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v as *const T as *const u8, size_of::<T>()) }
}

pub fn put_image(owner: HWND, shot: &Shot) -> Result<()> {
    let head = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: shot.w,
        biHeight: shot.h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: shot.px.len() as u32,
        ..Default::default()
    };
    // В буфере обмена строки идут снизу вверх.
    let row = (shot.w * 4) as usize;
    let mut flipped = Vec::with_capacity(shot.px.len());
    for line in shot.px.chunks_exact(row).rev() {
        flipped.extend_from_slice(line);
    }
    let png = shot.png().ok();
    let open = Open::new(owner)?;
    if let Some(png) = &png {
        let _ = open.put(unsafe { RegisterClipboardFormatW(wide!("PNG")) }, &[png]);
    }
    open.put(CF_DIB.0 as u32, &[bytes_of(&head), &flipped])
}

pub fn put_text(owner: HWND, text: &str) -> Result<()> {
    let t = w(&text.replace("\r\n", "\n").replace('\n', "\r\n"));
    let bytes = unsafe { std::slice::from_raw_parts(t.as_ptr() as *const u8, t.len() * 2) };
    Open::new(owner)?.put(CF_UNICODETEXT.0 as u32, &[bytes])
}

pub fn clear(owner: HWND) {
    let _ = Open::new(owner);
}

/// Кладёт анимацию: мессенджеры и почта возьмут её как файл, а Office прочитает сами данные.
/// Неподвижную картинку рядом не кладём, иначе программы вставляли бы её вместо анимации.
pub fn put_gif(owner: HWND, path: &Path) -> Result<()> {
    put_file(owner, path)?;
    if let Ok(data) = std::fs::read(path) {
        let _ = Open::more(owner)
            .and_then(|o| o.put(unsafe { RegisterClipboardFormatW(wide!("GIF")) }, &[&data]));
    }
    Ok(())
}

/// Кладёт файл так, как это делает Проводник: его можно вставить в чат или папку.
pub fn put_file(owner: HWND, path: &Path) -> Result<()> {
    let head = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        pt: POINT::default(),
        fNC: false.into(),
        fWide: true.into(),
    };
    let mut name = w(&path.to_string_lossy());
    name.push(0);
    let bytes = unsafe { std::slice::from_raw_parts(name.as_ptr() as *const u8, name.len() * 2) };
    let open = Open::new(owner)?;
    open.put(CF_HDROP.0 as u32, &[bytes_of(&head), bytes])?;
    // При вставке в папку файл копируется, а не переезжает.
    const COPY: u32 = 1;
    let effect = unsafe { RegisterClipboardFormatW(wide!("Preferred DropEffect")) };
    let _ = open.put(effect, &[&COPY.to_le_bytes()]);
    Ok(())
}
