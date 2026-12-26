//! Порядок перевода: кто читает снимок и кто переводит. Работает в фоновом потоке.

use crate::api::{self, Access, Event, Offer, Part, ask};
use crate::config::{Config, Reader, Service};
use crate::http::{Url, request};
use crate::i18n::{T, t, tf};
use crate::language::{Script, script, share};
use crate::shot::Shot;
use crate::{inplace, language, local, ocr};
use fxtranslate::segment::{BasicSegmenter, Segmenter};
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

pub enum Task {
    Snip(Arc<Shot>),
    /// Закреплённая область: прошлый снимок, нынешний и прежние ответы модели.
    Area(Option<Arc<Shot>>, Arc<Shot>, Vec<String>),
    /// Только прочитать текст, без перевода.
    Text(Arc<Shot>),
}

pub struct Order {
    pub cfg: Config,
    pub task: Task,
    /// Язык распознавания, если его выбрали вручную.
    pub tag: Option<String>,
    /// На загрузку модели согласились.
    pub approved: bool,
    /// Окно закрыли, и загружать модель больше не для кого.
    pub gone: Arc<AtomicBool>,
}

type Emit<'a> = &'a mut dyn FnMut(Event);

/// Больше этого модели всё равно уменьшают картинку сами.
const API_SIDE: i32 = 2576;
const API_BYTES: usize = 7_000_000;

/// Выполняет заказ. Последним событием всегда идёт `Done`, `Same` или `Fail`;
/// после отмены событий нет.
pub fn run(o: &Order, cancel: &AtomicBool, emit: Emit) {
    let service = o.cfg.service;
    let r = if service.is_ai() {
        by_model(o, cancel, emit)
    } else {
        by_text(o, cancel, emit)
    };
    if let Err(Stop(offer, why)) = r
        && !cancel.load(Relaxed)
    {
        if let Some(offer) = offer {
            emit(Event::Offer(offer));
        }
        emit(Event::Fail(why, offer != Some(Offer::Unknown)));
    }
}

/// Почему не получилось и что предложить взамен.
struct Stop(Option<Offer>, String);

/// Язык текста неизвестен: повторять с тем же снимком бесполезно.
fn unknown() -> Stop {
    Stop(Some(Offer::Unknown), t(T::ErrLanguage).into())
}

impl From<String> for Stop {
    fn from(s: String) -> Stop {
        Stop(None, s)
    }
}

// ---- Модели AI ----

fn by_model(o: &Order, cancel: &AtomicBool, emit: Emit) -> Result<(), Stop> {
    let cfg = &o.cfg;
    let prompt = &cfg.prompt().text;
    let access = Access::from(cfg, cfg.service)
        .ok_or_else(|| Stop(Some(Offer::Service), t(T::ErrNoKey).into()))?;
    if !access.ready() {
        // Причину назовёт сам запрос: нет ключа, нет модели или неверный адрес.
        emit(Event::Offer(Offer::Service));
    }
    let reader = match o.task {
        Task::Text(_) => Reader::Model,
        _ => cfg.reader(),
    };
    let mut part = |s: &Shot| -> Result<Part, Stop> {
        Ok(match reader {
            Reader::Model => Part::Png(prepare(s)?),
            Reader::Windows => {
                emit(Event::Status(t(T::Recognizing).into()));
                Part::Text(ocr::paragraphs(&lines(s, o)?).join("\n"))
            }
        })
    };
    let (system, parts) = match &o.task {
        Task::Text(s) => (api::text_system(), vec![part(s)?]),
        Task::Snip(s) | Task::Area(None, s, _) => {
            (api::translate_system(prompt, reader), vec![part(s)?])
        }
        Task::Area(Some(before), now, earlier) => {
            let before = part(before)?;
            // На прошлом снимке текста не было: сравнивать не с чем, а пустую часть сервис отвергнет.
            if matches!(&before, Part::Text(s) if s.trim().is_empty()) {
                (api::translate_system(prompt, reader), vec![part(now)?])
            } else {
                (
                    api::chat_system(prompt, earlier, reader),
                    vec![
                        Part::Text("Previous:".into()),
                        before,
                        Part::Text("Current:".into()),
                        part(now)?,
                    ],
                )
            }
        }
    };
    if reader == Reader::Windows {
        // Модели, которая не видит картинку, пустой текст ничего не скажет.
        if matches!(parts.last(), Some(Part::Text(s)) if s.trim().is_empty()) {
            emit(Event::Done(false));
            return Ok(());
        }
        emit(Event::Status(t(T::Translating).into()));
    }
    ask(&access, &system, &parts, cancel, emit);
    Ok(())
}

