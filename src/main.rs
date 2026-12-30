//! SuperSnipping: лёгкие ножницы с переводом.

#![windows_subsystem = "windows"]

mod about;
mod animate;
mod api;
mod app;
mod capture;
mod clip;
mod clipboard;
mod config;
mod countdown;
mod dialog;
mod draw;
mod edit;
mod frame;
mod home;
mod hotkey;
mod http;
mod i18n;
mod inplace;
mod language;
mod layer;
mod live;
mod local;
mod nest;
mod ocr;
mod overlay;
mod panel;
mod player;
mod record;
mod secrets;
mod settings;
mod shot;

mod strip;
#[cfg(test)]
mod tests;
mod track;
mod translate;
mod update;
mod util;
mod win;

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCSTR, w as wide};

/// Записывает сбой в `error.log`, чтобы его можно было разобрать.
fn log_panics() {
    std::panic::set_hook(Box::new(|info| {
        let path = config::data_dir().join("error.log");
        let line = format!(
            "{} {} {info}\r\n",
            util::file_stamp(),
            env!("CARGO_PKG_VERSION")
        );
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = std::io::Write::write_all(&mut f, line.as_bytes());
        }
    }));
}

/// Разрешает тёмные меню и полосы прокрутки. Функция не описана в документации,
/// поэтому, если её нет, просто остаёмся со светлыми.
fn allow_dark_menus() {
    unsafe {
        let Ok(lib) = LoadLibraryW(wide!("uxtheme.dll")) else {
            return;
        };
        if let Some(f) = GetProcAddress(lib, PCSTR(135 as *const u8)) {
            let set: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set(1);
        }
    }
}

/// Запускает другую копию программы вместо этой.
fn launch(exe: &std::path::Path, tray: bool) {
    if let Err(e) = update::launch(exe, tray) {
        // После обновления рядом лежит прежняя версия: без неё человек остался бы ни с чем.
        if update::restore().is_ok() {
            let _ = update::launch(exe, tray);
        }
        let s = util::w(&format!("{}\n{e}", exe.display()));
        unsafe {
            MessageBoxW(None, util::pw(&s), wide!("SuperSnipping"), MB_ICONERROR);
        }
    }
}

fn main() {
    log_panics();
    let tray_only = std::env::args().any(|a| a == "--tray");
    unsafe {
        let name = app::instance_name();
        let (mutex, title) = (util::w(&format!("Local\\{name}")), util::w(&name));
        let mutex = CreateMutexW(None, false, util::pw(&mutex));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // Программа уже запущена: просим её показать окно и выходим.
            if !tray_only && let Ok(h) = FindWindowW(win::CLASS, util::pw(&title)) {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = PostMessageW(Some(h), util::WM_SECOND_LAUNCH, WPARAM(0), LPARAM(0));
            }
            return;
        }
        // Новая копия должна увидеть, что места уже никто не занимает.
        let free = || {
            if let Ok(m) = mutex {
                let _ = CloseHandle(m);
            }
        };
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        allow_dark_menus();
        if !tray_only && let Some(exe) = nest::settle() {
            free();
            return launch(&exe, false);
        }
        win::register_classes();
        if let Err(e) = app::start() {
            let s = util::w(&e.message());
            MessageBoxW(None, util::pw(&s), wide!("SuperSnipping"), MB_ICONERROR);
            return;
        }
        if !tray_only {
            app::open_home();
        }
        app::look_for_update();

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
                let root = GetAncestor(msg.hwnd, GA_ROOT);
                let _ = PostMessageW(Some(root), util::WM_ESCAPE, WPARAM(0), LPARAM(0));
            }
            if let Some(h) = app::settings_hwnd()
                && IsDialogMessageW(h, &msg).as_bool()
            {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // Окон больше нет, поэтому новый запуск не должен искать среди них наше.
        free();
        app::wait_for_jobs();
        if let Some(tray) = app::again() {
            launch(&update::exe(), tray);
        }
    }
}
