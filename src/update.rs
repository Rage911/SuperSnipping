//! Новая версия: узнать о ней на GitHub, загрузить и поставить на место прежней.
//!
//! Файл работающей программы нельзя переписать, но можно переименовать. Поэтому новая версия
//! загружается рядом, прежняя уступает ей имя, а убирают её уже при следующем запуске.

use crate::api::net_text;
use crate::http::{NetError, Url, fetch};
use crate::i18n::{T, t};
use crate::local::sha256;
use crate::util::{pw, w};
use std::ffi::c_void;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
};
use windows::core::w as wide;

const LATEST: &str = "https://api.github.com/repos/Rage911/SuperSnipping/releases/latest";
const FILES: &str = "https://github.com/Rage911/SuperSnipping/releases/download/";
/// Что нового в последней версии.
pub const NEWS: &str = "https://github.com/Rage911/SuperSnipping/releases/latest";
pub const NAME: &str = "SuperSnipping.exe";
/// Больше программа не бывает: лишнее значит, что загружается не она.
const MOST: u64 = 64 << 20;
const NEW: &str = ".update-new";
const OLD: &str = ".update-old";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Version([u32; 3]);

impl Version {
    /// Понимает только три числа через точку, можно с буквой `v` впереди.
    pub fn parse(s: &str) -> Option<Version> {
        let mut parts = s.strip_prefix('v').unwrap_or(s).split('.');
        let mut next = || parts.next()?.parse().ok();
        let v = Version([next()?, next()?, next()?]);
        parts.next().is_none().then_some(v)
    }

    /// Версия этой программы.
    pub fn own() -> Version {
        Version::parse(env!("CARGO_PKG_VERSION")).expect("version is three numbers")
    }

    /// Версия программы, которая лежит в файле.
    pub fn of(exe: &Path) -> Option<Version> {
        let path = w(&exe.to_string_lossy());
        unsafe {
            let size = GetFileVersionInfoSizeW(pw(&path), None);
            let mut data = vec![0u8; size as usize];
            GetFileVersionInfoW(pw(&path), None, size, data.as_mut_ptr() as *mut c_void).ok()?;
            let (mut at, mut n) = (std::ptr::null_mut(), 0);
            let found =
                VerQueryValueW(data.as_ptr() as *const c_void, wide!("\\"), &mut at, &mut n);
            if !found.as_bool() || (n as usize) < size_of::<VS_FIXEDFILEINFO>() {
                return None;
            }
            let i = std::ptr::read_unaligned(at as *const VS_FIXEDFILEINFO);
            let (hi, lo) = (i.dwFileVersionMS, i.dwFileVersionLS);
            Some(Version([hi >> 16, hi & 0xffff, lo >> 16]))
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let [a, b, c] = self.0;
        write!(f, "{a}.{b}.{c}")
    }
}

/// Последний выпуск на GitHub.
#[derive(Clone, PartialEq, Debug)]
pub struct Release {
    pub version: Version,
    url: String,
    size: u64,
    sha: String,
}

/// Секунды с 1970 года.
pub fn now() -> u64 {
    let d = SystemTime::now().duration_since(UNIX_EPOCH);
    d.unwrap_or_default().as_secs()
}

/// Пора ли снова узнавать о новой версии: раз в день, а если часы перевели назад, то сразу.
pub fn is_due(checked: u64, now: u64) -> bool {
    const DAY: u64 = 20 * 60 * 60;
    checked > now || now - checked >= DAY
}

/// Где узнавать о выпуске и откуда можно брать файлы. Проверочный запуск берёт их с этого же
/// компьютера.
fn source() -> (String, String) {
    match std::env::var("SUPERSNIPPING_UPDATES") {
        Ok(home) => (format!("{home}/latest"), format!("{home}/")),
        Err(_) => (LATEST.into(), FILES.into()),
    }
}

fn address(s: &str) -> Option<Url> {
    Url::parse(s).filter(|u| u.secure || u.is_local())
}

/// Последний выпуск. Если узнать не удалось, молчим: спросим при следующем запуске.
pub fn latest() -> Option<Release> {
    let (page, files) = source();
    let mut body = Vec::new();
    let status = fetch(
        &address(&page)?,
        &AtomicBool::new(false),
        &mut |_, chunk| {
            if body.len() < 1 << 20 {
                body.extend_from_slice(chunk);
            }
        },
    );
    (status == Ok(200)).then(|| read(&body, &files)).flatten()
}

fn read(json: &[u8], files: &str) -> Option<Release> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let version = Version::parse(v["tag_name"].as_str()?)?;
    let file = v["assets"].as_array()?.iter().find(|a| a["name"] == NAME)?;
    Some(Release {
        version,
        // Файл бывает только в нашем проекте, что бы ни было написано в ответе.
        url: file["browser_download_url"]
            .as_str()
            .filter(|u| u.starts_with(files))?
            .into(),
        size: file["size"].as_u64().filter(|s| (1..=MOST).contains(s))?,
        sha: file["digest"].as_str()?.strip_prefix("sha256:")?.into(),
    })
}

