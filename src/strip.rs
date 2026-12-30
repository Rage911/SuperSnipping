//! Панель кнопок, которую рисуем сами: одинаковая на всех окнах программы.

use crate::draw::{Canvas, Color, Fonts, Theme, text_width};
use crate::util::{inside, lparam_xy, px, rect, rh, rw, w};
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DT_CENTER, DT_LEFT};
use windows::Win32::UI::Controls::{
    TOOLTIPS_CLASSW, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_DELTOOLW, TTM_SETMAXTIPWIDTH, TTS_ALWAYSTIP,
    TTS_NOPREFIX, TTTOOLINFOW, WM_MOUSELEAVE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR};

#[derive(Clone, Copy, PartialEq)]
pub enum Face {
    /// Значок из системного шрифта.
    Icon(char),
    Arrow,
    Frame,
    Oval,
    Dot(Color),
    None,
}

#[derive(Clone)]
pub struct Btn {
    pub id: u16,
    pub face: Face,
    pub label: String,
    pub tip: String,
    pub on: bool,
    pub enabled: bool,
    /// Кнопка открывает меню.
    pub menu: bool,
    /// Перед кнопкой стоит разделитель.
    pub gap: bool,
    pub danger: bool,
    /// Главная кнопка: выделена цветом.
    pub primary: bool,
    rc: RECT,
}

impl Btn {
    pub fn new(id: u16, face: Face, label: &str, tip: &str) -> Btn {
        Btn {
            id,
            face,
            label: label.into(),
            tip: tip.into(),
            on: false,
            enabled: true,
            menu: false,
            gap: false,
            danger: false,
            primary: false,
            rc: RECT::default(),
        }
    }
    pub fn on(mut self, v: bool) -> Btn {
        self.on = v;
        self
    }
    pub fn enabled(mut self, v: bool) -> Btn {
        self.enabled = v;
        self
    }
    pub fn menu(mut self) -> Btn {
        self.menu = true;
        self
    }
    pub fn gap(mut self) -> Btn {
        self.gap = true;
        self
    }
    pub fn danger(mut self) -> Btn {
        self.danger = true;
        self
    }
    pub fn primary(mut self) -> Btn {
        self.primary = true;
        self
    }

    /// Одна стрелка меню без значка и подписи: часть соседней кнопки.
    pub fn arrow(id: u16, tip: &str) -> Btn {
        Btn::new(id, Face::None, "", tip).menu()
    }

    fn is_arrow(&self) -> bool {
        self.menu && self.label.is_empty() && self.face == Face::None
    }
}

pub struct Strip {
    btns: RefCell<Vec<Btn>>,
    hot: Cell<u16>,
    down: Cell<u16>,
    tip: Cell<HWND>,
    tips: Cell<usize>,
}

pub const HEIGHT: i32 = 40;

impl Strip {
    pub fn new() -> Strip {
        Strip {
            btns: RefCell::new(Vec::new()),
            hot: Cell::new(0),
            down: Cell::new(0),
            tip: Cell::new(HWND::default()),
            tips: Cell::new(0),
        }
    }

    /// Раскладывает кнопки слева направо, начиная с высоты `top`, и возвращает ширину панели.
    pub fn set(&self, owner: HWND, fonts: &Fonts, dpi: u32, top: i32, mut btns: Vec<Btn>) -> i32 {
        let p = |v| px(v, dpi);
        let mut x = p(4);
        for b in &mut btns {
            if b.gap {
                x += p(9);
            }
            let mut bw = p(32);
            if !b.label.is_empty() {
                bw = text_width(&b.label, fonts.ui) + p(18);
                if b.face != Face::None {
                    bw += p(22);
                }
            }
            if b.menu {
                bw += p(14);
            }
            if b.is_arrow() {
                bw = p(20);
                x -= p(2);
            }
            if matches!(b.face, Face::Dot(_)) {
                bw = p(24);
            }
            b.rc = rect(x, top + p(4), bw, p(HEIGHT - 8));
            x += bw + p(2);
        }
        let rects: Vec<(RECT, String)> = btns.iter().map(|b| (b.rc, b.tip.clone())).collect();
        *self.btns.borrow_mut() = btns;
        self.set_tips(owner, &rects);
        x + p(2)
    }

