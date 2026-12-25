//! Распознавание текста средствами Windows: работает без интернета и без ключа.

use crate::shot::Shot;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;
use windows::core::{HSTRING, Result};

/// Установленные языки распознавания: код и название.
pub fn languages() -> Vec<(String, String)> {
    let mut v = Vec::new();
    if let Ok(list) = OcrEngine::AvailableRecognizerLanguages() {
        for l in list {
            if let (Ok(tag), Ok(name)) = (l.LanguageTag(), l.NativeName()) {
                v.push((tag.to_string_lossy(), name.to_string_lossy()));
            }
        }
    }
    v
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x2e80..=0x2fdf | 0x3000..=0x30ff | 0x3400..=0x4dbf | 0x4e00..=0x9fff
        | 0xf900..=0xfaff | 0xff00..=0xffef | 0x20000..=0x2ffff)
}

/// Корейские слова разделяются пробелами, поэтому в `is_cjk` хангыль не входит.
fn is_east_asian(c: char) -> bool {
    is_cjk(c) || matches!(c as u32, 0x1100..=0x11ff | 0x3130..=0x318f | 0xac00..=0xd7af)
}

fn is_cyrillic(c: char) -> bool {
    matches!(c as u32, 0x400..=0x52f)
}

/// Движок ставит пробел после каждого «слова», а у иероглифов слово это один знак.
fn join_words(words: &[String]) -> String {
    let mut s = String::new();
    for w in words {
        let glue = match (s.chars().last(), w.chars().next()) {
            (Some(a), Some(b)) => is_cjk(a) && is_cjk(b),
            _ => true,
        };
        if !glue {
            s.push(' ');
        }
        s.push_str(w);
    }
    s
}

/// Строка на снимке и её место.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub text: String,
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
    /// Ширина первого слова: по ней видно, поместилось бы оно на строке выше.
    pub first: f32,
}

fn lines(r: &OcrResult) -> Result<Vec<Line>> {
    let mut out = Vec::new();
    for line in r.Lines()? {
        let mut words = Vec::new();
        let (mut left, mut top) = (f32::MAX, f32::MAX);
        let (mut right, mut bottom, mut first) = (0.0f32, 0.0f32, None);
        for w in line.Words()? {
            words.push(w.Text()?.to_string_lossy());
            let b = w.BoundingRect()?;
            first.get_or_insert(b.Width);
            left = left.min(b.X);
            top = top.min(b.Y);
            right = right.max(b.X + b.Width);
            bottom = bottom.max(b.Y + b.Height);
        }
        if let Some(first) = first {
            out.push(Line {
                text: join_words(&words),
                left,
                right,
                top,
                bottom,
                first,
            });
        }
    }
    Ok(out)
}

fn joined(lines: &[Line]) -> String {
    let v: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    v.join("\n")
}

/// Собирает абзацы: предложение, перенесённое на новую строку, нужно переводить целиком,
/// а сообщения чата и пункты меню, наоборот, порознь.
pub fn paragraphs(lines: &[Line]) -> Vec<String> {
    let height = |l: &Line| (l.bottom - l.top).max(1.0);
    // Строки одного столбца, идущие подряд.
    let together = |a: &Line, b: &Line| {
        let h = height(a).min(height(b));
        let gap = b.top - a.bottom;
        b.top > a.top + h * 0.5
            && gap < h * 1.1
            && (a.left - b.left).abs() < h * 2.0
            && height(a).max(height(b)) < h * 1.6
    };
    let mut out: Vec<String> = Vec::new();
    let mut start = 0;
    while start < lines.len() {
        let mut end = start + 1;
        while end < lines.len() && together(&lines[end - 1], &lines[end]) {
            end += 1;
        }
        let block = &lines[start..end];
        let edge = block.iter().map(|l| l.right).fold(0.0, f32::max);
        let left = block.iter().map(|l| l.left).fold(f32::MAX, f32::min);
        let near = edge - (edge - left) * 0.12;
        let full = block.iter().filter(|l| l.right >= near).count() > 1;
        for (i, l) in block.iter().enumerate() {
            let wrapped = i > 0 && wraps(&block[i - 1], l, edge, full);
            match out.last_mut().filter(|_| wrapped) {
                Some(p) => append(p, &l.text),
                None => out.push(l.text.clone()),
            }
        }
        start = end;
    }
    out.retain(|p| !p.trim().is_empty());
    out
}

