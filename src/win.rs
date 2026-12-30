//! Окна: один общий оконный класс и обработчик сообщений на каждое окно.
//!
//! Обработчик получает `&self`, поэтому состояние окон хранится в `Cell` и `RefCell`.
//! Правило для всего кода: не вызывать функции Win32, пока `RefCell` занят,
//! потому что Windows может тут же прислать этому же окну новое сообщение.

use crate::util::{pw, w};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAK, DWMWA_CLOAKED, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmGetWindowAttribute, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{COLOR_3DFACE, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, Result, w as wide};

pub trait Handler {
    /// `None` означает «пусть сообщение обработает Windows».
    fn on(&self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT>;
}

thread_local! {
    static HANDLERS: RefCell<HashMap<isize, Rc<dyn Handler>>> = RefCell::new(HashMap::new());
}

pub const CLASS: PCWSTR = wide!("SuperSnippingWindow");
const DIALOG_CLASS: PCWSTR = wide!("SuperSnippingDialog");

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let key = hwnd.0 as isize;
    let handler = HANDLERS.with(|m| m.borrow().get(&key).cloned());
    let answer = handler.as_ref().and_then(|h| h.on(hwnd, msg, wp, lp));
    if msg == WM_NCDESTROY {
        let gone = HANDLERS.with(|m| m.borrow_mut().remove(&key));
        drop(gone);
    }
    answer.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
}

pub fn instance() -> HINSTANCE {
    unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() }
}

pub fn app_icon() -> HICON {
    unsafe { LoadIconW(Some(instance()), PCWSTR(1 as *const u16)).unwrap_or_default() }
}

/// Значок для трея в точном размере, без размытия.
pub fn small_icon() -> HICON {
    thread_local! {
        static ICON: HICON = unsafe {
            LoadImageW(
                Some(instance()),
                PCWSTR(1 as *const u16),
                IMAGE_ICON,
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
                LR_DEFAULTCOLOR,
            )
            .map_or_else(|_| app_icon(), |h| HICON(h.0))
        };
    }
    ICON.with(|i| *i)
}

pub fn register_classes() {
    for (name, brush) in [
        (CLASS, HBRUSH::default()),
        (
            DIALOG_CLASS,
            HBRUSH((COLOR_3DFACE.0 + 1) as isize as *mut _),
        ),
    ] {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(window_proc),
            hInstance: instance(),
            hIcon: app_icon(),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            hbrBackground: brush,
            lpszClassName: name,
            ..Default::default()
        };
        unsafe {
            RegisterClassExW(&wc);
        }
    }
}

pub struct Spec<'a> {
    pub title: &'a str,
    pub style: WINDOW_STYLE,
    pub ex: WINDOW_EX_STYLE,
    pub rect: RECT,
    pub owner: Option<HWND>,
    pub dialog: bool,
}

/// Создаёт скрытое окно и привязывает к нему обработчик.
pub fn create(spec: Spec, handler: Rc<dyn Handler>) -> Result<HWND> {
    let title = w(spec.title);
    let hwnd = unsafe {
        CreateWindowExW(
            spec.ex,
            if spec.dialog { DIALOG_CLASS } else { CLASS },
            pw(&title),
            spec.style,
            spec.rect.left,
            spec.rect.top,
            spec.rect.right - spec.rect.left,
            spec.rect.bottom - spec.rect.top,
            spec.owner,
            None,
            Some(instance()),
            None,
        )?
    };
    HANDLERS.with(|m| m.borrow_mut().insert(hwnd.0 as isize, handler));
    Ok(hwnd)
}

fn set_dwm_flag(hwnd: HWND, attr: windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE, on: bool) {
    let v = BOOL::from(on);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            attr,
            &v as *const _ as *const _,
            size_of::<BOOL>() as u32,
        );
    }
}

pub fn dark_title(hwnd: HWND, dark: bool) {
    set_dwm_flag(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, dark);
}

/// Скругляет углы окна без заголовка. До Windows 11 углы остаются прямыми.
pub fn round_corners(hwnd: HWND) {
    let v = DWMWCP_ROUND;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &v as *const _ as *const _,
            size_of_val(&v) as u32,
        );
    }
}

pub fn no_animation(hwnd: HWND) {
    set_dwm_flag(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, true);
}

/// Мгновенно убирает окно с экрана, не меняя его места и порядка. Нужно на время снимка.
pub fn cloak(hwnd: HWND, on: bool) {
    set_dwm_flag(hwnd, DWMWA_CLOAK, on);
}

/// Окно действительно на экране: не спрятано и не скрыто самой Windows.
pub fn is_seen(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut _,
            size_of::<u32>() as u32,
        );
        IsWindowVisible(hwnd).as_bool() && cloaked == 0
    }
}

/// Окно принадлежит самой программе.
pub fn is_ours(hwnd: HWND) -> bool {
    let mut process = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut process));
        process == GetCurrentProcessId()
    }
}

/// Поднимает окно над всеми, в том числе над теми, что сами держатся поверх остальных.
pub fn raise(hwnd: HWND) {
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
    }
}

pub fn window_rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
    }
    r
}

pub fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
    }
    (r.right, r.bottom)
}

pub fn destroy(hwnd: HWND) {
    if !hwnd.is_invalid() {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// Отправляет сообщение всем окнам программы.
pub fn tell_all(msg: u32) {
    let all: Vec<isize> = HANDLERS.with(|m| m.borrow().keys().copied().collect());
    for h in all {
        crate::util::post(h, msg, 0, 0);
    }
}

/// Где лежат остальные видимые окна программы.
pub fn places(except: HWND) -> Vec<RECT> {
    let all: Vec<isize> = HANDLERS.with(|m| m.borrow().keys().copied().collect());
    all.into_iter()
        .map(|h| HWND(h as *mut _))
        .filter(|h| *h != except && unsafe { IsWindowVisible(*h) }.as_bool())
        .map(window_rect)
        .collect()
}

pub fn repaint(hwnd: HWND) {
    if !hwnd.is_invalid() {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        }
    }
}