    fn set_tips(&self, owner: HWND, rects: &[(RECT, String)]) {
        unsafe {
            if self.tip.get().is_invalid() {
                if let Ok(h) = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TRANSPARENT,
                    TOOLTIPS_CLASSW,
                    PCWSTR::null(),
                    WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
                    0,
                    0,
                    0,
                    0,
                    Some(owner),
                    None,
                    Some(crate::win::instance()),
                    None,
                ) {
                    SendMessageW(h, TTM_SETMAXTIPWIDTH, None, Some(LPARAM(400)));
                    self.tip.set(h);
                }
            }
            let tip = self.tip.get();
            if tip.is_invalid() {
                return;
            }
            let tool = |i: usize| TTTOOLINFOW {
                cbSize: size_of::<TTTOOLINFOW>() as u32,
                uFlags: TTF_SUBCLASS,
                hwnd: owner,
                uId: i + 1,
                ..Default::default()
            };
            for i in 0..self.tips.get() {
                let ti = tool(i);
                SendMessageW(
                    tip,
                    TTM_DELTOOLW,
                    None,
                    Some(LPARAM(&ti as *const _ as isize)),
                );
            }
            for (i, (rc, text)) in rects.iter().enumerate() {
                let mut text = w(text);
                let mut ti = tool(i);
                ti.rect = *rc;
                ti.lpszText = PWSTR(text.as_mut_ptr());
                if text.len() > 1 {
                    SendMessageW(
                        tip,
                        TTM_ADDTOOLW,
                        None,
                        Some(LPARAM(&ti as *const _ as isize)),
                    );
                }
            }
            self.tips.set(rects.len());
        }
    }

    pub fn paint(&self, c: &mut Canvas, fonts: &Fonts, th: &Theme, dpi: u32) {
        let p = |v| px(v, dpi);
        let btns = self.btns.borrow();
        for (i, b) in btns.iter().enumerate() {
            let r = b.rc;
            let k = dpi as f32 / 96.0;
            if b.gap {
                c.pix().fill(
                    &rect(r.left - p(6), r.top + p(6), p(1), p(HEIGHT - 20)),
                    th.border,
                );
            }
            let hot = b.enabled && self.hot.get() == b.id;
            let down = hot && self.down.get() == b.id;
            let back = if down {
                Some(th.press)
            } else if hot || b.on {
                Some(th.hover)
            } else {
                None
            };
            let dot = matches!(b.face, Face::Dot(_));
            if b.primary {
                let col = if hot {
                    mix(th.accent, th.panel)
                } else {
                    th.accent
                };
                c.pix().round_rect(&r, 5.0 * k, col);
                // Главная кнопка и её стрелка выглядят как одна: там, где они сходятся,
                // углы не скругляем.
                let side = p(6);
                let joint = rect(r.right - side, r.top, side, rh(&r));
                if btns.get(i + 1).is_some_and(|n| n.primary && n.is_arrow()) {
                    c.pix().fill(&joint, col);
                }
                if b.is_arrow() {
                    c.pix().fill(&rect(r.left, r.top, side, rh(&r)), col);
                    let line = rect(r.left, r.top + p(6), p(1), p(HEIGHT - 20));
                    c.pix().fill(&line, mix(th.accent, th.on_accent));
                }
            } else if let Some(col) = back.filter(|_| !dot) {
                c.pix().round_rect(&r, 5.0 * k, col);
            }
            let ink = if !b.enabled {
                th.border
            } else if b.primary {
                th.on_accent
            } else if b.danger {
                th.bad
            } else if b.on {
                th.accent
            } else {
                th.text
            };
            let icon_w = if b.label.is_empty() && !b.menu {
                rw(&r)
            } else {
                p(32)
            };
            let ic = rect(r.left, r.top, icon_w, r.bottom - r.top);
            let (cx, cy) = (
                (ic.left + ic.right) as f32 / 2.0,
                (ic.top + ic.bottom) as f32 / 2.0,
            );
            match b.face {
                Face::Icon(ch) => c.text(&ch.to_string(), &ic, fonts.icon, ink, DT_CENTER),
                Face::Arrow => c.pix().arrow(
                    (cx - 6.5 * k, cy + 6.5 * k),
                    (cx + 7.0 * k, cy - 7.0 * k),
                    1.9 * k,
                    ink,
                ),
                Face::Frame => {
                    let h = p(12);
                    let q = p(16);
                    let f = rect(cx as i32 - q / 2, cy as i32 - h / 2, q, h);
                    c.pix().round_frame(&f, 2.0 * k, 1.5 * k, ink);
                }
                Face::Oval => {
                    let h = p(12);
                    let q = p(17);
                    let f = rect(cx as i32 - q / 2, cy as i32 - h / 2, q, h);
                    c.pix().oval(&f, 1.5 * k, ink);
                }
                Face::Dot(col) => {
                    if b.on || hot {
                        c.pix().circle(cx, cy, 9.5 * k, ink);
                        c.pix().circle(cx, cy, 8.0 * k, th.panel);
                    }
                    c.pix().circle(cx, cy, 6.0 * k, col);
                }
                Face::None => {}
            }
            if !b.label.is_empty() {
                let mut t = r;
                t.left += if b.face == Face::None { p(9) } else { p(31) };
                c.text(&b.label, &t, fonts.ui, ink, DT_LEFT);
            }
            if b.menu {
                let x = if b.is_arrow() {
                    (r.left + r.right) / 2
                } else {
                    r.right - p(12)
                };
                let (x, y) = (x as f32, cy + 1.0 * k);
                let d = 3.0 * k;
                c.pix()
                    .line((x - d, y - d / 2.0), (x, y + d / 2.0), 1.2 * k, ink);
                c.pix()
                    .line((x + d, y - d / 2.0), (x, y + d / 2.0), 1.2 * k, ink);
            }
        }
    }

    fn hit(&self, x: i32, y: i32) -> u16 {
        self.btns
            .borrow()
            .iter()
            .find(|b| b.enabled && inside(&b.rc, x, y))
            .map_or(0, |b| b.id)
    }

    /// Где на экране открыть меню кнопки.
    pub fn below(&self, hwnd: HWND, id: u16) -> (i32, i32) {
        let rc = self.btns.borrow().iter().find(|b| b.id == id).map(|b| b.rc);
        let mut p = windows::Win32::Foundation::POINT::default();
        if let Some(r) = rc {
            p.x = r.left;
            p.y = r.bottom;
        }
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut p);
        }
        (p.x, p.y)
    }

    /// Обрабатывает мышь. Возвращает номер нажатой кнопки.
    pub fn mouse(&self, hwnd: HWND, msg: u32, _wp: WPARAM, lp: LPARAM) -> Option<u16> {
        let (x, y) = lparam_xy(lp);
        match msg {
            WM_MOUSEMOVE => {
                let id = self.hit(x, y);
                if self.hot.replace(id) != id {
                    crate::win::repaint(hwnd);
                }
                let mut t = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    let _ = TrackMouseEvent(&mut t);
                }
            }
            WM_MOUSELEAVE => {
                if self.hot.replace(0) != 0 {
                    crate::win::repaint(hwnd);
                }
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let id = self.hit(x, y);
                self.down.set(id);
                if id != 0 {
                    unsafe { SetCapture(hwnd) };
                    crate::win::repaint(hwnd);
                }
            }
            WM_LBUTTONUP => {
                let id = self.down.replace(0);
                if id != 0 {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    crate::win::repaint(hwnd);
                    if self.hit(x, y) == id {
                        return Some(id);
                    }
                }
            }
            _ => {}
        }
        None
    }
}