/// Перенесена ли строка с предыдущей. `edge` это правый край столбца.
/// `full`: до него доходит не одна строка.
fn wraps(above: &Line, l: &Line, edge: f32, full: bool) -> bool {
    // Законченное предложение продолжать нечем, а сообщение чата начинается с имени или времени.
    if above.text.ends_with(['.', '!', '?', '…', '。', '！', '？']) || is_message(&l.text) {
        return false;
    }
    let h = (above.bottom - above.top).max(1.0);
    // Перенос вынужденный, только если первое слово не поместилось бы выше.
    let no_room = above.right + l.first + h * 0.2 > edge;
    // Пункты меню тоже заполняют свой столбец, но они короткие.
    let words = above.text.split_whitespace().count();
    let long = above.text.chars().any(is_cjk) || words >= 3;
    // С большой буквы обычно начинается новое, поэтому нужна ещё одна строка той же ширины.
    let capital = l.text.chars().next().is_some_and(char::is_uppercase);
    no_room && long && above.right - above.left >= h * 8.0 && (!capital || full)
}

/// Начало сообщения: «Анна:», «Анна Б.:» или «[12:34]».
fn is_message(s: &str) -> bool {
    let s = s.trim_start_matches(['[', '(']);
    let digits = s.chars().take_while(char::is_ascii_digit).count();
    if (1..=2).contains(&digits) && s[digits..].starts_with(':') {
        return true;
    }
    let Some((name, _)) = s.split_once([':', '：']) else {
        return false;
    };
    name.chars().count() <= 24
        && name.split_whitespace().count() <= 3
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_uppercase() || is_cjk(c))
}

fn append(p: &mut String, next: &str) {
    let (last, first) = (p.chars().last(), next.chars().next());
    let glue = match (last, first) {
        (Some(a), Some(b)) => is_cjk(a) && is_cjk(b),
        _ => true,
    };
    // Слово, разорванное переносом.
    if last == Some('-') && first.is_some_and(char::is_lowercase) {
        p.pop();
    } else if !glue {
        p.push(' ');
    }
    p.push_str(next);
}

