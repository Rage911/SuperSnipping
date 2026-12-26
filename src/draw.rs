//! Рисование: холст GDI с прямым доступом к пикселям и сглаженные фигуры.

use crate::util::{pw, w};
use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::core::{Error, Result, w as wide};

/// Цвет 0xRRGGBB.
pub type Color = u32;

pub fn colorref(c: Color) -> COLORREF {
    COLORREF((c & 0xff) << 16 | (c & 0xff00) | (c >> 16) & 0xff)
}

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub bg: Color,
    pub panel: Color,
    pub text: Color,
    pub dim: Color,
    pub hover: Color,
    pub press: Color,
    pub accent: Color,
    /// Текст поверх цвета `accent`.
    pub on_accent: Color,
    pub border: Color,
    pub bad: Color,
}

impl Theme {
    pub fn system() -> Theme {
        let mut v = 1u32;
        let mut n = 4u32;
        unsafe {
            let _ = RegGetValueW(
                HKEY_CURRENT_USER,
                wide!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                wide!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                None,
                Some(&mut v as *mut _ as *mut _),
                Some(&mut n),
            );
        }
        if v == 0 {
            Theme {
                dark: true,
                bg: 0x202020,
                panel: 0x2b2b2b,
                text: 0xf3f3f3,
                dim: 0xa6a6a6,
                hover: 0x3a3a3a,
                press: 0x333333,
                accent: 0x4cc2ff,
                on_accent: 0x000000,
                border: 0x454545,
                bad: 0xff99a4,
            }
        } else {
            Theme {
                dark: false,
                bg: 0xffffff,
                panel: 0xf3f3f3,
                text: 0x1b1b1b,
                dim: 0x5f5f5f,
                hover: 0xe3e3e3,
                press: 0xd8d8d8,
                accent: 0x0067c0,
                on_accent: 0xffffff,
                border: 0xcfcfcf,
                bad: 0xc42b1c,
            }
        }
    }
}

/// Картинка BGRA, на которой можно рисовать сглаженные фигуры.
pub struct Pix<'a> {
    pub px: &'a mut [u8],
    pub w: i32,
    pub h: i32,
}

type P = (f32, f32);

