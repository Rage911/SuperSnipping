//! Окно «О программе».

use crate::dialog::{self, Dialog};
use crate::i18n::{T, t, tf};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Controls::TDCBF_CLOSE_BUTTON;

/// Адрес проекта на GitHub.
const PAGE: &str = "https://github.com/Rage911/SuperSnipping";
/// Страница, где автора можно угостить кофе.
const SUPPORT: &str = "https://ko-fi.com/rage911";

/// Показывает окно и ждёт, пока его закроют.
pub fn show(owner: HWND) {
    let text = format!(
        "{}\n\n{}\n\n<a href=\"{PAGE}\">{}</a>\n\n<a href=\"{SUPPORT}\">{}</a>",
        tf(T::AboutVersion, env!("CARGO_PKG_VERSION")),
        t(T::AboutWhat),
        t(T::AboutPage),
        t(T::AboutSupport)
    );
    dialog::show(
        Some(owner),
        &Dialog {
            title: t(T::About),
            main: "SuperSnipping",
            text: &text,
            tick: None,
            buttons: TDCBF_CLOSE_BUTTON,
        },
    );
}