/// Чего нет в прошлом снимке той же области. Чат мог прокрутиться, поэтому ищем самую длинную
/// общую последовательность, а не сравниваем по местам. Сравниваем строки, а не абзацы: они
/// от снимка к снимку могут складываться по-разному.
pub fn fresh(before: &[Line], now: &[Line]) -> Vec<Line> {
    let key = |l: &Line| -> Vec<char> {
        l.text
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let (a, b): (Vec<_>, Vec<_>) = (
        before.iter().map(key).collect(),
        now.iter().map(key).collect(),
    );
    let (n, m) = (a.len(), b.len());
    let mut best = vec![vec![0u32; m + 1]; n + 1];
    let same: Vec<Vec<bool>> = a
        .iter()
        .map(|x| b.iter().map(|y| alike(x, y)).collect())
        .collect();
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            best[i][j] = if same[i][j] {
                best[i + 1][j + 1] + 1
            } else {
                best[i + 1][j].max(best[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while j < m {
        if i < n && same[i][j] {
            (i, j) = (i + 1, j + 1);
        } else if i < n && best[i + 1][j] >= best[i][j + 1] {
            i += 1;
        } else {
            // Строка из одних значков нового не добавляет.
            if !b[j].is_empty() {
                out.push(now[j].clone());
            }
            j += 1;
        }
    }
    out
}

/// Распознавание одной и той же строки может отличаться парой букв.
fn alike(a: &[char], b: &[char]) -> bool {
    if a == b {
        return true;
    }
    if a.len().min(b.len()) < 6 {
        return false;
    }
    let pairs = |v: &[char]| {
        let mut p: Vec<(char, char)> = v.windows(2).map(|w| (w[0], w[1])).collect();
        p.sort_unstable();
        p
    };
    let (x, y) = (pairs(a), pairs(b));
    let (mut i, mut j, mut hit) = (0, 0, 0);
    while i < x.len() && j < y.len() {
        match x[i].cmp(&y[j]) {
            std::cmp::Ordering::Equal => (i, j, hit) = (i + 1, j + 1, hit + 1),
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    hit * 200 >= (x.len() + y.len()) * 85
}

fn run(tag: &str, bmp: &SoftwareBitmap) -> Result<Vec<Line>> {
    let engine = OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(&HSTRING::from(tag))?)?;
    lines(&engine.RecognizeAsync(bmp)?.join()?)
}

/// Доля символов, подходящих под условие, среди букв и иероглифов.
fn share(s: &str, f: fn(char) -> bool) -> f32 {
    let all = s.chars().filter(|c| c.is_alphabetic()).count();
    let hit = s.chars().filter(|c| c.is_alphabetic() && f(*c)).count();
    if all == 0 {
        0.0
    } else {
        hit as f32 / all as f32
    }
}

fn script(tag: &str) -> u8 {
    let t = tag.to_ascii_lowercase();
    let starts = |list: &[&str]| list.iter().any(|p| t.starts_with(p));
    if starts(&["zh", "ja", "ko"]) {
        0
    } else if starts(&["ru", "uk", "be", "bg", "sr-cyrl", "mk"]) {
        1
    } else {
        2
    }
}

/// Движок знает только свой язык и на чужом выдаёт похожие буквы, поэтому пробуем
/// установленные языки по очереди: иероглифы, кириллица, латиница.
fn pick(results: &[(u8, String)]) -> usize {
    let best = |want: u8, f: fn(char) -> bool, min: f32| {
        results
            .iter()
            .enumerate()
            .filter(|(_, (s, text))| *s == want && !text.trim().is_empty() && share(text, f) >= min)
            .max_by_key(|(_, (_, text))| text.chars().filter(|c| f(*c)).count())
            .map(|(i, _)| i)
    };
    // Из одних цифр китайский движок делает похожие иероглифы.
    let digits = |t: &str| t.chars().filter(char::is_ascii_digit).count();
    let number = results
        .iter()
        .position(|(s, t)| *s == 2 && digits(t) > 1 && !t.chars().any(char::is_alphabetic));
    let strange = |t: &str| t.chars().filter(|c| is_east_asian(*c)).count();
    let most = results.iter().map(|(_, t)| strange(t)).max().unwrap_or(0);
    number
        .filter(|&i| most <= digits(&results[i].1))
        .or_else(|| best(0, is_east_asian, 0.2))
        .or_else(|| best(1, is_cyrillic, 0.3))
        .or_else(|| best(2, |c| !is_east_asian(c) && !is_cyrillic(c), 0.0))
        .or_else(|| {
            results
                .iter()
                .enumerate()
                .max_by_key(|(_, (_, t))| t.len())
                .map(|(i, _)| i)
        })
        .unwrap_or_default()
}

/// Распознаёт текст одной строкой; переносы такие же, как на снимке.
pub fn recognize(shot: &Shot, tag: Option<&str>) -> Result<Option<String>> {
    let found = read(shot, tag)?;
    Ok(found.map(|l| joined(&l).trim().to_string()))
}

/// Распознаёт строки. `tag` задаёт язык, `None` подбирает его сам.
/// Возвращает `None`, если в Windows нет ни одного языка распознавания.
pub fn read(shot: &Shot, tag: Option<&str>) -> Result<Option<Vec<Line>>> {
    let tags: Vec<String> = match tag {
        Some(t) => vec![t.into()],
        None => languages().into_iter().map(|l| l.0).collect(),
    };
    if tags.is_empty() {
        return Ok(None);
    }
    let max = OcrEngine::MaxImageDimension().unwrap_or(2600) as i32;
    let long = shot.w.max(shot.h);
    let prepared = if long * 2 <= max.min(4000) {
        shot.double()
    } else {
        shot.fit(max)
    };
    let writer = DataWriter::new()?;
    writer.WriteBytes(&prepared.px)?;
    let bmp = SoftwareBitmap::CreateCopyFromBuffer(
        &writer.DetachBuffer()?,
        BitmapPixelFormat::Bgra8,
        prepared.w,
        prepared.h,
    )?;
    let (mut results, mut texts) = (Vec::new(), Vec::new());
    let mut error = None;
    for t in tags.iter().take(6) {
        match run(t, &bmp) {
            Ok(l) => {
                texts.push((script(t), joined(&l)));
                results.push(l);
            }
            Err(e) => error = Some(e),
        }
    }
    match error {
        Some(e) if results.is_empty() => Err(e),
        _ => Ok(Some(results.swap_remove(pick(&texts)))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hieroglyphs_are_joined_without_spaces() {
        let w = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(join_words(&w("你 好 ， 世 界")), "你好，世界");
        assert_eq!(join_words(&w("Hello big world")), "Hello big world");
        assert_eq!(join_words(&w("版 本 Windows 11")), "版本 Windows 11");
        assert_eq!(join_words(&[]), "");
    }

    #[test]
    fn picks_the_engine_that_knows_the_script() {
        let r = |zh: &str, ru: &str, en: &str| {
            let all = [(2, en.into()), (1, ru.into()), (0, zh.into())];
            all[pick(&all)].1.clone()
        };
        assert_eq!(r("你好世界", "1ж7", "'hr"), "你好世界");
        assert_eq!(r("npuBeT", "Привет, мир", "npuBeT, Mup"), "Привет, мир");
        assert_eq!(
            r("Hello wor1d", "Hello world", "Hello world!"),
            "Hello world!"
        );
        assert_eq!(r("안녕하세요 여러분", "", "OLHd"), "안녕하세요 여러분");
        assert_eq!(r("48 西", "4827", "4827"), "4827");
        assert_eq!(r("第3页共12页的内容", "%3", "%3 12"), "第3页共12页的内容");
        assert_eq!(r("", "", ""), "");
        assert_eq!(pick(&[]), 0);
    }

    fn line(text: &str, left: f32, right: f32, row: f32) -> Line {
        Line {
            text: text.into(),
            left,
            right,
            top: row * 30.0,
            bottom: row * 30.0 + 20.0,
            first: text.split(' ').next().unwrap_or("").chars().count() as f32 * 10.0,
        }
    }

    #[test]
    fn wrapped_lines_become_one_paragraph() {
        let l = [
            line("The update improves battery", 10.0, 280.0, 0.0),
            line("life and fixes several cra-", 10.0, 290.0, 1.0),
            line("shes.", 10.0, 60.0, 2.0),
            line("Second paragraph starts", 10.0, 240.0, 3.0),
        ];
        assert_eq!(
            paragraphs(&l),
            [
                "The update improves battery life and fixes several crashes.",
                "Second paragraph starts"
            ]
        );
    }

    #[test]
    fn chat_messages_do_not_stick_together() {
        let chat = [
            line("Anna: are we meeting tomorrow at nine", 10.0, 400.0, 0.0),
            line("Bob: yes sure", 10.0, 150.0, 1.0),
            line("[12:40] see you there then", 10.0, 300.0, 2.0),
            line("Great, I will bring the tickets", 10.0, 330.0, 3.0),
        ];
        assert_eq!(paragraphs(&chat).len(), 4);
        // Новый ответ не склеивается со старым вопросом и не теряется.
        let new = fresh(&chat[..1], &chat[..2]);
        assert_eq!(paragraphs(&new), ["Bob: yes sure"]);
        assert!(is_message("Анна Б.: привет") && is_message("12:34 привет"));
        assert!(!is_message("the rules are: first") && !is_message("2026 год"));
    }

    #[test]
    fn menu_items_and_messages_stay_apart() {
        let l = [
            line("File", 10.0, 50.0, 0.0),
            line("Edit", 10.0, 50.0, 1.0),
            line("Preferences", 10.0, 120.0, 2.0),
            line("Exit", 10.0, 50.0, 3.0),
            // Другой столбец и далёкая строка тоже отдельно.
            line("Total", 400.0, 450.0, 3.0),
            line("Footer", 10.0, 70.0, 9.0),
            line("Save the file", 10.0, 140.0, 12.0),
            line("Open", 10.0, 50.0, 13.0),
        ];
        assert_eq!(paragraphs(&l).len(), 8);
        assert!(paragraphs(&[]).is_empty());
    }

    #[test]
    fn only_new_messages_are_taken() {
        let v = |s: &[&str]| {
            let l = |(i, x): (usize, &&str)| line(x, 10.0, 10.0 + 10.0 * x.len() as f32, i as f32);
            s.iter().enumerate().map(l).collect::<Vec<_>>()
        };
        let texts = |v: Vec<Line>| v.into_iter().map(|l| l.text).collect::<Vec<_>>();
        let before = v(&["Anna: hello there", "ok", "Bob: how are you today"]);
        // Чат прокрутился, а одну букву прочитали иначе.
        let now = v(&[
            "ok",
            "Bob: how are you todav",
            "Anna: fine, thanks",
            "ok",
            "* *",
        ]);
        assert_eq!(texts(fresh(&before, &now)), ["Anna: fine, thanks", "ok"]);
        assert!(fresh(&before, &before).is_empty());
        assert_eq!(fresh(&[], &before), before);
        assert_eq!(fresh(&v(&["Yes, I can"]), &v(&["No, I cannot"])).len(), 1);
    }
}