fn segment_distance(p: P, a: P, b: P) -> f32 {
    let (pax, pay) = (p.0 - a.0, p.1 - a.1);
    let (bax, bay) = (b.0 - a.0, b.1 - a.1);
    let len = bax * bax + bay * bay;
    let t = if len > 0.0 {
        ((pax * bax + pay * bay) / len).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (pax - bax * t).hypot(pay - bay * t)
}

/// Расстояние до треугольника: внутри отрицательное.
fn triangle_distance(p: P, t: [P; 3]) -> f32 {
    let mut d = f32::MAX;
    let mut pos = true;
    let mut neg = true;
    for i in 0..3 {
        let (a, b) = (t[i], t[(i + 1) % 3]);
        d = d.min(segment_distance(p, a, b));
        let cross = (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
        pos &= cross >= 0.0;
        neg &= cross <= 0.0;
    }
    if pos || neg { -d } else { d }
}

fn round_box_distance(p: P, r: &RECT, radius: f32) -> f32 {
    let (hw, hh) = (
        (r.right - r.left) as f32 / 2.0,
        (r.bottom - r.top) as f32 / 2.0,
    );
    let (cx, cy) = (r.left as f32 + hw, r.top as f32 + hh);
    let radius = radius.min(hw).min(hh);
    let qx = (p.0 - cx).abs() - hw + radius;
    let qy = (p.1 - cy).abs() - hh + radius;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
}

/// Овал, вписанный в прямоугольник, в виде замкнутой ломаной по часовой стрелке сверху.
/// На концах вытянутого овала точки сами ложатся гуще, поэтому углов не видно.
pub fn oval_points(r: &RECT) -> Vec<P> {
    let (rx, ry) = (
        (r.right - r.left) as f32 / 2.0,
        (r.bottom - r.top) as f32 / 2.0,
    );
    let (cx, cy) = (r.left as f32 + rx, r.top as f32 + ry);
    let n = ((rx + ry) as i32 / 2).clamp(48, 360);
    (0..=n)
        .map(|i| {
            let t = i as f32 / n as f32 * std::f32::consts::TAU;
            (cx + rx * t.sin(), cy - ry * t.cos())
        })
        .collect()
}

/// Как далеко от края линии достаёт неоновое свечение.
fn glow_reach(width: f32) -> f32 {
    width * 4.5
}

/// Запас вокруг неоновой линии для границ рисунка.
pub fn neon_pad(width: f32) -> f32 {
    width / 2.0 + glow_reach(width) + 1.0
}

/// Сторона плитки, которыми обходится большая фигура.
const TILE: i32 = 16;
/// От середины плитки до самой дальней точки 11,4, и ещё немного на округление.
const FAR: f32 = 13.0;

fn pixels(r: &RECT) -> impl Iterator<Item = (i32, i32)> + use<> {
    let (l, rgt) = (r.left, r.right);
    (r.top..r.bottom).flat_map(move |y| (l..rgt).map(move |x| (x, y)))
}

impl Pix<'_> {
    /// Плитки прямоугольника, рядом с которыми проходит линия. Середину большого овала или
    /// пустоту вокруг длинной стрелки так можно пропустить, не считая каждый пиксель.
    fn tiles(&self, b: &RECT, near: impl Fn(P) -> bool) -> Vec<RECT> {
        let all = crate::util::rect(0, 0, self.w, self.h);
        let Some(b) = crate::util::intersect(b, &all) else {
            return Vec::new();
        };
        let mut v = Vec::new();
        for y in (b.top..b.bottom).step_by(TILE as usize) {
            for x in (b.left..b.right).step_by(TILE as usize) {
                let half = TILE as f32 / 2.0;
                if near((x as f32 + half, y as f32 + half)) {
                    v.push(RECT {
                        left: x,
                        top: y,
                        right: (x + TILE).min(b.right),
                        bottom: (y + TILE).min(b.bottom),
                    });
                }
            }
        }
        v
    }

    /// Проходит по пикселям прямоугольника; `f` возвращает покрытие от 0 до 1.
    fn cover(&mut self, b: &RECT, color: Color, alpha: f32, f: impl Fn(P) -> f32) {
        let c = [color & 0xff, (color >> 8) & 0xff, (color >> 16) & 0xff];
        for t in self.tiles(b, |p| f(p) > -FAR) {
            for (x, y) in pixels(&t) {
                let a = f((x as f32 + 0.5, y as f32 + 0.5)).clamp(0.0, 1.0) * alpha;
                if a <= 0.0 {
                    continue;
                }
                let i = ((y * self.w + x) * 4) as usize;
                for (k, &ch) in c.iter().enumerate() {
                    let old = self.px[i + k] as f32;
                    self.px[i + k] = (old + (ch as f32 - old) * a + 0.5) as u8;
                }
            }
        }
    }

    pub fn fill(&mut self, r: &RECT, color: Color) {
        self.cover(r, color, 1.0, |_| 1.0);
    }

    pub fn round_rect(&mut self, r: &RECT, radius: f32, color: Color) {
        self.cover(r, color, 1.0, |p| 0.5 - round_box_distance(p, r, radius));
    }

    pub fn round_frame(&mut self, r: &RECT, radius: f32, width: f32, color: Color) {
        let pad = width.ceil() as i32 + 1;
        let b = crate::util::inflate(r, pad);
        self.cover(&b, color, 1.0, |p| {
            0.5 + width / 2.0 - round_box_distance(p, r, radius).abs()
        });
    }

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, color: Color) {
        self.line((cx, cy), (cx, cy), r * 2.0, color);
    }

    pub fn line(&mut self, a: P, b: P, width: f32, color: Color) {
        let bb = bounds(&[a, b], width / 2.0 + 1.0);
        self.cover(&bb, color, 1.0, |p| {
            0.5 + width / 2.0 - segment_distance(p, a, b)
        });
    }

    /// Стрелка с остриём ровно в точке `b`.
    pub fn arrow(&mut self, a: P, b: P, width: f32, color: Color) {
        let len = (b.0 - a.0).hypot(b.1 - a.1);
        if len < 1.0 {
            return;
        }
        let (ux, uy) = ((b.0 - a.0) / len, (b.1 - a.1) / len);
        let head = (width * 4.5).min(len * 0.6);
        let half = head * 0.52;
        let base = (b.0 - ux * head, b.1 - uy * head);
        let tri = [
            b,
            (base.0 - uy * half, base.1 + ux * half),
            (base.0 + uy * half, base.1 - ux * half),
        ];
        // Древко заходит внутрь наконечника, чтобы между ними не было щели.
        let neck = (base.0 + ux * head * 0.2, base.1 + uy * head * 0.2);
        let width = width.min(head * 0.5);
        self.cover(&arrow_bounds(a, b, width), color, 1.0, |p| {
            let shaft = segment_distance(p, a, neck) - width / 2.0;
            0.5 - shaft.min(triangle_distance(p, tri))
        });
    }

    /// Овал, вписанный в прямоугольник.
    pub fn oval(&mut self, r: &RECT, width: f32, color: Color) {
        self.pen(&oval_points(r), width, color);
    }

    /// Неоновая трубка: светлая середина и цветное свечение вокруг. `f` возвращает
    /// расстояние до середины линии. Видна и на светлом, и на тёмном фоне.
    fn neon(&mut self, b: &RECT, width: f32, color: Color, f: impl Fn(P) -> f32) {
        self.neon_near(b, width, color, &f, &f);
    }

    /// То же, но плитки выбираются по `least`: это расстояние до линии или меньше него.
    fn neon_near(
        &mut self,
        b: &RECT,
        width: f32,
        color: Color,
        f: impl Fn(P) -> f32,
        least: impl Fn(P) -> f32,
    ) {
        let c = [color & 0xff, (color >> 8) & 0xff, (color >> 16) & 0xff].map(|v| v as f32);
        let (half, reach) = (width / 2.0, glow_reach(width));
        for t in self.tiles(b, |p| least(p) < half + reach + FAR) {
            for (x, y) in pixels(&t) {
                let d = f((x as f32 + 0.5, y as f32 + 0.5));
                let out = (d - half).max(0.0);
                if out >= reach {
                    continue;
                }
                let fade = 1.0 - out / reach;
                let near = (-out / (width * 0.8)).exp() * 0.7;
                let far = (-out / (width * 2.0)).exp() * 0.35;
                let glow = (near + far).min(1.0) * fade * fade;
                let tube = (half + 0.5 - d).clamp(0.0, 1.0);
                // К середине трубки цвет светлеет почти до белого.
                let white = (1.0 - d / half.max(0.5)).clamp(0.0, 1.0).sqrt() * 0.85;
                let i = ((y * self.w + x) * 4) as usize;
                for (k, ch) in c.iter().enumerate() {
                    let old = self.px[i + k] as f32;
                    let lit = old + (ch - old) * glow;
                    let core = ch + (255.0 - ch) * white;
                    self.px[i + k] = (lit + (core - lit) * tube + 0.5) as u8;
                }
            }
        }
    }

    pub fn neon_arrow(&mut self, a: P, b: P, width: f32, color: Color) {
        let len = (b.0 - a.0).hypot(b.1 - a.1);
        if len < 1.0 {
            return;
        }
        let (ux, uy) = ((b.0 - a.0) / len, (b.1 - a.1) / len);
        let head = (width * 6.0).min(len * 0.5);
        let side = |s: f32| {
            let (sin, cos) = (0.5 * s).sin_cos();
            (
                b.0 - (ux * cos - uy * sin) * head,
                b.1 - (uy * cos + ux * sin) * head,
            )
        };
        let (l, r) = (side(1.0), side(-1.0));
        let bb = bounds(&[a, b, l, r], neon_pad(width));
        self.neon(&bb, width, color, |p| {
            segment_distance(p, a, b)
                .min(segment_distance(p, b, l))
                .min(segment_distance(p, b, r))
        });
    }

    pub fn neon_frame(&mut self, r: &RECT, radius: f32, width: f32, color: Color) {
        let b = crate::util::inflate(r, neon_pad(width).ceil() as i32);
        self.neon(&b, width, color, |p| round_box_distance(p, r, radius).abs());
    }

    pub fn neon_oval(&mut self, r: &RECT, width: f32, color: Color) {
        self.neon_pen(&oval_points(r), width, color);
    }

    pub fn neon_pen(&mut self, pts: &[P], width: f32, color: Color) {
        if pts.is_empty() {
            return;
        }
        let pad = neon_pad(width);
        let bb = bounds(pts, pad);
        let (x0, y0) = (bb.left.max(0), bb.top.max(0));
        let (x1, y1) = (bb.right.min(self.w), bb.bottom.min(self.h));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let mw = (x1 - x0) as usize;
        let mut near = vec![f32::MAX; mw * (y1 - y0) as usize];
        for i in 0..pts.len().max(2) - 1 {
            let (a, b) = (pts[i], pts[(i + 1).min(pts.len() - 1)]);
            // По середине плитки решается судьба всей плитки, поэтому берём с запасом в её половину.
            let s = bounds(&[a, b], pad + TILE as f32 / 2.0);
            for y in s.top.max(y0)..s.bottom.min(y1) {
                for x in s.left.max(x0)..s.right.min(x1) {
                    let m = &mut near[(y - y0) as usize * mw + (x - x0) as usize];
                    *m = m.min(segment_distance((x as f32 + 0.5, y as f32 + 0.5), a, b));
                }
            }
        }
        let area = RECT {
            left: x0,
            top: y0,
            right: x1,
            bottom: y1,
        };
        // Середина крайней плитки может лежать за границей рисунка.
        self.neon(&area, width, color, |p| {
            let x = (p.0 as i32).clamp(x0, x1 - 1) - x0;
            let y = (p.1 as i32).clamp(y0, y1 - 1) - y0;
            near[y as usize * mw + x as usize]
        });
    }

    /// Карандаш: линия от руки.
    pub fn pen(&mut self, pts: &[P], width: f32, color: Color) {
        self.stroke(pts, width, color, false);
    }

    /// Маркер: на светлом умножает цвет, поэтому текст остаётся чёрным. На тёмном умножение
    /// незаметно, и там цвет просвечивает поверх.
    pub fn marker(&mut self, pts: &[P], width: f32, color: Color) {
        self.stroke(pts, width, color, true);
    }

    fn stroke(&mut self, pts: &[P], width: f32, color: Color, marker: bool) {
        if pts.is_empty() {
            return;
        }
        let bb = bounds(pts, width / 2.0 + 1.0);
        let (x0, y0) = (bb.left.max(0), bb.top.max(0));
        let (x1, y1) = (bb.right.min(self.w), bb.bottom.min(self.h));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let mw = (x1 - x0) as usize;
        let mut mask = vec![0f32; mw * (y1 - y0) as usize];
        let last = pts.len().max(2) - 1;
        for i in 0..last {
            let (a, b) = (pts[i], pts[(i + 1).min(pts.len() - 1)]);
            let s = bounds(&[a, b], width / 2.0 + 1.0);
            for y in s.top.max(y0)..s.bottom.min(y1) {
                for x in s.left.max(x0)..s.right.min(x1) {
                    let d = segment_distance((x as f32 + 0.5, y as f32 + 0.5), a, b);
                    let m = &mut mask[(y - y0) as usize * mw + (x - x0) as usize];
                    *m = m.max((0.5 + width / 2.0 - d).clamp(0.0, 1.0));
                }
            }
        }
        let (mut light, mut n) = (0f32, 0f32);
        for y in y0..y1 {
            for x in x0..x1 {
                let m = mask[(y - y0) as usize * mw + (x - x0) as usize];
                let i = ((y * self.w + x) * 4) as usize;
                let p = &self.px[i..i + 3];
                light += m * (p[0] as f32 * 0.11 + p[1] as f32 * 0.59 + p[2] as f32 * 0.3);
                n += m;
            }
        }
        let dark = light / n.max(1.0) < 110.0;
        let c = [color & 0xff, (color >> 8) & 0xff, (color >> 16) & 0xff];
        for y in y0..y1 {
            for x in x0..x1 {
                let m = mask[(y - y0) as usize * mw + (x - x0) as usize];
                if m > 0.0 {
                    let i = ((y * self.w + x) * 4) as usize;
                    for (k, &ch) in c.iter().enumerate() {
                        let old = self.px[i + k] as f32;
                        let new = if !marker {
                            ch as f32
                        } else if dark {
                            old + (ch as f32 - old) * 0.4
                        } else {
                            old * ch as f32 / 255.0
                        };
                        self.px[i + k] = (old + (new - old) * m + 0.5) as u8;
                    }
                }
            }
        }
    }
}

