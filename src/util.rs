//! Мелкие помощники для работы с Win32.

use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    MonitorFromRect,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, PostMessageW, WM_APP};
use windows::core::PCWSTR;

/// Фоновый поток положил события в канал окна.
pub const WM_EVENTS: u32 = WM_APP + 1;
/// Рамка закреплённой области сдвинулась или изменила размер.
pub const WM_FRAME_MOVED: u32 = WM_APP + 2;
/// Не пора ли завершить программу: закрылось окно или закончилась фоновая работа.
pub const WM_QUIT_CHECK: u32 = WM_APP + 8;
/// Проигрыватель приготовил кадр записи.
pub const WM_FRAME: u32 = WM_APP + 9;
/// Пора задать отложенный вопрос.
pub const WM_ASK: u32 = WM_APP + 12;
/// Не пора ли предложить новую версию.
pub const WM_OFFER: u32 = WM_APP + 13;
/// Нажат Esc в окне программы.
pub const WM_ESCAPE: u32 = WM_APP + 3;
/// Событие значка в трее.
pub const WM_TRAY: u32 = WM_APP + 4;
/// Поймано сочетание клавиш для поля настроек (wparam = код сочетания).
pub const WM_COMBO: u32 = WM_APP + 5;
/// Сработала горячая клавиша, пойманная перехватчиком (wparam = номер действия).
pub const WM_HOOKED: u32 = WM_APP + 6;
/// Закреплённая область появилась, сдвинулась или исчезла.
pub const WM_AREA: u32 = WM_APP + 11;
/// Настройки изменились: окнам пора обновить кнопки.
pub const WM_NEW_SETTINGS: u32 = WM_APP + 10;
/// Вторая копия программы просит начать снимок.
pub const WM_SECOND_LAUNCH: u32 = WM_APP + 7;

/// Строка UTF-16 с завершающим нулём.
pub fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn pw(v: &[u16]) -> PCWSTR {
    debug_assert_eq!(v.last(), Some(&0));
    PCWSTR(v.as_ptr())
}

pub fn from_wide(v: &[u16]) -> String {
    let end = v.iter().position(|&c| c == 0).unwrap_or(v.len());
    String::from_utf16_lossy(&v[..end])
}

pub fn lparam_xy(l: LPARAM) -> (i32, i32) {
    (
        (l.0 & 0xffff) as i16 as i32,
        ((l.0 >> 16) & 0xffff) as i16 as i32,
    )
}

/// Переводит размер из «пикселей при 100 %» в пиксели экрана с данным DPI.
pub fn px(v: i32, dpi: u32) -> i32 {
    (v * dpi as i32 + 48) / 96
}

pub fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

pub fn rw(r: &RECT) -> i32 {
    r.right - r.left
}

pub fn rh(r: &RECT) -> i32 {
    r.bottom - r.top
}

pub fn inside(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

pub fn inflate(r: &RECT, d: i32) -> RECT {
    RECT {
        left: r.left - d,
        top: r.top - d,
        right: r.right + d,
        bottom: r.bottom + d,
    }
}

pub fn intersect(a: &RECT, b: &RECT) -> Option<RECT> {
    let r = RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    };
    (r.left < r.right && r.top < r.bottom).then_some(r)
}

pub fn union(a: &RECT, b: &RECT) -> RECT {
    if rw(a) <= 0 || rh(a) <= 0 {
        return *b;
    }
    if rw(b) <= 0 || rh(b) <= 0 {
        return *a;
    }
    RECT {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }
}

pub fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

fn monitor_info(m: HMONITOR) -> MONITORINFO {
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let _ = GetMonitorInfoW(m, &mut mi);
    }
    mi
}

/// Рабочая область (без панели задач) монитора, на котором лежит прямоугольник.
pub fn work_area(r: &RECT) -> RECT {
    monitor_info(unsafe { MonitorFromRect(r, MONITOR_DEFAULTTONEAREST) }).rcWork
}

/// Весь монитор под точкой.
pub fn monitor_at(x: i32, y: i32) -> RECT {
    monitor_info(unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) }).rcMonitor
}

pub fn dpi_at(r: &RECT) -> u32 {
    let (mut x, mut y) = (96, 96);
    unsafe {
        let m = MonitorFromRect(r, MONITOR_DEFAULTTONEAREST);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y);
    }
    x.max(96)
}