/// Готовит снимок для модели: слишком большой уменьшает, совсем мелкий увеличивает.
fn prepare(s: &Shot) -> Result<Vec<u8>, String> {
    if s.w.min(s.h) < 200 && s.w.max(s.h) <= API_SIDE / 2 {
        return s.double().png();
    }
    // Фотография почти не сжимается, а сервис принимает картинки до 10 МБ в base64.
    let mut side = API_SIDE;
    loop {
        let png = s.fit(side).png()?;
        if png.len() <= API_BYTES || side < 1000 {
            return Ok(png);
        }
        side = side * 4 / 5;
    }
}

fn lines(s: &Shot, o: &Order) -> Result<Vec<ocr::Line>, Stop> {
    match ocr::read(s, o.tag.as_deref()) {
        Ok(Some(lines)) => Ok(lines),
        Ok(None) => Err(Stop(Some(Offer::Language), t(T::ErrNoOcr).into())),
        Err(e) => Err(format!("{}\n{}", t(T::ErrOcr), e.message()).into()),
    }
}

// ---- Переводчики текста: без интернета и MyMemory ----

fn by_text(o: &Order, cancel: &AtomicBool, emit: Emit) -> Result<(), Stop> {
    emit(Event::Status(t(T::Recognizing).into()));
    let read = match &o.task {
        // Прочитать текст эти сервисы не помогут: без перевода его читает сама Windows.
        Task::Text(_) => return Err(Stop(Some(Offer::Service), t(T::ErrNoKey).into())),
        Task::Snip(s) | Task::Area(None, s, _) => lines(s, o)?,
        Task::Area(Some(before), now, _) => ocr::fresh(&lines(before, o)?, &lines(now, o)?),
    };
    let text = ocr::paragraphs(&read);
    if cancel.load(Relaxed) {
        return Ok(());
    }
    if text.is_empty() {
        emit(Event::Done(false));
        return Ok(());
    }
    // Числа, время и ссылки переводить не нужно, а в закреплённой области они меняются постоянно.
    if text.iter().all(|p| script(p).is_none()) {
        if matches!(o.task, Task::Snip(_)) {
            emit(Event::Text(text.join("\n")));
        }
        emit(Event::Done(false));
        return Ok(());
    }
    let to = o.cfg.target();
    let (from, text) = match plan(&text, o.tag.as_deref(), to) {
        Plan::Translate(from, parts) => (from, parts),
        Plan::Unknown => return Err(unknown()),
        Plan::Same => {
            emit(Event::Text(text.join("\n")));
            emit(Event::Same);
            return Ok(());
        }
    };
    let mut emit = |e| match e {
        Event::Part(0, s, _) => emit(Event::Text(s)),
        Event::Part(_, s, _) => emit(Event::Text(format!("\n{s}"))),
        e => emit(e),
    };
    match o.cfg.service {
        Service::MyMemory => by_mymemory(&text, from, to, cancel, &mut emit),
        _ => by_local(o, &text, from, to, cancel, &mut emit),
    }
}

// ---- Перевод прямо на снимке ----

/// Чем закончился перевод прямо на снимке.
pub enum Placed {
    /// Готовый снимок и что пошло не так, если переведено не всё.
    Picture(Shot, Option<String>),
    /// Заменять нечего: текста нет или он уже на нужном языке.
    Nothing(T),
    /// Нужно согласие на загрузку модели.
    Ask(String),
    Fail(String),
}

/// Заменяет текст на снимке переводом. `None` после отмены. Модели AI не говорят, где на снимке
/// какой текст, поэтому вместо них переводит модель на этом компьютере.
pub fn in_place(o: &Order, cancel: &AtomicBool, status: &mut dyn FnMut(String)) -> Option<Placed> {
    let r = place(o, cancel, status);
    if cancel.load(Relaxed) {
        return None;
    }
    Some(match r {
        Ok(p) => p,
        Err(Stop(Some(Offer::Download), why)) => Placed::Ask(why),
        Err(Stop(_, why)) => Placed::Fail(why),
    })
}

