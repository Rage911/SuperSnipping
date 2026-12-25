//! Окно «О программе».

use crate::i18n::{T, t, tf};
use crate::util::{pw, w};
use crate::win;
use windows::Win32::Foundation::{HWND, LPARAM, S_OK, WPARAM};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{BOOL, HRESULT, PCSTR, PCWSTR, w as wide};

/// Адрес проекта на GitHub. Пока он пуст, ссылка в окне не показывается.
const PAGE: &str = "https://github.com/Rage911/SuperSnipping";
/// Страница, где автора можно угостить кофе.
const SUPPORT: &str = "https://ko-fi.com/rage911";

type Show =
    unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut BOOL) -> HRESULT;

unsafe extern "system" fn event(
    hwnd: HWND,
    msg: u32,
    _: WPARAM,
    link: LPARAM,
    _: isize,
) -> HRESULT {
    if msg == TDN_HYPERLINK_CLICKED.0 as u32 {
        unsafe {
            ShellExecuteW(
                Some(hwnd),
                wide!("open"),
                PCWSTR(link.0 as *const u16),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }
    S_OK
}

/// Показывает окно и ждёт, пока его закроют.
pub fn show(owner: HWND) {
    let mut text = format!(
        "{}\n\n{}",
        tf(T::AboutVersion, env!("CARGO_PKG_VERSION")),
        t(T::AboutWhat)
    );
    if !PAGE.is_empty() {
        text.push_str(&format!("\n\n<a href=\"{PAGE}\">{}</a>", t(T::AboutPage)));
    }
    text.push_str(&format!(
        "\n\n<a href=\"{SUPPORT}\">{}</a>",
        t(T::AboutSupport)
    ));
    let (title, name, text) = (w(t(T::About)), w("SuperSnipping"), w(&text));
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        hInstance: win::instance(),
        dwFlags: TDF_ENABLE_HYPERLINKS | TDF_USE_HICON_MAIN | TDF_ALLOW_DIALOG_CANCELLATION,
        dwCommonButtons: TDCBF_CLOSE_BUTTON,
        pszWindowTitle: pw(&title),
        Anonymous1: TASKDIALOGCONFIG_0 {
            hMainIcon: win::app_icon(),
        },
        pszMainInstruction: pw(&name),
        pszContent: pw(&text),
        pfCallback: Some(event),
        ..Default::default()
    };
    // Функция есть только в новой версии библиотеки, поэтому берём её во время работы.
    unsafe {
        let Ok(lib) = LoadLibraryW(wide!("comctl32.dll")) else {
            return;
        };
        if let Some(f) = GetProcAddress(lib, PCSTR(c"TaskDialogIndirect".as_ptr() as *const u8)) {
            let show: Show = std::mem::transmute(f);
            let none = std::ptr::null_mut;
            let _ = show(&config, none(), none(), std::ptr::null_mut());
        }
    }
}
