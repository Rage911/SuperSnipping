//! Окно с вопросом от самой Windows: крупный заголовок, пояснение, ссылки и галочка.

use crate::util::{pw, w};
use crate::win;
use windows::Win32::Foundation::{HWND, LPARAM, S_OK, WPARAM};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{IDYES, SW_SHOWNORMAL};
use windows::core::{BOOL, HRESULT, PCSTR, PCWSTR, w as wide};

pub struct Dialog<'a> {
    pub title: &'a str,
    pub main: &'a str,
    /// Ссылки записываются как в HTML: `<a href="…">…</a>`.
    pub text: &'a str,
    /// Подпись галочки, если она нужна.
    pub tick: Option<&'a str>,
    pub buttons: TASKDIALOG_COMMON_BUTTON_FLAGS,
}

pub struct Answer {
    pub yes: bool,
    pub ticked: bool,
}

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
        open_page(Some(hwnd), PCWSTR(link.0 as *const u16));
    }
    S_OK
}

/// Открывает страницу в браузере.
pub fn open_page(owner: Option<HWND>, address: PCWSTR) {
    unsafe {
        ShellExecuteW(
            owner,
            wide!("open"),
            address,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Показывает окно и ждёт, пока его закроют. Закрытое без ответа значит «нет».
pub fn show(owner: Option<HWND>, d: &Dialog) -> Answer {
    let mut answer = Answer {
        yes: false,
        ticked: false,
    };
    let (title, main, text) = (w(d.title), w(d.main), w(d.text));
    let tick = d.tick.map(w);
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner.unwrap_or_default(),
        hInstance: win::instance(),
        dwFlags: TDF_ENABLE_HYPERLINKS | TDF_USE_HICON_MAIN | TDF_ALLOW_DIALOG_CANCELLATION,
        dwCommonButtons: d.buttons,
        pszWindowTitle: pw(&title),
        Anonymous1: TASKDIALOGCONFIG_0 {
            hMainIcon: win::app_icon(),
        },
        pszMainInstruction: pw(&main),
        pszContent: pw(&text),
        pszVerificationText: tick.as_ref().map_or(PCWSTR::null(), |s| pw(s)),
        pfCallback: Some(event),
        ..Default::default()
    };
    // Функция есть только в новой версии библиотеки, поэтому берём её во время работы.
    unsafe {
        let Ok(lib) = LoadLibraryW(wide!("comctl32.dll")) else {
            return answer;
        };
        if let Some(f) = GetProcAddress(lib, PCSTR(c"TaskDialogIndirect".as_ptr() as *const u8)) {
            let show: Show = std::mem::transmute(f);
            let (mut button, mut ticked) = (0, BOOL::default());
            if show(&config, &mut button, std::ptr::null_mut(), &mut ticked).is_ok() {
                answer.yes = button == IDYES.0;
                answer.ticked = ticked.as_bool();
            }
        }
    }
    answer
}
