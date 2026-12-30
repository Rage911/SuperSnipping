//! Перевод без интернета: модели Firefox Translations. Каждая загружается один раз, проверяется
//! по контрольной сумме и лежит в папке `models` рядом с настройками.

use crate::http::{NetError, Url, fetch};
use crate::i18n::{T, t};
use fxtranslate::engine::Engine;
use fxtranslate::segment::{BasicSegmenter, Segmenter};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

/// Откуда загружаются модели: выпуск в репозитории программы.
const HOME: &str = "https://github.com/Rage911/SuperSnipping/releases/download/models-1";
/// Через этот язык идут пары, для которых прямой модели нет.
const HUB: &str = "en";

/// Файл модели: что это, размер в архиве, настоящий размер, сумма SHA-256 и имя в выпуске.
struct File {
    kind: &'static str,
    packed: u64,
    size: u64,
    sha: &'static str,
    name: &'static str,
}

/// Модель переводит только в одну сторону.
pub struct Model {
    from: &'static str,
    to: &'static str,
    files: Vec<File>,
}

static MODELS: LazyLock<Vec<Model>> = LazyLock::new(|| parse(include_str!("../res/models.txt")));

/// Новый язык добавляется строками в `res/models.txt`.
fn parse(list: &'static str) -> Vec<Model> {
    let mut all: Vec<Model> = Vec::new();
    for line in list.lines() {
        let v: Vec<&str> = line.split(' ').collect();
        let [pair, kind, packed, size, sha, name] = v[..] else {
            continue;
        };
        let (Some((from, to)), Ok(packed), Ok(size)) =
            (pair.split_once('-'), packed.parse(), size.parse())
        else {
            continue;
        };
        let file = File {
            kind,
            packed,
            size,
            sha,
            name,
        };
        match all.iter_mut().find(|m| (m.from, m.to) == (from, to)) {
            Some(m) => m.files.push(file),
            None => all.push(Model {
                from,
                to,
                files: vec![file],
            }),
        }
    }
    all
}

impl Model {
    fn dir(&self, root: &Path) -> PathBuf {
        root.join(format!("{}-{}", self.from, self.to))
    }

    /// Здесь модель лежит, пока загрузилась не вся.
    fn part(&self, root: &Path) -> PathBuf {
        root.join(format!("{}-{}.part", self.from, self.to))
    }

    /// Загружает все файлы в папку. `Ok(false)` после отмены.
    fn assemble(
        &self,
        to: &Path,
        home: &str,
        cancel: &AtomicBool,
        on: &mut dyn FnMut(u64),
    ) -> Result<bool, String> {
        std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
        let mut before = 0;
        for f in &self.files {
            let Some(data) = load_file(home, f, cancel, &mut |got| on(before + got))? else {
                return Ok(false);
            };
            before += f.packed;
            std::fs::write(to.join(format!("{}.bin", f.kind)), data).map_err(|e| e.to_string())?;
        }
        Ok(true)
    }

    fn path(&self, root: &Path, kind: &str) -> PathBuf {
        self.dir(root).join(format!("{kind}.bin"))
    }

    fn ready(&self, root: &Path) -> bool {
        self.files
            .iter()
            .all(|f| std::fs::metadata(self.path(root, f.kind)).is_ok_and(|m| m.len() == f.size))
    }

    fn packed(&self) -> u64 {
        self.files.iter().map(|f| f.packed).sum()
    }
}

fn root() -> PathBuf {
    #[cfg(test)]
    if let Ok(p) = std::env::var("SUPERSNIPPING_TEST_LIVE") {
        return p.into();
    }
    crate::config::data_dir().join("models")
}

/// Быстрому ядру нужны команды AVX2: они есть почти у всех процессоров с 2013 года.
pub fn supported() -> bool {
    std::arch::is_x86_feature_detected!("avx2")
        && std::arch::is_x86_feature_detected!("fma")
        && std::arch::is_x86_feature_detected!("bmi2")
}

/// Модели, которые по очереди переводят с одного языка на другой.
pub type Route = Vec<&'static Model>;

pub fn route(from: &str, to: &str) -> Option<Route> {
    let find = |a: &str, b: &str| MODELS.iter().find(|m| m.from == a && m.to == b);
    match find(from, to) {
        Some(m) => Some(vec![m]),
        None => Some(vec![find(from, HUB)?, find(HUB, to)?]),
    }
}