fn place(o: &Order, cancel: &AtomicBool, status: &mut dyn FnMut(String)) -> Result<Placed, Stop> {
    let Task::Snip(shot) = &o.task else {
        return Ok(Placed::Nothing(T::NoText));
    };
    status(t(T::Recognizing).into());
    let blocks = inplace::find(&lines(shot, o)?, |l| inplace::tone(shot, l));
    let text: Vec<String> = blocks.iter().map(|b| b.text.clone()).collect();
    if cancel.load(Relaxed) || text.iter().all(|p| script(p).is_none()) {
        return Ok(Placed::Nothing(T::NoText));
    }
    let to = o.cfg.target();
    let (from, parts) = match plan(&text, o.tag.as_deref(), to) {
        Plan::Translate(from, parts) => (from, parts),
        Plan::Unknown => return Err(unknown()),
        Plan::Same => return Ok(Placed::Nothing(T::SameLanguage)),
    };
    let mut done: Vec<Option<String>> = vec![None; blocks.len()];
    let mut short = None;
    let mut take = |e| match e {
        // Начало перевода вместо целого абзаца стёрло бы остальной текст.
        Event::Part(i, s, true) => done[i] = Some(s),
        Event::Done(true) => short = Some(t(T::Truncated).to_string()),
        Event::Status(s) => status(s),
        _ => {}
    };
    let r = match o.cfg.service {
        Service::MyMemory => by_mymemory(&parts, from, to, cancel, &mut take),
        _ => by_local(o, &parts, from, to, cancel, &mut take),
    };
    if cancel.load(Relaxed) {
        return Ok(Placed::Nothing(T::NoText));
    }
    // Что успели перевести, показываем, даже если дальше не получилось.
    let some = parts.iter().zip(&done).any(|(p, d)| p.1 && d.is_some());
    match r {
        Err(e) if !some => return Err(e),
        Err(Stop(_, why)) => short = Some(why),
        Ok(()) => {}
    }
    if !some && let Some(why) = short {
        return Ok(Placed::Fail(why));
    }
    let ready = blocks.into_iter().zip(parts).zip(done);
    let ready: Vec<_> = ready
        .map(|((b, (_, wanted)), s)| {
            let s = s
                .filter(|_| wanted)
                .and_then(|s| inplace::worth(&b.text, &s));
            (b, s)
        })
        .collect();
    if ready.iter().all(|r| r.1.is_none()) {
        return Ok(Placed::Nothing(T::SameLanguage));
    }
    inplace::draw(shot, &ready)
        .map(|s| Placed::Picture(s, short))
        .map_err(|e| e.message().into())
}

/// Абзац и нужно ли его переводить.
type Paragraph = (String, bool);

/// Язык текста. Выбор человека важнее догадки.
fn source(text: &[String], tag: Option<&str>) -> Option<&'static str> {
    let own = tag.and_then(|t| {
        let code = t.split('-').next().unwrap_or("");
        crate::i18n::NAMES.iter().map(|n| n.0).find(|n| *n == code)
    });
    own.or_else(|| language::guess(&text.join("\n")))
}