/// Файл программы. Запоминаем сразу: после переименования спрашивать об этом Windows поздно.
pub fn exe() -> PathBuf {
    static EXE: std::sync::LazyLock<PathBuf> =
        std::sync::LazyLock::new(|| std::env::current_exe().unwrap_or_default());
    EXE.clone()
}

fn beside(exe: &Path, mark: &str) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(mark);
    exe.with_file_name(name)
}

/// Можно ли заменить программу там, где она лежит.
pub fn is_allowed() -> bool {
    let probe = beside(&exe(), NEW);
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Загружает выпуск, проверяет его и ставит на место этой программы.
pub fn install(r: &Release, progress: &mut dyn FnMut(u32)) -> Result<(), String> {
    install_to(&exe(), r, progress)
}

fn install_to(exe: &Path, r: &Release, progress: &mut dyn FnMut(u32)) -> Result<(), String> {
    let url = address(&r.url).ok_or_else(|| t(T::ErrUrl).to_string())?;
    let (mut data, mut shown) = (Vec::with_capacity(r.size as usize), 0);
    let status = fetch(&url, &AtomicBool::new(false), &mut |status, chunk| {
        // Лишнего не копим: размер известен.
        if status == 200 && data.len() as u64 <= r.size {
            data.extend_from_slice(chunk);
            let p = (data.len() as u64 * 100 / r.size).min(100) as u32;
            if p != shown {
                shown = p;
                progress(p);
            }
        }
    });
    match status {
        Ok(200) => {}
        Ok(s) => return Err(format!("HTTP {s}")),
        Err(NetError::Cancelled) => return Err(String::new()),
        Err(e) => return Err(net_text(e).unwrap_or_default()),
    }
    if data.len() as u64 != r.size || sha256(&data) != r.sha {
        return Err(t(T::ErrDamaged).into());
    }
    let new = beside(exe, NEW);
    let done = std::fs::write(&new, &data).and_then(|()| replace(&new, exe));
    if done.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    done.map_err(|e| e.to_string())
}

/// Ставит файл `new` на место `exe`, даже если та программа сейчас работает. При неудаче
/// возвращает всё как было.
pub fn replace(new: &Path, exe: &Path) -> std::io::Result<()> {
    let old = beside(exe, OLD);
    std::fs::rename(exe, &old)?;
    std::fs::rename(new, exe).inspect_err(|_| {
        let _ = std::fs::rename(&old, exe);
    })
}

/// Возвращает прежнюю версию, если новую не удалось запустить: её мог не пустить антивирус.
pub fn restore() -> std::io::Result<()> {
    restore_to(&exe())
}

fn restore_to(exe: &Path) -> std::io::Result<()> {
    std::fs::rename(beside(exe, OLD), exe)
}

/// Убирает то, что осталось от прошлого обновления. Прежняя программа может ещё закрываться,
/// поэтому пробуем несколько раз.
pub fn sweep() {
    let exe = exe();
    std::thread::spawn(move || {
        for mark in [NEW, OLD] {
            let file = beside(&exe, mark);
            for _ in 0..40 {
                if !file.exists() || std::fs::remove_file(&file).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    });
}

/// Запускает программу из файла.
pub fn launch(exe: &Path, tray: bool) -> std::io::Result<()> {
    let mut c = std::process::Command::new(exe);
    if tray {
        c.arg("--tray");
    }
    if let Some(dir) = exe.parent() {
        c.current_dir(dir);
    }
    c.spawn().map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn versions_are_compared_as_numbers() {
        assert!(v("v0.10.0") > v("0.9.9"));
        assert!(v("1.0.0") > v("0.99.0"));
        assert_eq!(v("v0.5.0").to_string(), "0.5.0");
        for bad in [
            "",
            "v",
            "models-1",
            "0.5",
            "0.5.0-beta",
            "0.5.0.1",
            "v0.5.x",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn asks_once_a_day() {
        let day = 24 * 60 * 60;
        assert!(is_due(0, now()));
        assert!(!is_due(1000 * day, 1000 * day + 3600));
        assert!(is_due(1000 * day, 1001 * day));
        assert!(is_due(1001 * day, 1000 * day));
    }

    fn answer(tag: &str, url: &str, digest: &str) -> String {
        format!(
            r#"{{"tag_name":"{tag}","assets":[
            {{"name":"notes.txt","size":5,"digest":"sha256:00","browser_download_url":"{FILES}{tag}/notes.txt"}},
            {{"name":"{NAME}","size":2564096,"digest":"{digest}","browser_download_url":"{url}"}}]}}"#
        )
    }

    #[test]
    fn only_our_own_file_is_taken() {
        let good = format!("{FILES}v0.6.0/{NAME}");
        let read = |tag: &str, url: &str, digest: &str| {
            super::read(answer(tag, url, digest).as_bytes(), FILES)
        };
        let r = read("v0.6.0", &good, "sha256:ab").unwrap();
        assert_eq!(
            (r.version, r.size, r.sha.as_str()),
            (v("0.6.0"), 2564096, "ab")
        );
        assert_eq!(r.url, good);
        // Чужой адрес, выпуск с моделями и файл без контрольной суммы.
        assert_eq!(
            read(
                "v0.6.0",
                "https://example.com/SuperSnipping.exe",
                "sha256:ab"
            ),
            None
        );
        assert_eq!(read("models-1", &good, "sha256:ab"), None);
        assert_eq!(read("v0.6.0", &good, "md5:ab"), None);
        assert_eq!(super::read(b"oops", FILES), None);
    }

    #[test]
    fn this_program_knows_its_version() {
        // Номер в свойствах файла и номер в коде меняют в разных местах.
        assert_eq!(Version::of(&exe()), Some(Version::own()));
        assert_eq!(Version::of(Path::new("C:\\no such file.exe")), None);
    }

    #[test]
    fn damaged_update_leaves_the_program_alone() {
        use std::io::{Read, Write};
        let dir = std::env::temp_dir().join(format!("supersnipping-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join(NAME);
        std::fs::write(&exe, "before").unwrap();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/x", l.local_addr().unwrap().port());
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let _ = s.read(&mut [0u8; 4096]);
                let head = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nafter";
                let _ = s.write_all(head.as_bytes());
            }
        });
        let release = |size, sha: String| Release {
            version: v("9.0.0"),
            url: url.clone(),
            size,
            sha,
        };
        let names = || {
            let mut all: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|f| f.unwrap().file_name().into_string().unwrap())
                .collect();
            all.sort();
            all
        };
        for bad in [release(5, "00".into()), release(4, sha256(b"after"))] {
            assert_eq!(
                install_to(&exe, &bad, &mut |_| {}),
                Err(t(T::ErrDamaged).into())
            );
            assert_eq!(std::fs::read(&exe).unwrap(), b"before");
            assert_eq!(names(), [NAME]);
        }
        let mut seen = 0;
        assert_eq!(
            install_to(&exe, &release(5, sha256(b"after")), &mut |p| seen = p),
            Ok(())
        );
        assert_eq!(
            (std::fs::read(&exe).unwrap(), seen),
            (b"after".to_vec(), 100)
        );
        assert_eq!(names(), [NAME.to_string(), format!("{NAME}{OLD}")]);
        // Новую версию не пустили: прежняя возвращается, даже если от новой что-то осталось.
        restore_to(&exe).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"before");
        assert_eq!(names(), [NAME]);
        std::fs::write(&exe, "after").unwrap();
        // Если нового файла нет, прежний возвращается на место.
        assert!(replace(&dir.join("none"), &exe).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"after");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