/// Чего не хватает для перевода.
pub fn missing(route: &Route) -> Route {
    let root = root();
    route.iter().copied().filter(|m| !m.ready(&root)).collect()
}

/// Сколько мегабайт загружать.
pub fn megabytes(models: &Route) -> u64 {
    mb(models.iter().map(|m| m.packed()).sum())
}

fn mb(bytes: u64) -> u64 {
    bytes.div_ceil(1 << 20)
}

/// Загруженные модели: пары языков и сколько мегабайт они занимают.
pub fn installed() -> (Vec<(&'static str, &'static str)>, u64) {
    let root = root();
    let have: Route = MODELS.iter().filter(|m| m.ready(&root)).collect();
    let size = have.iter().flat_map(|m| &m.files).map(|f| f.size).sum();
    (have.iter().map(|m| (m.from, m.to)).collect(), mb(size))
}

/// Удаляет все загруженные модели.
pub fn remove_all() -> std::io::Result<()> {
    let root = root();
    // Только свои папки: рядом мог лежать чужой файл.
    for dir in MODELS.iter().flat_map(|m| [m.dir(&root), m.part(&root)]) {
        match std::fs::remove_dir_all(dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    let _ = std::fs::remove_dir(&root);
    Ok(())
}

/// Проверочный запуск может брать модели с этого же компьютера.
fn home() -> String {
    std::env::var("SUPERSNIPPING_MODELS").unwrap_or_else(|_| HOME.into())
}

pub fn sha256(data: &[u8]) -> String {
    let mut out = [0u8; 32];
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) };
    if status.is_err() {
        return String::new();
    }
    out.iter().map(|b| format!("{b:02x}")).collect()
}

/// Загружает недостающие модели. `Ok(false)` значит, что загрузку отменили. Начатую загрузку
/// прерывает только `gone`: новый снимок отменяет прежний перевод, но не загрузку для него.
pub fn download(
    models: &Route,
    cancel: &AtomicBool,
    gone: &AtomicBool,
    progress: &mut dyn FnMut(u32),
) -> Result<bool, String> {
    download_to(&root(), &home(), models, (cancel, gone), progress)
}