#[derive(Debug, PartialEq)]
enum Plan {
    Translate(&'static str, Vec<Paragraph>),
    /// Весь текст уже на нужном языке.
    Same,
    Unknown,
}

/// Какая доля букв другого письма уже не случайна: одно имя в чужом тексте не в счёт.
const NOTICED: f32 = 0.25;

/// В латинском абзаце заметны иероглифы или кириллица: «Microsoft 账户», «Jennifer: 好的».
fn alien(p: &str, home: Script) -> bool {
    let other = [Script::Han, Script::Cyrillic];
    home == Script::Latin && other.iter().any(|s| share(p, *s) >= NOTICED)
}

/// Решает, с какого языка переводить и какие абзацы оставить как есть. В чате рядом бывают
/// сообщения на разных языках: свои переводить не нужно, но и чужие терять нельзя.
fn plan(text: &[String], tag: Option<&str>, to: &'static str) -> Plan {
    let home = Script::of(to);
    let Some(mut from) = source(text, tag) else {
        return Plan::Unknown;
    };
    if from == to {
        let rest: Vec<String> = text
            .iter()
            .filter(|p| script(p).is_some_and(|s| s != home) || alien(p, home))
            // Язык видно по чужим буквам, а не по латинскому имени рядом с ними.
            .map(|p| match home {
                Script::Latin => p.chars().filter(|c| *c as u32 >= 0x250).collect(),
                _ => p.clone(),
            })
            .collect();
        if rest.is_empty() {
            return Plan::Same;
        }
        match language::guess(&rest.join("\n")) {
            Some(other) => from = other,
            None => return Plan::Unknown,
        }
    }
    let keep = |p: &str| match script(p) {
        None => true,
        Some(s) if s != home || s == Script::of(from) => false,
        Some(_) => Script::of(from) == Script::Latin || share(p, Script::of(from)) < NOTICED,
    };
    let parts = text.iter().map(|p| (p.clone(), !keep(p))).collect();
    Plan::Translate(from, parts)
}

fn by_local(
    o: &Order,
    text: &[Paragraph],
    from: &str,
    to: &str,
    cancel: &AtomicBool,
    emit: Emit,
) -> Result<(), Stop> {
    let other = |s: String| Stop(Some(Offer::Service), s);
    if !local::supported() {
        return Err(other(t(T::ErrCpu).into()));
    }
    let route = local::route(from, to).ok_or_else(unknown)?;
    let missing = local::missing(&route);
    if !missing.is_empty() {
        let mb = local::megabytes(&missing);
        if !o.approved && !o.cfg.auto_download {
            let what = format!("{} → {}, {mb} {}", name(from), name(to), t(T::Megabytes));
            return Err(Stop(Some(Offer::Download), tf(T::AskModel, &what)));
        }
        let mut progress = |p: u32| {
            emit(Event::Status(tf(
                T::LoadingModel,
                &format!("{p} %, {mb} {}", t(T::Megabytes)),
            )))
        };
        match local::download(&missing, cancel, &o.gone, &mut progress) {
            // Пока модель загружалась, могли сделать новый снимок: его переведёт другой поток.
            Ok(true) if cancel.load(Relaxed) => return Ok(()),
            Ok(true) => {}
            Ok(false) => return Ok(()),
            Err(e) => return Err(other(format!("{}\n{e}", t(T::ErrModel)))),
        }
    }
    emit(Event::Status(t(T::Translating).into()));
    let tr =
        local::Translator::load(&route).map_err(|e| other(format!("{}\n{e}", t(T::ErrModel))))?;
    for (i, (p, wanted)) in text.iter().enumerate() {
        let s = match &o.task {
            _ if !wanted => Some(p.clone()),
            Task::Area(..) => tr.message(p, cancel),
            _ => tr.translate(p, cancel),
        };
        let Some(s) = s else {
            return Ok(());
        };
        emit(Event::Part(i, s, true));
    }
    emit(Event::Done(false));
    Ok(())
}

/// Название сервиса для кнопок и меню.
pub fn title(s: Service) -> &'static str {
    match s {
        Service::Local => t(T::ServiceLocal),
        Service::MyMemory => "MyMemory",
        Service::Claude => "Claude",
        Service::OpenRouter => "OpenRouter",
        Service::LmStudio => "LM Studio",
        Service::OpenAi => t(T::ServiceOpenAi),
    }
}

/// Название языка на нём самом.
pub fn name(code: &str) -> &'static str {
    let found = crate::i18n::NAMES.iter().find(|n| n.0 == code);
    found.map_or("", |n| n.1)
}

const MYMEMORY: &str = "https://api.mymemory.translated.net";
/// Предел одного запроса в байтах, с запасом.
const PIECE: usize = 450;
/// Больше за один раз не переводим: бесплатно сервис даёт 5000 знаков в день.
const MOST: usize = 2500;

