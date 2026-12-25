//! Горячие клавиши. Обычные сочетания регистрируются в Windows, а занятые
//! (например, Win+Shift+S) ловит перехватчик клавиатуры в отдельном потоке.

use crate::util::{WM_COMBO, WM_HOOKED, post};
use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering::SeqCst};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const ALT: u32 = 1;
pub const CTRL: u32 = 2;
pub const SHIFT: u32 = 4;
pub const WIN: u32 = 8;

/// Сочетание: модификаторы как в `RegisterHotKey` и код клавиши.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Combo {
    pub mods: u32,
    pub vk: u32,
}

const NAMED: &[(&str, u32)] = &[
    ("PrintScreen", 0x2c),
    ("Insert", 0x2d),
    ("Delete", 0x2e),
    ("Home", 0x24),
    ("End", 0x23),
    ("PageUp", 0x21),
    ("PageDown", 0x22),
    ("Pause", 0x13),
    ("ScrollLock", 0x91),
    ("Space", 0x20),
    ("Tab", 0x09),
    ("Enter", 0x0d),
    ("Left", 0x25),
    ("Up", 0x26),
    ("Right", 0x27),
    ("Down", 0x28),
    (";", 0xba),
    ("=", 0xbb),
    (",", 0xbc),
    ("-", 0xbd),
    (".", 0xbe),
    ("/", 0xbf),
    ("`", 0xc0),
    ("[", 0xdb),
    ("\\", 0xdc),
    ("]", 0xdd),
    ("'", 0xde),
];

fn key_name(vk: u32) -> String {
    if let Some((n, _)) = NAMED.iter().find(|(_, v)| *v == vk) {
        return (*n).into();
    }
    match vk {
        0x30..=0x39 | 0x41..=0x5a => (vk as u8 as char).to_string(),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        0x70..=0x87 => format!("F{}", vk - 0x6f),
        _ => format!("Key{vk}"),
    }
}

fn key_code(s: &str) -> Option<u32> {
    if let Some((_, v)) = NAMED.iter().find(|(n, _)| n.eq_ignore_ascii_case(s)) {
        return Some(*v);
    }
    let up = s.to_ascii_uppercase();
    let number = |prefix: &str| up.strip_prefix(prefix).and_then(|n| n.parse::<u32>().ok());
    if let [c @ (b'0'..=b'9' | b'A'..=b'Z')] = up.as_bytes() {
        return Some(*c as u32);
    }
    if let Some(n) = number("NUM").filter(|n| *n <= 9) {
        return Some(0x60 + n);
    }
    if let Some(n) = number("KEY").filter(|n| (1..255).contains(n)) {
        return Some(n);
    }
    number("F")
        .filter(|n| (1..=24).contains(n))
        .map(|n| 0x6f + n)
}

impl Combo {
    pub fn parse(s: &str) -> Option<Combo> {
        let mut mods = 0;
        let mut vk = None;
        for part in s.split('+').map(str::trim).filter(|p| !p.is_empty()) {
            match part.to_ascii_lowercase().as_str() {
                "alt" => mods |= ALT,
                "ctrl" => mods |= CTRL,
                "shift" => mods |= SHIFT,
                "win" => mods |= WIN,
                _ if vk.is_some() => return None,
                _ => vk = Some(key_code(part)?),
            }
        }
        let c = Combo { mods, vk: vk? };
        c.usable().then_some(c)
    }

    /// Обычную букву без модификаторов занимать нельзя: её станет невозможно напечатать.
    pub fn usable(self) -> bool {
        let function = matches!(self.vk, 0x70..=0x87 | 0x2c | 0x13 | 0x91);
        function || self.mods & (ALT | CTRL | WIN) != 0
    }

    pub fn pack(self) -> u32 {
        self.mods << 16 | self.vk
    }

    pub fn unpack(v: u32) -> Combo {
        Combo {
            mods: v >> 16,
            vk: v & 0xffff,
        }
    }
}

impl fmt::Display for Combo {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for (bit, name) in [(CTRL, "Ctrl"), (WIN, "Win"), (ALT, "Alt"), (SHIFT, "Shift")] {
            if self.mods & bit != 0 {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(&key_name(self.vk))
    }
}

// ---- Перехватчик ----

pub const SLOTS: usize = 3;
/// Сочетания, которые ловит перехватчик; 0 означает «пусто».
static HOOKED: [AtomicU32; SLOTS] = [const { AtomicU32::new(0) }; SLOTS];
static TARGET: AtomicIsize = AtomicIsize::new(0);
/// Окно настроек, которое ждёт новое сочетание.
static LISTENER: AtomicIsize = AtomicIsize::new(0);
/// Клавиша, нажатие которой мы проглотили: её отпускание тоже надо проглотить.
static SWALLOWED: AtomicU32 = AtomicU32::new(0);
static THREAD: Mutex<Option<(u32, std::thread::JoinHandle<()>)>> = Mutex::new(None);

fn is_modifier(vk: u32) -> bool {
    matches!(vk, 0x10..=0x12 | 0xa0..=0xa5 | 0x5b | 0x5c)
}

fn mods_down() -> u32 {
    let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000 != 0 };
    let mut m = 0;
    if down(VK_MENU) {
        m |= ALT;
    }
    if down(VK_CONTROL) {
        m |= CTRL;
    }
    if down(VK_SHIFT) {
        m |= SHIFT;
    }
    if down(VK_LWIN) || down(VK_RWIN) {
        m |= WIN;
    }
    m
}