/// Смешивает два цвета в отношении 7:1.
fn mix(a: Color, b: Color) -> Color {
    let ch = |s: u32| (((a >> s) & 0xff) * 7 + ((b >> s) & 0xff)) / 8;
    ch(16) << 16 | ch(8) << 8 | ch(0)
}

/// Показывает меню и возвращает номер выбранного пункта (0, если ничего не выбрали).
/// Пункты: номер, текст, отмечен ли. Пустой текст это разделитель.
pub fn popup(hwnd: HWND, at: (i32, i32), items: &[(usize, String, bool)]) -> usize {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };
        for (id, text, on) in items {
            if text.is_empty() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            } else {
                // Знак & в меню означает подчёркивание следующей буквы.
                let t = w(&text.replace('&', "&&"));
                let flags = if *on {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(menu, flags, *id, PCWSTR(t.as_ptr()));
            }
        }
        // Меню закроется щелчком мимо него или по Esc, только если его окно активно.
        // Потом возвращаем фокус туда, где он был: в чат или игру.
        let before = GetForegroundWindow();
        let _ = SetForegroundWindow(hwnd);
        let r = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            at.0,
            at.1,
            None,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        // Если за это время открыли другое окно, не мешаем ему.
        if before != hwnd && !before.is_invalid() && GetForegroundWindow() == hwnd {
            let _ = SetForegroundWindow(before);
        }
        r.0 as usize
    }
}