fn by_mymemory(
    text: &[Paragraph],
    from: &str,
    to: &str,
    cancel: &AtomicBool,
    emit: Emit,
) -> Result<(), Stop> {
    emit(Event::Status(t(T::Translating).into()));
    let mut left = MOST;
    for (i, (p, wanted)) in text.iter().enumerate() {
        let mut out = String::new();
        if !wanted {
            emit(Event::Part(i, p.clone(), true));
            continue;
        }
        // Уже переведённое показываем, даже если дальше не получилось.
        let mut end = None;
        for piece in pieces(p, PIECE) {
            let n = piece.chars().count();
            if n > left {
                end = Some(Ok(()));
                break;
            }
            left -= n;
            match ask_mymemory(MYMEMORY, &piece, from, to, cancel) {
                Ok(Some(s)) => {
                    if !out.is_empty() && to != "zh" {
                        out.push(' ');
                    }
                    out.push_str(s.trim());
                }
                Ok(None) => return Ok(()),
                Err(e) => {
                    end = Some(Err(e));
                    break;
                }
            }
        }
        if !out.is_empty() {
            emit(Event::Part(i, out, end.is_none()));
        }
        match end {
            None => {}
            Some(Ok(())) => {
                emit(Event::Done(true));
                return Ok(());
            }
            Some(Err(e)) => return Err(e),
        }
    }
    emit(Event::Done(false));
    Ok(())
}

/// Делит абзац на куски по предложениям, а слишком длинное предложение по словам.
fn pieces(text: &str, most: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in BasicSegmenter.sentences(text) {
        let s = s.of(text);
        match out.last_mut() {
            Some(l) if l.len() + 1 + s.len() <= most => {
                l.push(' ');
                l.push_str(s);
                continue;
            }
            _ => out.push(String::new()),
        }
        for word in s.split_inclusive(' ') {
            for c in word.chars().collect::<Vec<_>>().chunks(most / 4) {
                let c: String = c.iter().collect();
                if out.last().is_some_and(|l| l.len() + c.len() > most) {
                    out.push(String::new());
                }
                if let Some(l) = out.last_mut() {
                    l.push_str(&c);
                }
            }
        }
    }
    out.retain(|p| !p.trim().is_empty());
    out
}