/// Пустая клавиша: после неё Windows не откроет меню «Пуск», когда отпустят Win.
fn tap_dummy_key() {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0xff),
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    unsafe {
        SendInput(
            &[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)],
            size_of::<INPUT>() as i32,
        );
    }
}

unsafe extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let vk = k.vkCode;
        let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        if vk != 0xff && !is_modifier(vk) && on_key(vk, down) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

/// Возвращает `true`, если клавишу не нужно отдавать другим программам.
fn on_key(vk: u32, down: bool) -> bool {
    if !down {
        return SWALLOWED.compare_exchange(vk, 0, SeqCst, SeqCst).is_ok();
    }
    // Автоповтор уже пойманной клавиши.
    if SWALLOWED.load(SeqCst) == vk {
        return true;
    }
    let combo = Combo {
        mods: mods_down(),
        vk,
    };
    let listener = LISTENER.swap(0, SeqCst);
    if listener != 0 {
        SWALLOWED.store(vk, SeqCst);
        tap_dummy_key();
        post(listener, WM_COMBO, combo.pack() as usize, 0);
        return true;
    }
    for (i, slot) in HOOKED.iter().enumerate() {
        if slot.load(SeqCst) == combo.pack() {
            SWALLOWED.store(vk, SeqCst);
            tap_dummy_key();
            post(TARGET.load(SeqCst), WM_HOOKED, i, 0);
            return true;
        }
    }
    false
}

/// Запускает или останавливает поток перехватчика по необходимости.
fn refresh_hook() {
    let needed = LISTENER.load(SeqCst) != 0 || HOOKED.iter().any(|s| s.load(SeqCst) != 0);
    let mut thread = THREAD.lock().unwrap();
    if needed && thread.is_none() {
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || unsafe {
            let hook =
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), Some(crate::win::instance()), 0);
            // Очередь сообщений должна существовать до того, как нам пришлют WM_QUIT.
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            let _ = tx.send(GetCurrentThreadId());
            if let Ok(hook) = hook {
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {}
                let _ = UnhookWindowsHookEx(hook);
            }
        });
        if let Ok(id) = rx.recv() {
            *thread = Some((id, handle));
        }
    } else if !needed && let Some((id, handle)) = thread.take() {
        unsafe {
            let _ = PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        let _ = handle.join();
        SWALLOWED.store(0, SeqCst);
    }
}

/// Включает сочетания; номер в массиве это номер действия.
pub fn apply(hwnd: HWND, combos: [Option<Combo>; SLOTS]) {
    TARGET.store(hwnd.0 as isize, SeqCst);
    // Сначала освобождаем все старые сочетания: новое может совпасть с одним из них.
    for i in 0..SLOTS {
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), i as i32);
        }
    }
    for (i, combo) in combos.into_iter().enumerate() {
        let taken = |c: &Combo| unsafe {
            let mods = HOT_KEY_MODIFIERS(c.mods) | MOD_NOREPEAT;
            RegisterHotKey(Some(hwnd), i as i32, mods, c.vk).is_err()
        };
        let hooked = combo.filter(taken).map_or(0, Combo::pack);
        HOOKED[i].store(hooked, SeqCst);
    }
    refresh_hook();
}

/// Ждёт следующее нажатое сочетание и присылает его окну через `WM_COMBO`.
pub fn listen(hwnd: HWND) {
    LISTENER.store(hwnd.0 as isize, SeqCst);
    refresh_hook();
}

pub fn stop_listening() {
    LISTENER.store(0, SeqCst);
    refresh_hook();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for s in [
            "Win+Shift+A",
            "Ctrl+Alt+F12",
            "PrintScreen",
            "Ctrl+Win+Alt+Shift+Num5",
            "Ctrl+`",
            "Alt+Key174",
        ] {
            let c = Combo::parse(s).unwrap_or_else(|| panic!("{s}"));
            assert_eq!(c.to_string(), s);
            assert_eq!(Combo::unpack(c.pack()), c);
        }
    }

    #[test]
    fn rejects_keys_that_would_break_typing() {
        for s in [
            "",
            "A",
            "Shift+A",
            "Ctrl+",
            "Ctrl+A+B",
            "Ctrl+Oops",
            "Enter",
        ] {
            assert!(Combo::parse(s).is_none(), "{s}");
        }
    }
}