pub fn bounds(pts: &[P], pad: f32) -> RECT {
    let (mut l, mut t, mut r, mut b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in pts {
        l = l.min(p.0);
        t = t.min(p.1);
        r = r.max(p.0);
        b = b.max(p.1);
    }
    RECT {
        left: (l - pad).floor() as i32,
        top: (t - pad).floor() as i32,
        right: (r + pad).ceil() as i32,
        bottom: (b + pad).ceil() as i32,
    }
}

pub fn arrow_bounds(a: P, b: P, width: f32) -> RECT {
    bounds(&[a, b], width * 2.5 + 2.0)
}

/// Холст: контекст GDI поверх обычного массива пикселей.
pub struct Canvas {
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    pub w: i32,
    pub h: i32,
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Result<Canvas> {
        let (w, h) = (w.max(1), h.max(1));
        let bi = BITMAPINFO {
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
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return Err(Error::from_thread());
            }
            let mut bits = std::ptr::null_mut();
            match CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bmp) if !bits.is_null() => {
                    let old = SelectObject(dc, bmp.into());
                    SetBkMode(dc, TRANSPARENT);
                    Ok(Canvas {
                        dc,
                        bmp,
                        old,
                        bits: bits as *mut u8,
                        w,
                        h,
                    })
                }
                other => {
                    let _ = DeleteDC(dc);
                    Err(other.err().unwrap_or_else(Error::from_thread))
                }
            }
        }
    }

    pub fn pixels(&self) -> &[u8] {
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts(self.bits, (self.w * self.h * 4) as usize)
        }
    }

    pub fn pixels_mut(&mut self) -> &mut [u8] {
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize)
        }
    }

    pub fn pix(&mut self) -> Pix<'_> {
        let (w, h) = (self.w, self.h);
        Pix {
            px: self.pixels_mut(),
            w,
            h,
        }
    }

    /// Копия, затемнённая вдвое.
    pub fn dimmed(&self) -> Result<Canvas> {
        let mut c = Canvas::new(self.w, self.h)?;
        for (d, s) in c
            .pixels_mut()
            .chunks_exact_mut(4)
            .zip(self.pixels().chunks_exact(4))
        {
            let v = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
            d.copy_from_slice(&((v >> 1) & 0x7f7f_7f7f).to_le_bytes());
        }
        Ok(c)
    }

    /// Вырезает часть холста (координаты обрезаются по его границам).
    pub fn crop(&self, r: &RECT) -> Option<crate::shot::Shot> {
        let r = crate::util::intersect(r, &crate::util::rect(0, 0, self.w, self.h))?;
        let src = self.pixels();
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let mut px = Vec::with_capacity((w * h * 4) as usize);
        for y in r.top..r.bottom {
            let i = ((y * self.w + r.left) * 4) as usize;
            px.extend_from_slice(&src[i..i + (w * 4) as usize]);
        }
        for p in px.chunks_exact_mut(4) {
            p[3] = 255;
        }
        Some(crate::shot::Shot::new(w, h, px))
    }

    pub fn blit(&self, to: HDC, x: i32, y: i32, src: &RECT) {
        unsafe {
            let _ = BitBlt(
                to,
                x,
                y,
                src.right - src.left,
                src.bottom - src.top,
                Some(self.dc),
                src.left,
                src.top,
                SRCCOPY,
            );
        }
    }

    pub fn text(&self, s: &str, r: &RECT, font: HFONT, color: Color, flags: DRAW_TEXT_FORMAT) {
        if s.is_empty() {
            return;
        }
        let mut t: Vec<u16> = s.encode_utf16().collect();
        let mut r = *r;
        unsafe {
            let old = SelectObject(self.dc, font.into());
            SetTextColor(self.dc, colorref(color));
            DrawTextW(
                self.dc,
                &mut t,
                &mut r,
                flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
            );
            SelectObject(self.dc, old);
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

pub fn text_width(s: &str, font: HFONT) -> i32 {
    let t: Vec<u16> = s.encode_utf16().collect();
    let mut size = SIZE::default();
    unsafe {
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, font.into());
        let _ = GetTextExtentPoint32W(dc, &t, &mut size);
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
    }
    size.cx
}

/// Шрифт заданного кегля в точках. Удаляет его тот, кто создал.
pub fn make_font(face: &str, height: i32, weight: i32) -> HFONT {
    let mut lf = LOGFONTW {
        lfHeight: -height,
        lfWeight: weight,
        lfCharSet: DEFAULT_CHARSET,
        lfQuality: CLEARTYPE_QUALITY,
        ..Default::default()
    };
    for (d, s) in lf.lfFaceName.iter_mut().take(31).zip(face.encode_utf16()) {
        *d = s;
    }
    unsafe { CreateFontIndirectW(&lf) }
}

fn has_font(face: &str) -> bool {
    unsafe extern "system" fn found(
        _: *const LOGFONTW,
        _: *const TEXTMETRICW,
        _: u32,
        l: windows::Win32::Foundation::LPARAM,
    ) -> i32 {
        unsafe { *(l.0 as *mut bool) = true };
        0
    }
    let name = w(face);
    let mut yes = false;
    unsafe {
        let dc = CreateCompatibleDC(None);
        EnumFontFamiliesW(
            dc,
            pw(&name),
            Some(found),
            windows::Win32::Foundation::LPARAM(&mut yes as *mut bool as isize),
        );
        let _ = DeleteDC(dc);
    }
    yes
}

/// Шрифты одного окна под его DPI.
pub struct Fonts {
    pub ui: HFONT,
    pub icon: HFONT,
}

impl Fonts {
    pub fn new(dpi: u32) -> Fonts {
        let icons = if has_font("Segoe Fluent Icons") {
            "Segoe Fluent Icons"
        } else {
            "Segoe MDL2 Assets"
        };
        Fonts {
            ui: make_font("Segoe UI", crate::util::px(13, dpi), 400),
            icon: make_font(icons, crate::util::px(16, dpi), 400),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.ui.into());
            let _ = DeleteObject(self.icon.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::rect;

    fn white(w: i32, h: i32) -> Vec<u8> {
        vec![255; (w * h * 4) as usize]
    }

    fn at(px: &[u8], w: i32, x: i32, y: i32) -> [u8; 3] {
        let i = ((y * w + x) * 4) as usize;
        [px[i + 2], px[i + 1], px[i]]
    }

    #[test]
    fn arrow_tip_and_shaft_are_painted() {
        let mut px = white(100, 60);
        Pix {
            px: &mut px,
            w: 100,
            h: 60,
        }
        .arrow((10.0, 30.0), (90.0, 30.0), 4.0, 0xff0000);
        assert_eq!(at(&px, 100, 40, 30), [255, 0, 0]);
        assert_eq!(at(&px, 100, 80, 30), [255, 0, 0]);
        assert_eq!(at(&px, 100, 40, 40), [255, 255, 255]);
        // Щели между древком и наконечником нет.
        for x in 12..86 {
            assert_eq!(at(&px, 100, x, 30), [255, 0, 0], "x={x}");
        }
    }

    #[test]
    fn marker_keeps_black_text_black() {
        let mut px = white(60, 40);
        let i = ((20 * 60 + 30) * 4) as usize;
        px[i..i + 3].fill(0);
        Pix {
            px: &mut px,
            w: 60,
            h: 40,
        }
        .marker(&[(5.0, 20.0), (55.0, 20.0)], 12.0, 0xffff00);
        assert_eq!(at(&px, 60, 30, 20), [0, 0, 0]);
        assert_eq!(at(&px, 60, 20, 20), [255, 255, 0]);
        assert_eq!(at(&px, 60, 20, 35), [255, 255, 255]);
    }

    #[test]
    fn marker_is_visible_on_dark_background() {
        let mut px = [30u8, 30, 30, 255].repeat(60 * 40);
        Pix {
            px: &mut px,
            w: 60,
            h: 40,
        }
        .marker(&[(5.0, 20.0), (55.0, 20.0)], 12.0, 0xffff00);
        let [r, g, b] = at(&px, 60, 30, 20);
        assert!(r > 100 && g > 100 && b < 40, "{r} {g} {b}");
    }

    /// Пропуск плиток не должен менять ни одного пикселя, какой бы плоской ни была фигура.
    #[test]
    fn skipping_tiles_changes_nothing() {
        let (w, h) = (420, 150);
        let blank = [90u8, 60, 30, 255].repeat((w * h) as usize);
        for size in (1..110).step_by(9) {
            for width in [1.0, 4.5] {
                for r in [rect(35, 17, 350, size), rect(200, 9, size, 130)] {
                    let pts = oval_points(&r);
                    let d = |p| {
                        pts.windows(2)
                            .map(|s| segment_distance(p, s[0], s[1]))
                            .fold(f32::MAX, f32::min)
                    };
                    let (mut fast, mut full) = (blank.clone(), blank.clone());
                    Pix {
                        px: &mut fast,
                        w,
                        h,
                    }
                    .neon_oval(&r, width, 0x00e5ff);
                    let all = rect(0, 0, w, h);
                    Pix {
                        px: &mut full,
                        w,
                        h,
                    }
                    .neon_near(&all, width, 0x00e5ff, d, |_| 0.0);
                    assert!(fast == full, "{r:?} {width}");
                }
            }
        }
    }

    /// Свечение плоского овала сходит на нет, а не обрывается.
    #[test]
    fn flat_oval_glow_has_no_hard_edge() {
        let (w, h) = (400, 80);
        let mut px = [20u8, 20, 20, 255].repeat((w * h) as usize);
        Pix { px: &mut px, w, h }.neon_oval(&rect(60, 32, 280, 12), 4.0, 0xff2bd6);
        for (x, y) in pixels(&rect(1, 1, w - 1, h - 1)) {
            // Снаружи, правее правого конца, соседние точки отличаются плавно.
            if x > 345 {
                let (a, b) = (at(&px, w, x, y)[0], at(&px, w, x - 1, y)[0]);
                assert!(a.abs_diff(b) < 90, "{x},{y}: {a} {b}");
            }
        }
        let edge = (0..h).map(|y| at(&px, w, 340 + 22, y)[0]).max().unwrap();
        assert!(edge < 30, "{edge}");
    }

    /// То же для линии от руки: сравниваем с честным расстоянием до каждого отрезка.
    #[test]
    fn neon_pen_has_no_notches() {
        let (w, h) = (420, 300);
        let pts: Vec<P> = (0..=60)
            .map(|i| {
                let t = i as f32 / 60.0 * std::f32::consts::TAU;
                (210.0 + 170.0 * t.sin(), 150.0 - 120.0 * t.cos())
            })
            .collect();
        for width in [1.0, 1.5, 2.5, 6.0] {
            let blank = [20u8, 20, 20, 255].repeat((w * h) as usize);
            let (mut fast, mut full) = (blank.clone(), blank);
            Pix {
                px: &mut fast,
                w,
                h,
            }
            .neon_pen(&pts, width, 0x00e5ff);
            let d = |p| {
                pts.windows(2)
                    .map(|s| segment_distance(p, s[0], s[1]))
                    .fold(f32::MAX, f32::min)
            };
            let all = rect(0, 0, w, h);
            Pix {
                px: &mut full,
                w,
                h,
            }
            .neon_near(&all, width, 0x00e5ff, d, |_| 0.0);
            assert!(fast == full, "{width}");
        }
    }

    #[test]
    fn oval_is_a_ring() {
        let mut px = white(120, 80);
        Pix {
            px: &mut px,
            w: 120,
            h: 80,
        }
        .oval(&rect(20, 10, 80, 60), 4.0, 0x0000ff);
        for (x, y) in [(20, 40), (99, 40), (60, 10), (60, 69)] {
            assert_eq!(at(&px, 120, x, y), [0, 0, 255], "{x},{y}");
        }
        for (x, y) in [(60, 40), (22, 12), (5, 40)] {
            assert_eq!(at(&px, 120, x, y), [255, 255, 255], "{x},{y}");
        }
    }

    #[test]
    fn neon_glows_on_dark_and_on_white() {
        for back in [20u8, 255] {
            let mut px = [back, back, back, 255].repeat(160 * 100);
            Pix {
                px: &mut px,
                w: 160,
                h: 100,
            }
            .neon_oval(&rect(30, 20, 100, 60), 4.0, 0xff2bd6);
            // Середина трубки светлая, рядом чистый цвет, вдали фон не тронут.
            let [r, g, b] = at(&px, 160, 80, 20);
            assert!(r > 240 && g > 150 && b > 220, "core {r} {g} {b}");
            let glow = at(&px, 160, 80, 15);
            let most = glow.iter().map(|&v| v.abs_diff(back)).max().unwrap();
            assert!(most > 40, "glow {glow:?} on {back}");
            assert_eq!(at(&px, 160, 80, 50), [back; 3]);
        }
    }

    #[test]
    fn pen_paints_solid_colour() {
        let mut px = [30u8, 30, 30, 255].repeat(60 * 40);
        Pix {
            px: &mut px,
            w: 60,
            h: 40,
        }
        .pen(&[(5.0, 20.0), (30.0, 20.0), (55.0, 20.0)], 6.0, 0x3366cc);
        assert_eq!(at(&px, 60, 40, 20), [0x33, 0x66, 0xcc]);
        assert_eq!(at(&px, 60, 40, 30), [30, 30, 30]);
    }

    #[test]
    fn shapes_outside_the_picture_do_not_panic() {
        let mut px = white(20, 20);
        let mut p = Pix {
            px: &mut px,
            w: 20,
            h: 20,
        };
        p.arrow((-50.0, -50.0), (80.0, 90.0), 5.0, 0);
        p.marker(&[(-100.0, -100.0)], 10.0, 0);
        p.marker(&[(-10.0, 5.0), (40.0, 5.0)], 10.0, 0);
        p.round_frame(&rect(-5, -5, 60, 60), 4.0, 3.0, 0);
        p.round_rect(&rect(15, 15, 50, 50), 4.0, 0);
        p.oval(&rect(-30, -30, 90, 40), 3.0, 0);
        p.oval(&rect(5, 5, 0, 0), 3.0, 0);
        p.pen(&[(-10.0, 5.0), (40.0, 5.0)], 10.0, 0);
        p.neon_arrow((-50.0, -50.0), (80.0, 90.0), 5.0, 0);
        p.neon_frame(&rect(-5, -5, 60, 60), 4.0, 3.0, 0);
        p.neon_oval(&rect(-30, -30, 90, 40), 3.0, 0);
        p.neon_pen(&[(-10.0, 5.0), (40.0, 5.0)], 5.0, 0);
        p.neon_pen(&[(-300.0, 5.0)], 5.0, 0);
    }

    #[test]
    fn crop_is_clamped_to_the_canvas() {
        let mut c = Canvas::new(10, 10).unwrap();
        c.pix().fill(&rect(5, 5, 5, 5), 0x112233);
        let s = c.crop(&rect(5, 5, 50, 50)).unwrap();
        assert_eq!((s.w, s.h), (5, 5));
        assert_eq!(&s.px[..4], &[0x33, 0x22, 0x11, 255]);
        assert!(c.crop(&rect(20, 20, 5, 5)).is_none());
    }
}