fn percent(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `Ok(None)` значит, что запрос отменили.
fn ask_mymemory(
    home: &str,
    text: &str,
    from: &str,
    to: &str,
    cancel: &AtomicBool,
) -> Result<Option<String>, Stop> {
    let other = |s: String| Stop(Some(Offer::Service), s);
    let code = |c: &str| {
        if c == "zh" {
            "zh-CN".to_string()
        } else {
            c.to_string()
        }
    };
    let mut url = Url::parse(home).ok_or_else(|| other(t(T::ErrUrl).into()))?;
    url.path = format!(
        "/get?q={}&langpair={}%7C{}",
        percent(text.trim()),
        code(from),
        code(to)
    );
    let mut raw = Vec::new();
    let status = request("GET", &url, &[], &[], cancel, |_, c| {
        if raw.len() < 1 << 20 {
            raw.extend_from_slice(c);
        }
    });
    let status = match status {
        Ok(s) => s,
        Err(e) => {
            return match api::net_text(e) {
                Some(s) => Err(other(s)),
                None => Ok(None),
            };
        }
    };
    let v: Value = serde_json::from_slice(&raw).unwrap_or_default();
    // Код ответа бывает и числом, и строкой, а в заголовке при этом может стоять 200.
    let inner = &v["responseStatus"];
    let inner = inner
        .as_u64()
        .or_else(|| inner.as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(status as u64);
    if status == 429 || inner == 429 || v["quotaFinished"] == Value::Bool(true) {
        return Err(other(t(T::ErrDayLimit).into()));
    }
    let answer = v["responseData"]["translatedText"].as_str().unwrap_or("");
    if status != 200 || inner != 200 || answer.is_empty() {
        let why = v["responseDetails"].as_str().unwrap_or("");
        let why: String = why.chars().take(200).collect();
        return Err(other(format!("{}\nHTTP {inner} {why}", t(T::ErrServer))));
    }
    Ok(Some(entities(answer)))
}

/// Иногда знаки приходят в записи для веб-страниц.
fn entities(s: &str) -> String {
    let mut s = s.to_string();
    for (from, to) in [
        ("&#39;", "'"),
        ("&quot;", "\""),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&amp;", "&"),
    ] {
        s = s.replace(from, to);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn long_text_is_cut_between_sentences() {
        let p = pieces("One two. Three four! Five", 12);
        assert_eq!(p, ["One two.", "Three four!", "Five"]);
        assert_eq!(pieces("One. Two.", 100), ["One. Two."]);
        let long = "слово ".repeat(200);
        let p = pieces(&long, PIECE);
        assert!(p.len() > 3 && p.iter().all(|x| x.len() <= PIECE));
        assert_eq!(p.concat(), long.trim_end().to_string());
        let solid = "字".repeat(500);
        assert!(pieces(&solid, PIECE).iter().all(|x| x.len() <= PIECE));
        assert_eq!(pieces(&solid, PIECE).concat(), solid);
    }

    #[test]
    fn chosen_language_beats_the_guess() {
        let text = ["Hello, how are you?".to_string()];
        assert_eq!(source(&text, None), Some("en"));
        assert_eq!(source(&text, Some("ru")), Some("ru"));
        assert_eq!(source(&text, Some("zh-Hans-CN")), Some("zh"));
        assert_eq!(source(&text, Some("ja")), Some("en"));
    }

    #[test]
    fn mixed_chats_lose_nothing() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let mine = "Хорошо, тогда встретимся завтра у входа в девять утра";
        for theirs in ["John: ok, see you there", "Анна: ok, see you there"] {
            let p = plan(&v(&[mine, theirs, "12:45"]), None, "ru");
            let want = vec![
                (mine.to_string(), false),
                (theirs.to_string(), true),
                ("12:45".to_string(), false),
            ];
            assert_eq!(p, Plan::Translate("en", want));
        }
        // Английский в китайском чате, когда переводят на китайский.
        let p = plan(
            &v(&["大家好，明天的会议改到下午三点", "See you there"]),
            None,
            "zh",
        );
        assert!(matches!(p, Plan::Translate("en", v) if !v[0].1 && v[1].1));
        assert_eq!(plan(&v(&[mine]), None, "ru"), Plan::Same);
        assert_eq!(
            plan(&v(&[mine, "https://example.com/page"]), None, "ru"),
            Plan::Same
        );
        assert_eq!(plan(&v(&[mine, "안녕하세요"]), None, "ru"), Plan::Unknown);
        // Длинное латинское имя не прячет ни иероглифы, ни кириллицу.
        let p = plan(
            &v(&["更新已经准备好了", "Microsoft 账户", "Windows"]),
            None,
            "en",
        );
        assert!(matches!(p, Plan::Translate("zh", v) if v[0].1 && v[1].1 && !v[2].1));
        let p = plan(&v(&["DragonSlayer: 不行"]), None, "en");
        assert!(matches!(p, Plan::Translate("zh", v) if v[0].1));
        let p = plan(&v(&["Вход в Google Chrome"]), None, "en");
        assert!(matches!(p, Plan::Translate("ru", v) if v[0].1));
        assert_eq!(
            plan(&v(&["Meeting with Анна tomorrow"]), None, "en"),
            Plan::Same
        );
        // Русский и украинский пишутся одинаково, поэтому переводится всё.
        let p = plan(&v(&[mine]), None, "uk");
        assert!(matches!(p, Plan::Translate("ru", v) if v[0].1));
    }

    fn reply(body: &'static str) -> (Result<Option<String>, Stop>, String) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let home = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut b = [0u8; 8192];
            let n = s.read(&mut b).unwrap();
            let head = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
            s.write_all(format!("{head}{body}").as_bytes()).unwrap();
            String::from_utf8_lossy(&b[..n]).into_owned()
        });
        let r = ask_mymemory(&home, "Hi & bye?", "en", "zh", &AtomicBool::new(false));
        (r, h.join().unwrap())
    }

    #[test]
    fn mymemory_answers_are_understood() {
        let (r, req) = reply(
            r#"{"responseData":{"translatedText":"it&#39;s &amp; ok"},"responseStatus":200}"#,
        );
        assert_eq!(r.ok().unwrap().as_deref(), Some("it's & ok"));
        assert!(
            req.starts_with("GET /get?q=Hi%20%26%20bye%3F&langpair=en%7Czh-CN HTTP/1.1"),
            "{req}"
        );
        let (r, _) = reply(
            r#"{"responseData":{"translatedText":"INVALID"},"responseStatus":"403","responseDetails":"NO PAIR"}"#,
        );
        assert!(matches!(r, Err(Stop(Some(Offer::Service), s)) if s.contains("403 NO PAIR")));
        let (r, _) =
            reply(r#"{"responseData":{"translatedText":"MYMEMORY WARNING"},"responseStatus":429}"#);
        assert!(matches!(r, Err(Stop(Some(Offer::Service), s)) if s == t(T::ErrDayLimit)));
    }
}
