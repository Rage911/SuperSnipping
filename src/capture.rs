//! Захват экрана. Основной способ GDI: он не держит видеокарту и не зависает вместе с ней.
//! Если GDI отдал сплошную черноту, пробуем Desktop Duplication.

use crate::draw::Canvas;
use crate::shot::Shot;
use crate::util::{intersect, rect, rh, rw};
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED,
};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{
    BitBlt, DeleteObject, EnumDisplayMonitors, GetDC, HDC, HMONITOR, ReleaseDC, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Interface, Result};

/// Прямоугольник, охватывающий все мониторы.
pub fn virtual_screen() -> RECT {
    unsafe {
        rect(
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

fn blit_screen(c: &Canvas, r: &RECT) -> Result<()> {
    unsafe {
        let screen = GetDC(None);
        let res = BitBlt(
            c.dc,
            0,
            0,
            rw(r),
            rh(r),
            Some(screen),
            r.left,
            r.top,
            SRCCOPY,
        );
        ReleaseDC(None, screen);
        res
    }
}

/// Чёрная ли часть холста; координаты экранные, `r` это место холста на экране.
fn is_black(c: &Canvas, r: &RECT, part: &RECT) -> bool {
    let px = c.pixels();
    (part.top..part.bottom).all(|y| {
        let i = (((y - r.top) * c.w + part.left - r.left) * 4) as usize;
        px[i..i + (rw(part) * 4) as usize]
            .chunks_exact(4)
            .all(|p| p[0] == 0 && p[1] == 0 && p[2] == 0)
    })
}

fn monitors() -> Vec<RECT> {
    unsafe extern "system" fn add(_: HMONITOR, _: HDC, r: *mut RECT, l: LPARAM) -> BOOL {
        unsafe { (*(l.0 as *mut Vec<RECT>)).push(*r) };
        true.into()
    }
    let mut v: Vec<RECT> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(add), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// Снимает прямоугольник экрана.
pub fn grab(r: &RECT) -> Result<Canvas> {
    let mut c = Canvas::new(rw(r), rh(r))?;
    let gdi = blit_screen(&c, r);
    let mut rescued = false;
    // Чёрным может быть один монитор из нескольких, например с полноэкранной игрой.
    for part in monitors().iter().filter_map(|m| intersect(m, r)) {
        if (gdi.is_err() || is_black(&c, r, &part)) && duplicate(&mut c, r, &part).is_ok() {
            rescued = true;
        }
    }
    if !rescued {
        // Чёрный экран бывает и на самом деле, поэтому сам по себе он не ошибка.
        gdi?;
    }
    Ok(c)
}

/// Кадр для живого перевода: без курсора и без запасного способа, который занял бы видеокарту.
pub fn grab_quick(r: &RECT) -> Result<Shot> {
    let c = Canvas::new(rw(r), rh(r))?;
    blit_screen(&c, r)?;
    Ok(c.crop(&rect(0, 0, c.w, c.h))
        .expect("canvas is never empty"))
}

pub fn grab_shot(r: &RECT) -> Result<Shot> {
    let c = grab(r)?;
    Ok(c.crop(&rect(0, 0, c.w, c.h))
        .expect("canvas is never empty"))
}

/// Кадр для записи: без проверок, с курсором.
pub fn grab_frame(c: &Canvas, r: &RECT) -> Result<()> {
    blit_screen(c, r)?;
    draw_cursor(c.dc, r);
    Ok(())
}

fn draw_cursor(dc: HDC, r: &RECT) {
    unsafe {
        let mut ci = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if GetCursorInfo(&mut ci).is_err() || ci.flags != CURSOR_SHOWING {
            return;
        }
        let mut ii = ICONINFO::default();
        if GetIconInfo(ci.hCursor.into(), &mut ii).is_err() {
            return;
        }
        let _ = DrawIconEx(
            dc,
            ci.ptScreenPos.x - r.left - ii.xHotspot as i32,
            ci.ptScreenPos.y - r.top - ii.yHotspot as i32,
            ci.hCursor.into(),
            0,
            0,
            0,
            None,
            DI_NORMAL,
        );
        let _ = DeleteObject(ii.hbmMask.into());
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(ii.hbmColor.into());
        }
    }
}

/// Desktop Duplication для части экрана `part`; остальной холст не трогает.
fn duplicate(c: &mut Canvas, r: &RECT, part: &RECT) -> Result<()> {
    let mut any = false;
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            a += 1;
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                let desc = output.GetDesc()?;
                let Some(part) = intersect(&desc.DesktopCoordinates, part) else {
                    continue;
                };
                // Повёрнутые мониторы отдают повёрнутую картинку; такой случай не поддержан.
                if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY
                    && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED
                {
                    continue;
                }
                if duplicate_output(c, r, &adapter, &output, &desc.DesktopCoordinates, &part)
                    .is_ok()
                {
                    any = true;
                }
            }
        }
    }
    if any {
        Ok(())
    } else {
        Err(DXGI_ERROR_NOT_FOUND.into())
    }
}

unsafe fn duplicate_output(
    c: &mut Canvas,
    r: &RECT,
    adapter: &IDXGIAdapter1,
    output: &IDXGIOutput,
    desktop: &RECT,
    part: &RECT,
) -> Result<()> {
    unsafe {
        let mut device = None;
        let mut ctx = None;
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )?;
        let (Some(device), Some(ctx)) = (device, ctx) else {
            return Err(DXGI_ERROR_UNSUPPORTED.into());
        };
        let dup = output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)?;
        // Первый кадр иногда пустой, поэтому ждём кадр с картинкой, но недолго.
        for _ in 0..3 {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res = None;
            if dup.AcquireNextFrame(100, &mut info, &mut res).is_err() {
                continue;
            }
            if info.LastPresentTime == 0 {
                let _ = dup.ReleaseFrame();
                continue;
            }
            let Some(res) = res else { continue };
            let tex: ID3D11Texture2D = res.cast()?;
            let mut d = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut d);
            if d.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                return Err(DXGI_ERROR_UNSUPPORTED.into());
            }
            d.Usage = D3D11_USAGE_STAGING;
            d.BindFlags = 0;
            d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            d.MiscFlags = 0;
            let mut copy = None;
            device.CreateTexture2D(&d, None, Some(&mut copy))?;
            let copy = copy.ok_or(DXGI_ERROR_UNSUPPORTED)?;
            ctx.CopyResource(&copy, &tex);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let (cw, n) = (c.w, (rw(part) * 4) as usize);
            let dst = c.pixels_mut();
            for y in part.top..part.bottom {
                let src = (map.pData as *const u8)
                    .add((y - desktop.top) as usize * map.RowPitch as usize)
                    .add((part.left - desktop.left) as usize * 4);
                let i = (((y - r.top) * cw + part.left - r.left) * 4) as usize;
                dst[i..i + n].copy_from_slice(std::slice::from_raw_parts(src, n));
            }
            ctx.Unmap(&copy, 0);
            let _ = dup.ReleaseFrame();
            return Ok(());
        }
        Err(DXGI_ERROR_WAIT_TIMEOUT.into())
    }
}