fn download_to(
    root: &Path,
    home: &str,
    models: &Route,
    (cancel, gone): (&AtomicBool, &AtomicBool),
    progress: &mut dyn FnMut(u32),
) -> Result<bool, String> {
    // Два окна могут попросить одну модель: второе ждёт первое и находит всё готовым.
    static BUSY: Mutex<()> = Mutex::new(());
    /// Сколько процентов загружено: ждущие показывают то же, что и загружающий.
    static DONE: AtomicU32 = AtomicU32::new(0);
    let mut seen = u32::MAX;
    let _one = loop {
        match BUSY.try_lock() {
            Ok(g) => break g,
            Err(_) if cancel.load(Relaxed) || gone.load(Relaxed) => return Ok(false),
            Err(_) => {
                let now = DONE.load(Relaxed);
                if now != seen {
                    seen = now;
                    progress(now);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    };
    DONE.store(0, Relaxed);
    progress(0);
    let models: Route = models.iter().copied().filter(|m| !m.ready(root)).collect();
    let total: u64 = models.iter().map(|m| m.packed()).sum();
    let (mut before, mut shown) = (0, 0);
    for m in &models {
        let mut on = |got: u64| {
            let p = ((before + got) * 100 / total.max(1)).min(100) as u32;
            if p != shown {
                shown = p;
                DONE.store(p, Relaxed);
                progress(p);
            }
        };
        // Собираем рядом и переименовываем, поэтому половины модели не бывает.
        let part = m.part(root);
        let _ = std::fs::remove_dir_all(&part);
        let done = m.assemble(&part, home, gone, &mut on).and_then(|whole| {
            if whole {
                let dir = m.dir(root);
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::rename(&part, &dir).map_err(|e| e.to_string())?;
            }
            Ok(whole)
        });
        if done != Ok(true) {
            let _ = std::fs::remove_dir_all(&part);
            return done;
        }
        before += m.packed();
    }
    Ok(true)
}

fn load_file(
    home: &str,
    f: &File,
    cancel: &AtomicBool,
    on: &mut dyn FnMut(u64),
) -> Result<Option<Vec<u8>>, String> {
    let url = Url::parse(&format!("{}/{}", home.trim_end_matches('/'), f.name))
        .filter(|u| u.secure || u.is_local())
        .ok_or_else(|| t(T::ErrUrl).to_string())?;
    let mut packed = Vec::with_capacity(f.packed as usize);
    let status = fetch(&url, cancel, &mut |status, chunk| {
        // Лишнего не копим: у настоящего файла размер известен.
        if status == 200 && packed.len() as u64 <= f.packed {
            packed.extend_from_slice(chunk);
            on(packed.len() as u64);
        }
    });
    match status {
        Ok(200) => {}
        Ok(s) => return Err(format!("HTTP {s}")),
        Err(NetError::Cancelled) => return Ok(None),
        Err(e) => return Err(crate::api::net_text(e).unwrap_or_default()),
    }
    let mut data = Vec::with_capacity(f.size as usize);
    let read = flate2::read::GzDecoder::new(&packed[..])
        .take(f.size + 1)
        .read_to_end(&mut data);
    if read.is_err() || data.len() as u64 != f.size || sha256(&data) != f.sha {
        return Err(t(T::ErrDamaged).into());
    }
    Ok(Some(data))
}

/// Загруженный в память переводчик. Живёт, пока идёт перевод: загрузка занимает доли секунды.
pub struct Translator {
    engines: Vec<Engine>,
    from: &'static str,
    /// Между китайскими предложениями пробелов нет, между остальными нужен.
    glue: &'static str,
}

impl Translator {
    pub fn load(route: &Route) -> Result<Translator, String> {
        Translator::load_from(&root(), route)
    }

    pub fn load_from(root: &Path, route: &Route) -> Result<Translator, String> {
        let mut engines = Vec::new();
        for m in route {
            let vocab = m.path(root, "vocab");
            let target = if m.files.iter().any(|f| f.kind == "target") {
                m.path(root, "target")
            } else {
                vocab.clone()
            };
            engines.push(Engine::load(m.path(root, "model"), &vocab, &target)?);
        }
        let to = route.last().map_or("", |m| m.to);
        let glue = if to == "zh" { "" } else { " " };
        let from = route.first().map_or("", |m| m.from);
        Ok(Translator {
            engines,
            from,
            glue,
        })
    }

    /// Переводит сообщение чата: имя того, кто пишет, остаётся как есть.
    pub fn message(&self, text: &str, cancel: &AtomicBool) -> Option<String> {
        match speaker(text) {
            Some((name, words)) => Some(format!("{name}: {}", self.translate(words, cancel)?)),
            None => self.translate(text, cancel),
        }
    }

    /// Переводит абзац по предложениям: длиннее модели не запоминают. `None` после отмены.
    pub fn translate(&self, text: &str, cancel: &AtomicBool) -> Option<String> {
        if let Some((head, words)) = heading(text) {
            return Some(format!("{head} {}", self.translate(words, cancel)?));
        }
        let mut out: Vec<String> = Vec::new();
        for s in short_parts(&crate::language::fix_letters(text, self.from)) {
            let mut now = s;
            if foreign(&now, self.from) {
                out.push(now);
                continue;
            }
            // Английское предложение рядом с китайским китайской модели не нужно.
            let english = self.from == "zh" && !now.contains(|c| c as u32 >= 0x2e80);
            for e in self.engines.iter().skip(english as usize) {
                if cancel.load(Relaxed) {
                    return None;
                }
                now = once(&e.translate_long(&now));
            }
            out.push(now.trim().to_string());
        }
        Some(out.join(self.glue))
    }
}

/// Отделяет начало сообщения в чате игры: «[1. General] [Имя]:». Каналы и имена не переводятся.
/// Закрывающая скобка при распознавании иногда теряется.
pub fn heading(text: &str) -> Option<(&str, &str)> {
    let end = text.find(": ")? + 1;
    let (head, words) = (&text[..end], text[end..].trim());
    let lost = [head, text]
        .iter()
        .all(|s| s.matches('[').count() > s.matches(']').count());
    let whole = head.ends_with("]:") || lost;
    (head.starts_with('[') && whole && head.chars().count() <= 64 && !words.is_empty())
        .then_some((head, words))
}

/// Отделяет имя в начале сообщения чата. Китайские имена модель не знает и придумывает на их
/// месте чужие, поэтому такое имя остаётся как есть.
fn speaker(text: &str) -> Option<(&str, &str)> {
    // Это не имена, а подписи: их нужно перевести вместе с остальным.
    const LABELS: &str = "时间 日期 地点 地址 注意 提示 说明 电话 价格 姓名 名称 数量 备注 主题 标题 \
                          内容 原因 状态 设置 例如 问题 答案 链接 公告 通知 营业时间 开放时间 \
                          开发商 发行商 发行日期 支持的语言 版本 大小 类型 语言 评分 生日 作者 \
                          颜色 系统更新 许可证 错误代码 余额 联系人 截止日期 检票口";
    let (name, words) = text.split_once(['：', ':'])?;
    let (name, words) = (name.trim(), words.trim());
    let han = name.chars().any(|c| c as u32 >= 0x2e80);
    // Цифра перед двоеточием это час, а не имя.
    let plain = name.chars().all(|c| c.is_alphabetic() || c == ' ');
    let joined: String = name.split_whitespace().collect();
    let label = LABELS.split_whitespace().any(|l| l == joined);
    (han && plain && !label && joined.chars().count() <= 6 && !words.is_empty())
        .then_some((name, words))
}

/// Написано не тем письмом, что язык оригинала: чужие имена, числа и целые фразы модель только
/// испортила бы, поэтому они остаются как есть.
fn foreign(s: &str, from: &str) -> bool {
    let s = crate::language::without_links(s);
    let count = |f: &dyn Fn(u32) -> bool| {
        let letters = s.chars().filter(|c| c.is_alphabetic());
        letters.filter(|c| f(*c as u32)).count()
    };
    let all = count(&|_| true);
    let han = count(&|c| c >= 0x2e80);
    let cyrillic = count(&|c| matches!(c, 0x400..=0x52f));
    let latin = count(&|c| c < 0x250);
    let own = match from {
        // Английские слова китайская модель понимает.
        "zh" => han + latin,
        "ru" | "uk" => cyrillic,
        _ => latin,
    };
    own * 5 <= all
}

/// Делит текст на предложения, а слишком длинные ещё и по запятым или пробелам: больше сотни слов
/// подряд модель не берёт.
fn short_parts(text: &str) -> Vec<String> {
    const MOST: usize = 360;
    // Иероглиф это почти целое слово.
    let weight = |c: char| if c as u32 >= 0x2e80 { 4 } else { 1 };
    let mut out = Vec::new();
    for s in BasicSegmenter.sentences(text) {
        let mut rest = s.of(text);
        loop {
            let (mut sum, mut comma, mut space, mut end) = (0, 0, 0, rest.len());
            for (i, c) in rest.char_indices() {
                sum += weight(c);
                if sum > MOST {
                    end = i;
                    break;
                }
                let after = i + c.len_utf8();
                if ",;:，；：、".contains(c) && sum > MOST / 3 {
                    comma = after;
                } else if c.is_whitespace() {
                    space = after;
                }
            }
            if end < rest.len() {
                end = [comma, space, end]
                    .into_iter()
                    .find(|&x| x > 0)
                    .unwrap_or(end);
            }
            let (now, next) = rest.split_at(end);
            if !now.trim().is_empty() {
                out.push(now.trim().to_string());
            }
            rest = next;
            if rest.is_empty() {
                break;
            }
        }
    }
    out
}

/// На коротких фразах модель иногда повторяет ответ: «Hallo! Hallo!».
fn once(s: &str) -> String {
    let spans = BasicSegmenter.sentences(s);
    match spans.split_first() {
        Some((first, rest)) if !rest.is_empty() && rest.iter().all(|r| r.of(s) == first.of(s)) => {
            first.of(s).into()
        }
        _ => s.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn every_app_language_can_be_translated_into_any_other() {
        assert_eq!(MODELS.len(), 18);
        for (a, _) in crate::i18n::NAMES {
            for (b, _) in crate::i18n::NAMES {
                if a != b {
                    let r = route(a, b).unwrap_or_else(|| panic!("{a}-{b}"));
                    assert_eq!(r.len(), if a == "en" || b == "en" { 1 } else { 2 });
                }
            }
        }
        assert!(route("xx", "en").is_none() && route("ru", "xx").is_none());
        for m in MODELS.iter() {
            assert!(m.files.iter().any(|f| f.kind == "model"));
            assert!(m.files.iter().any(|f| f.kind == "vocab"));
            assert!(m.files.iter().all(|f| f.sha.len() == 64));
        }
    }

    #[test]
    fn checksum_is_sha256() {
        assert_eq!(
            sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn repeated_short_answers_are_cut() {
        assert_eq!(once("Hallo! Hallo!"), "Hallo!");
        assert_eq!(once("Ja. Nein."), "Ja. Nein.");
        assert_eq!(once("Hallo"), "Hallo");
        assert_eq!(once(""), "");
    }

    #[test]
    fn foreign_words_are_left_alone() {
        assert!(foreign("Привет всем", "en") && foreign("你好", "de") && foreign("12:45", "en"));
        assert!(foreign("Windows Update", "ru") && foreign("\u{645}\u{631}", "zh"));
        assert!(!foreign("Hello, Анна", "en") && !foreign("Файл в Windows", "ru"));
        assert!(!foreign("Вот: https://github.com/some/long/address", "ru"));
        assert!(foreign("https://github.com/some", "en"));
        assert!(!foreign("Windows 11 已发布", "zh") && !foreign("hello", "zh"));
    }

    #[test]
    fn chinese_names_are_kept() {
        assert_eq!(speaker("小王：好主意"), Some(("小王", "好主意")));
        assert_eq!(speaker("小 李: 你好"), Some(("小 李", "你好")));
        assert_eq!(speaker("Anna: hello"), None);
        assert_eq!(speaker("请注意以下所有事项：不要迟到"), None);
        assert_eq!(speaker("小王："), None);
        for s in [
            "明天3:30开会",
            "昨天 12:30",
            "注意：不要迟到",
            "营业时间：早上八点",
        ] {
            assert_eq!(speaker(s), None, "{s}");
        }
    }

    #[test]
    fn long_sentences_are_cut_at_commas_and_spaces() {
        assert_eq!(short_parts("One. Two!"), ["One.", "Two!"]);
        assert!(short_parts(" \n ").is_empty());
        let words = "слово ".repeat(300);
        let p = short_parts(&words);
        assert!(p.len() > 4 && p.iter().all(|x| x.chars().count() <= 360));
        assert_eq!(p.join(" "), words.trim());
        let zh = format!("{}，{}", "你".repeat(50), "好".repeat(300));
        let p = short_parts(&zh);
        assert!(p[0].ends_with('，') && p.iter().all(|x| x.chars().count() <= 90));
        assert_eq!(p.concat(), zh);
    }

    fn pack(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    /// Отдаёт файлы по именам, пока идёт проверка.
    fn serve(files: Vec<(&'static str, Vec<u8>)>) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut b = [0u8; 4096];
                let n = s.read(&mut b).unwrap_or(0);
                let req = String::from_utf8_lossy(&b[..n]).into_owned();
                let name = req.split(' ').nth(1).unwrap_or("").trim_start_matches('/');
                let _ = match files.iter().find(|f| f.0 == name) {
                    Some((_, d)) => {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            d.len()
                        );
                        s.write_all(head.as_bytes()).and_then(|_| s.write_all(d))
                    }
                    None => s.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    ),
                };
            }
        });
        url
    }

    #[test]
    fn download_is_checked_and_leaves_no_halves() {
        let root =
            std::env::temp_dir().join(format!("supersnipping-models-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (good, bad) = (vec![7u8; 5000], vec![8u8; 5000]);
        let sha: &'static str = Box::leak(sha256(&good).into_boxed_str());
        let url = serve(vec![("good.gz", pack(&good)), ("bad.gz", pack(&bad))]);
        let model = |to: &'static str, name| -> &'static Model {
            let file = File {
                kind: "model",
                packed: pack(&good).len() as u64,
                size: 5000,
                sha,
                name,
            };
            Box::leak(Box::new(Model {
                from: "aa",
                to,
                files: vec![file],
            }))
        };
        let go = AtomicBool::new(false);
        let mut seen = vec![];
        let run = |m, cancel: &AtomicBool, seen: &mut Vec<u32>| {
            download_to(&root, &url, &vec![m], (&go, cancel), &mut |p| seen.push(p))
        };
        let m = model("ok", "good.gz");
        assert_eq!(run(m, &go, &mut seen), Ok(true));
        assert_eq!(seen.last(), Some(&100));
        assert!(m.ready(&root));
        // Второй раз загружать нечего.
        seen.clear();
        assert_eq!(run(m, &go, &mut seen), Ok(true));
        assert_eq!(seen, [0]);
        // Подменённый файл, пропавший файл и отмена ничего после себя не оставляют.
        assert!(run(model("b1", "bad.gz"), &go, &mut seen).is_err());
        assert_eq!(
            run(model("b2", "none.gz"), &go, &mut seen),
            Err("HTTP 404".into())
        );
        let stop = AtomicBool::new(true);
        assert_eq!(run(model("b3", "good.gz"), &stop, &mut seen), Ok(false));
        let left: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|f| f.unwrap().file_name())
            .collect();
        assert_eq!(left, ["aa-ok"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Все ли модели лежат там, откуда их берёт программа. Загружает 411 МБ, поэтому запускается
    /// отдельно: `cargo test -- --ignored published_models`.
    #[test]
    #[ignore]
    fn published_models_are_complete() {
        let root = std::env::temp_dir().join(format!("supersnipping-all-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let all: Route = MODELS.iter().collect();
        let go = AtomicBool::new(false);
        let done = download_to(&root, HOME, &all, (&go, &go), &mut |_| {});
        let ready = all.iter().filter(|m| m.ready(&root)).count();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!((done, ready), (Ok(true), MODELS.len()));
    }

    #[test]
    fn names_in_a_game_chat_are_kept() {
        for (text, head) in [
            (
                "[1. General - City] [Anna]: free portals",
                "[1. General - City] [Anna]:",
            ),
            ("[5. Trade] [Anna : 2H: a [staff] now", "[5. Trade] [Anna :"),
        ] {
            assert_eq!(heading(text).unwrap().0, head);
        }
        for text in [
            "[Anna] says: hello",
            "[Note] the file: see below",
            "[Warning: the file is damaged]",
            "Anna: hello",
            "[Anna]:",
            "[Anna]: ",
            "",
        ] {
            assert_eq!(heading(text), None, "{text}");
        }
    }

    /// Падение закрыло бы всю программу, поэтому любой текст должен переводиться или пропускаться.
    #[test]
    fn strange_text_does_no_harm() {
        let Ok(root) = std::env::var("SUPERSNIPPING_TEST_MODELS") else {
            return;
        };
        let go = AtomicBool::new(false);
        let odd = [
            String::new(),
            " \n\t".into(),
            "...!!!???".into(),
            "\u{1f600}\u{1f468}\u{200d}\u{1f469}".into(),
            "\u{feff}\u{200b}\u{ad}\u{0}\u{7}\u{1b}[31m".into(),
            "e\u{301}\u{301}\u{301} \u{fffd}\u{10ffff}\u{e000}".into(),
            "http://example.com/a?b=c&d=%20 foo@bar.com 1,234.56".into(),
            "a".repeat(100),
            "你".repeat(40),
            "A ".repeat(40),
            "\u{645}\u{631}\u{62d}\u{628}\u{627}".into(),
        ];
        for (from, to) in [("en", "uk"), ("zh", "ru")] {
            let tr = Translator::load_from(Path::new(&root), &route(from, to).unwrap()).unwrap();
            for s in &odd {
                let got = tr.translate(s, &go).unwrap();
                assert!(!got.contains("<0x"), "{s:?}: {got}");
            }
        }
    }

    /// Настоящий перевод. Папка с моделями задаётся переменной, без неё проверять нечем.
    #[test]
    fn real_models_translate() {
        let Ok(root) = std::env::var("SUPERSNIPPING_TEST_MODELS") else {
            return;
        };
        let go = AtomicBool::new(false);
        for (from, to, text, want) in [
            ("en", "ru", "Settings", "Настройки"),
            ("en", "uk", "Settings", "Налаштування"),
            ("zh", "uk", "你好！设置", "Привіт! "),
            ("en", "zh", "Hello! How are you doing today?", "你好"),
            // Этих знаков нет в словаре модели.
            ("en", "ru", "Done \u{2713} 300 \u{20bd}", ""),
            ("zh", "uk", "\u{1f600} 价格 300 \u{20bd}", ""),
        ] {
            let r = route(from, to).unwrap();
            let tr = Translator::load_from(Path::new(&root), &r).unwrap();
            let got = tr.translate(text, &go).unwrap();
            assert!(got.starts_with(want), "{from}-{to}: {got}");
            assert!(!got.contains("0x"), "{from}-{to}: {got}");
            assert_eq!(got.contains('\u{20bd}'), text.contains('\u{20bd}'), "{got}");
            assert_eq!(tr.translate(text, &AtomicBool::new(true)), None);
            if (from, to) == ("zh", "uk") {
                let got = tr.message("小王：设置", &go).unwrap();
                assert!(got.starts_with("小王: Налаштування"), "{got}");
            }
        }
    }
}