/// Подбирает место для окна рядом с областью: справа, слева, снизу, сверху,
/// а если нигде не помещается, то в углу экрана.
pub fn place_beside(area: &RECT, cw: i32, ch: i32, gap: i32) -> RECT {
    let wa = work_area(area);
    let cw = cw.min(rw(&wa));
    let ch = ch.min(rh(&wa));
    let y = area.top.clamp(wa.top, (wa.bottom - ch).max(wa.top));
    let x = area.left.clamp(wa.left, (wa.right - cw).max(wa.left));
    if area.right + gap + cw <= wa.right {
        rect(area.right + gap, y, cw, ch)
    } else if area.left - gap - cw >= wa.left {
        rect(area.left - gap - cw, y, cw, ch)
    } else if area.bottom + gap + ch <= wa.bottom {
        rect(x, area.bottom + gap, cw, ch)
    } else if area.top - gap - ch >= wa.top {
        rect(x, area.top - gap - ch, cw, ch)
    } else {
        // Целиком не помещается нигде. Лучше сделать окно ниже, чем закрыть им область.
        let below = wa.bottom - area.bottom - gap;
        let above = area.top - gap - wa.top;
        if below >= ch / 2 {
            rect(x, area.bottom + gap, cw, below)
        } else if above >= ch / 2 {
            rect(x, wa.top, cw, above)
        } else {
            rect(wa.right - cw - gap, wa.bottom - ch - gap, cw, ch)
        }
    }
}

/// Запомненное место окна. Монитор могли отключить или сменить, поэтому окно целиком
/// возвращается на ближайший экран.
pub fn fit_place((x, y, w, h): (i32, i32, i32, i32)) -> RECT {
    let r = rect(x, y, w, h);
    // У окна есть невидимые края: прижатое к краю экрана, оно немного выходит за него.
    fit_into(&r, &inflate(&work_area(&r), 8))
}

fn fit_into(r: &RECT, wa: &RECT) -> RECT {
    let (w, h) = (rw(r).min(rw(wa)), rh(r).min(rh(wa)));
    rect(
        r.left.clamp(wa.left, wa.right - w),
        r.top.clamp(wa.top, wa.bottom - h),
        w,
        h,
    )
}

/// Отправляет окну сообщение; безопасно вызывать из фонового потока.
pub fn post(hwnd: isize, msg: u32, wp: usize, lp: isize) {
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(wp), LPARAM(lp));
    }
}

/// Метка времени для имён файлов: `2026-12-24 153012`.
pub fn file_stamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}{:02}{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

pub fn clock() -> String {
    let t = unsafe { GetLocalTime() };
    format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
}

/// Имя будущего файла. Свободное имя подбирает `create` в фоновом потоке:
/// недоступная сетевая папка не должна подвешивать окна.
#[derive(Clone)]
pub struct NewFile {
    pub dir: PathBuf,
    pub base: String,
    pub ext: &'static str,
}

impl NewFile {
    /// Создаёт пустой файл и тем самым занимает имя.
    pub fn create(&self) -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(&self.dir)?;
        let mut n = 1;
        loop {
            let name = match n {
                1 => format!("{}.{}", self.base, self.ext),
                n => format!("{} ({n}).{}", self.base, self.ext),
            };
            let p = self.dir.join(name);
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&p)
            {
                Ok(_) => return Ok(p),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 10_000 => n += 1,
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinates_keep_their_sign() {
        let l = LPARAM(((-5i32 as u16 as isize) << 16) | (-7i32 as u16 as isize));
        assert_eq!(lparam_xy(l), (-7, -5));
    }

    #[test]
    fn names_never_repeat() {
        let dir = std::env::temp_dir().join(format!("supersnipping-names-{}", std::process::id()));
        let f = NewFile {
            dir: dir.clone(),
            base: "Снимок".into(),
            ext: "webp",
        };
        let names: Vec<_> = (0..3)
            .map(|_| {
                f.create()
                    .unwrap()
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, ["Снимок.webp", "Снимок (2).webp", "Снимок (3).webp"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn remembered_window_stays_on_the_screen() {
        let wa = rect(0, 0, 1000, 700);
        assert_eq!(
            fit_into(&rect(50, 60, 400, 300), &wa),
            rect(50, 60, 400, 300)
        );
        assert_eq!(
            fit_into(&rect(900, 650, 400, 300), &wa),
            rect(600, 400, 400, 300)
        );
        assert_eq!(
            fit_into(&rect(-3000, 10, 1200, 900), &wa),
            rect(0, 0, 1000, 700)
        );
    }

    #[test]
    fn rect_math() {
        let a = rect(0, 0, 10, 10);
        let b = rect(5, 5, 10, 10);
        assert_eq!(intersect(&a, &b), Some(rect(5, 5, 5, 5)));
        assert_eq!(intersect(&a, &rect(10, 0, 5, 5)), None);
        assert_eq!(union(&a, &b), rect(0, 0, 15, 15));
        assert_eq!(union(&RECT::default(), &b), b);
    }
}
