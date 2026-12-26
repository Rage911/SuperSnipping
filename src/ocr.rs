//! Распознавание текста средствами Windows: работает без интернета и без ключа.

use crate::language::{script, share};
use crate::shot::Shot;
use std::cmp::Ordering;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;
use windows::Win32::Globalization::WideCharToMultiByte;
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

pub fn is_cjk(c: char) -> bool {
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

/// Слово на снимке; у иероглифов это один знак.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

/// Строка и её место в точках снимка.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub text: String,
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
    /// Ширина первого слова: по ней видно, поместилось бы оно на строке выше.
    pub first: f32,
    pub words: Vec<Word>,
    /// Строка начинает новый пункт: перед ней стоял значок или маркер списка.
    pub item: bool,
}

impl Line {
    /// Собирает строку из слов; без слов строки нет.
    pub fn of(words: Vec<Word>) -> Option<Line> {
        let first = words.first()?;
        let texts: Vec<String> = words.iter().map(|w| w.text.clone()).collect();
        let least = |f: fn(&Word) -> f32| words.iter().map(f).fold(f32::MAX, f32::min);
        let most = |f: fn(&Word) -> f32| words.iter().map(f).fold(0.0, f32::max);
        Some(Line {
            text: join_words(&texts),
            left: least(|w| w.left),
            right: most(|w| w.right),
            top: least(|w| w.top),
            bottom: most(|w| w.bottom),
            first: first.right - first.left,
            item: opens_item(&texts[0], texts.get(1).map_or("", String::as_str))
                || eastern_item(&texts),
            words,
        })
    }
}

/// Начинается ли со знака `sign` новый пункт. С тире и звёздочки может начаться и просто
/// перенесённая строка, поэтому после них нужна большая буква.
pub fn opens_item(sign: &str, next: &str) -> bool {
    let number = sign
        .strip_suffix(['.', ')'])
        .is_some_and(|n| (1..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()));
    sign.starts_with(['•', '●', '○', '▪', '■', '◦'])
        || ((number || sign.starts_with(['-', '–', '—', '*', '·']))
            && next.chars().next().is_some_and(|c| !c.is_lowercase()))
}

/// Китайский движок отделяет точку от номера пункта и иногда видит на её месте запятую: «4 ．重新启动».
fn eastern_item(t: &[String]) -> bool {
    let [n, sign, next, ..] = t else { return false };
    n.len() < 3
        && n.bytes().all(|b| b.is_ascii_digit())
        && ["．", ".", "，", "、", "）"].contains(&sign.as_str())
        && next.starts_with(|c: char| c.is_alphabetic())
}

/// `k` переводит точки распознанной картинки в точки снимка.
fn lines(r: &OcrResult, k: f32) -> Result<Vec<Line>> {
    let mut out = Vec::new();
    for line in r.Lines()? {
        let mut words = Vec::new();
        for w in line.Words()? {
            let b = w.BoundingRect()?;
            words.push(Word {
                text: w.Text()?.to_string_lossy(),
                left: b.X * k,
                right: (b.X + b.Width) * k,
                top: b.Y * k,
                bottom: (b.Y + b.Height) * k,
            });
        }
        out.extend(Line::of(words));
    }
    Ok(out)
}

fn joined(lines: &[Line]) -> String {
    let v: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    v.join("\n")
}

/// Абзац и строки снимка, из которых он собран.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub text: String,
    pub lines: Vec<Line>,
    /// Начало первой строки, которое остаётся на снимке: канал и имя в чате игры.
    pub head: Option<Line>,
}

/// Насколько буквы текста поднимаются над линией строки и опускаются под неё, в долях кегля.
fn reach(s: &str) -> (f32, f32) {
    let (mut up, mut down) = (0.0f32, 0.0f32);
    for c in s.chars().filter(|c| !c.is_whitespace()) {
        let (u, d) = match c {
            _ if is_cjk(c) => (0.82, 0.1),
            'g' | 'p' | 'q' | 'y' | 'р' | 'у' | 'ц' | 'щ' => (0.5, 0.2),
            'j' | 'ф' | 'Q' | 'Щ' | 'Ц' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '/' => {
                (0.72, 0.2)
            }
            ',' | ';' => (0.1, 0.12),
            '.' | '…' | '_' => (0.1, 0.0),
            '-' | '–' | '—' | '·' | '•' | '~' | '=' => (0.35, 0.0),
            'b' | 'd' | 'f' | 'h' | 'k' | 'l' | 'i' | 't' | 'б' | 'ё' | 'й' | 'і' | 'ї' => {
                (0.72, 0.0)
            }
            _ if c.is_lowercase() => (0.5, 0.0),
            _ => (0.71, 0.0),
        };
        (up, down) = (up.max(u), down.max(d));
    }
    if up + down < 0.3 {
        (0.71, 0.0)
    } else {
        (up, down)
    }
}

impl Line {
    /// Кегль: высота строки зависит ещё и от того, какие в ней буквы.
    pub fn em(&self) -> f32 {
        let (up, down) = reach(&self.text);
        ((self.bottom - self.top) / (up + down)).max(1.0)
    }

    /// Линия, на которой стоят буквы, если кегль равен `em`.
    pub fn base(&self, em: f32) -> f32 {
        self.bottom - reach(&self.text).1 * em
    }
}

/// Вторая строка продолжает столбец первой.
pub fn together(a: &Line, b: &Line) -> bool {
    // В строке «euros.» нет ни высоких букв, ни хвостов, поэтому сравниваем не сами
    // прямоугольники, а место, которое занял бы на их строках любой текст.
    let full = |l: &Line| {
        let em = l.em();
        let base = l.base(em);
        (base - em * 0.72, base + em * 0.2)
    };
    let ((at, ab), (bt, bb)) = (full(a), full(b));
    let (ah, bh) = (ab - at, bb - bt);
    let h = ah.min(bh);
    // Пункты списка стоят реже строк одного абзаца, поэтому лишнего места не прощаем.
    let real = (a.bottom - a.top).min(b.bottom - b.top).max(1.0);
    bt > at + h * 0.5
        && (bt - ab < h * 0.6 || b.top - a.bottom < real * 1.1)
        && ((a.left - b.left).abs() < h * 2.0 || centred(a, b))
        && ah.max(bh) < h * 1.6
}

/// Строки выровнены по середине, а не по левому краю.
fn centred(a: &Line, b: &Line) -> bool {
    let em = a.em().min(b.em());
    (a.left - b.left).abs() > em * 0.5 && (a.left + a.right - b.left - b.right).abs() < em
}

pub fn paragraphs(lines: &[Line]) -> Vec<String> {
    blocks(lines).into_iter().map(|b| b.text).collect()
}

/// Собирает абзацы: предложение, перенесённое на новую строку, нужно переводить целиком,
/// а сообщения чата и пункты меню, наоборот, порознь.
pub fn blocks(lines: &[Line]) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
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
        let even = block.iter().filter(|l| l.right >= edge - l.em()).count() > 1;
        for (i, l) in block.iter().enumerate() {
            // Строка на другом языке это новое сообщение, если фраза не продолжается и после неё:
            // название программы бывает длиной в целую строку.
            let alien = |above: &str| {
                let back = block.get(i + 1).is_some_and(|n| !apart(above, &n.text));
                apart(above, &l.text) && !back
            };
            let wrapped = i > 0
                && wraps(&block[i - 1], l, edge, (full, even))
                && out.last().is_some_and(|p| !alien(&p.text));
            match out.last_mut().filter(|_| wrapped) {
                Some(p) => {
                    append(&mut p.text, &l.text);
                    p.lines.push(l.clone());
                }
                None => out.push(Block {
                    text: l.text.clone(),
                    lines: vec![l.clone()],
                    head: None,
                }),
            }
        }
        start = end;
    }
    out.retain(|p| !p.text.trim().is_empty());
    out
}

/// Перенесена ли строка с предыдущей. `edge` это правый край столбца.
/// `full`: до него доходит не одна строка.
fn wraps(above: &Line, l: &Line, edge: f32, (full, even): (bool, bool)) -> bool {
    // Законченное предложение продолжать нечем, а сообщение чата начинается с имени или времени.
    let ended = above.text.ends_with(['.', '!', '?', '…', '。', '！', '？']);
    // «[System] Server restart» после «[世界] [剑客]:» это новое сообщение, хотя имени в нём нет.
    let channel = l.text.starts_with('[') && above.text.starts_with('[');
    if ended || channel || l.item || is_message(&l.text) {
        return false;
    }
    let h = above.em() * 0.92;
    // Перенос вынужденный, только если первое слово не поместилось бы выше.
    // У пункта списка маркер стоит левее текста, и это не выравнивание по середине.
    let middle = !above.item && centred(above, l);
    let sides = if middle { 2.0 } else { 1.0 };
    let no_room = l.first + h * 0.2 > (edge - above.right) * sides;
    // Пункты меню тоже заполняют свой столбец, но они короткие.
    let words = above.text.split_whitespace().count();
    let long = above.text.chars().any(is_cjk) || words >= 3;
    // С большой буквы обычно начинается новое, поэтому нужна ещё одна строка той же ширины.
    let capital = l.text.chars().next().is_some_and(char::is_uppercase);
    let tall = (above.bottom - above.top).max(1.0);
    // Первый иероглиф поместился бы почти на любой строке, поэтому короткий пункт меню легко
    // принять за полную строку абзаца. В абзаце полные строки кончаются на одном месте.
    let menu = above.text.chars().any(is_cjk) && !even;
    let least = if menu { 11.0 } else { 8.0 };
    no_room && long && above.right - above.left >= tall * least && (!capital || full)
}

/// Строки написаны разным письмом, и общего в них нет: это сообщения на разных языках.
fn apart(a: &str, b: &str) -> bool {
    let (Some(x), Some(y)) = (script(a), script(b)) else {
        return false;
    };
    x != y && share(a, y) == 0.0 && share(b, x) == 0.0
}

/// Начало сообщения: «Анна:», «Анна Б.:», «[12:34]» или «[1. Канал] [Анна]:».
fn is_message(s: &str) -> bool {
    if crate::local::heading(s).is_some() {
        return true;
    }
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
            // «ок» и «OK» могли прочитаться по-разному из-за новых строк рядом.
            .map(shape)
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

/// Одна и та же строка, даже если пару букв прочитали по-разному.
pub fn same_text(a: &str, b: &str) -> bool {
    let key = |s: &str| -> Vec<char> {
        let s = s.chars().filter(|c| c.is_alphanumeric());
        s.flat_map(char::to_lowercase).collect()
    };
    // Цена или время в похожем сообщении меняют его смысл.
    let digits = |s: &str| -> String { s.chars().filter(char::is_ascii_digit).collect() };
    digits(a) == digits(b) && alike(&key(a), &key(b))
}

/// Числа в тексте: цена, время, проценты. Цифра внутри слова это ошибка чтения, а не число.
pub fn numbers(text: &str) -> Vec<&str> {
    let bare = text
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()));
    bare.filter(|w| {
        w.contains(|c: char| c.is_ascii_digit()) && !w.contains(|c: char| c.is_alphabetic())
    })
    .collect()
}

/// Сколько слов прочитано с явной ошибкой: чужие буквы среди своих, цифры и знаки внутри слова.
pub fn odd(text: &str) -> usize {
    let russian = |c: char| ('\u{400}'..'\u{530}').contains(&c);
    let latin = |c: char| c.is_alphabetic() && c < '\u{250}';
    let count = |f: &dyn Fn(char) -> bool| text.chars().filter(|c| f(*c)).count();
    let ours = count(&russian) > count(&latin);
    let wrong = |w: &&str| {
        let w = w.trim_matches(|c: char| !c.is_alphanumeric());
        let letters = w.chars().any(|c| latin(c) || russian(c));
        letters
            && w.chars().any(|c| {
                let alien = if ours { latin(c) } else { russian(c) };
                alien || c.is_ascii_digit() || "*|^~_<>\\".contains(c)
            })
    };
    text.split_whitespace().filter(wrong).count()
}

/// То же сообщение, в котором распознавание ошиблось буквой. Строже, чем `same_text`: одно
/// лишнее «не» меняет смысл на обратный, поэтому все слова должны быть на месте.
pub fn misread(a: &str, b: &str) -> bool {
    let words = |s: &str| -> Vec<Vec<char>> {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(|w| w.chars().flat_map(char::to_lowercase).collect())
            .collect()
    };
    let (a, b) = (words(a), words(b));
    a.len() == b.len()
        && a.iter().zip(&b).all(|(x, y)| {
            let wrong = x.iter().zip(y).filter(|(p, q)| p != q);
            let digit = wrong
                .clone()
                .any(|(p, q)| p.is_ascii_digit() || q.is_ascii_digit());
            // У иероглифов каждый знак это слово.
            let long = x.len() > 4 && !x.iter().copied().any(is_cjk);
            x == y || x.len() == y.len() && long && !digit && wrong.count() == 1
        })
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
            Ordering::Equal => (i, j, hit) = (i + 1, j + 1, hit + 1),
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
        }
    }
    hit * 200 >= (x.len() + y.len()) * 85
}

fn run(tag: &str, bmp: &SoftwareBitmap, k: f32) -> Result<Vec<Line>> {
    let engine = OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(&HSTRING::from(tag))?)?;
    lines(&engine.RecognizeAsync(bmp)?.join()?, k)
}

/// Распознаёт текст одной строкой; переносы такие же, как на снимке.
pub fn recognize(shot: &Shot, tag: Option<&str>) -> Result<Option<String>> {
    let found = read(shot, tag)?;
    Ok(found.map(|l| joined(&l).trim().to_string()))
}

/// Распознаёт строки. `tag` задаёт язык; без него каждое слово берётся у того языка, который
/// прочитал его лучше. Возвращает `None`, если в Windows нет ни одного языка распознавания.
pub fn read(shot: &Shot, tag: Option<&str>) -> Result<Option<Vec<Line>>> {
    Ok(by_all(shot, tag)?.map(|all| merge(&all)))
}

// ---- Одна строка из нескольких прочтений ----
//
// Движок знает только своё письмо, а на чужом выдаёт похожие буквы: «Anna» русский прочитает
// как «Аппа», «нужно» английский как «HYXHO», а «我的» они оба пропустят. Поэтому снимок читают
// все установленные языки, и строка собирается из слов, в которых они не ошиблись.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Eastern,
    Cyrillic,
    Latin,
}

fn kind(tag: &str) -> Kind {
    let t = tag.to_ascii_lowercase();
    let starts = |list: &[&str]| list.iter().any(|p| t.starts_with(p));
    if starts(&["zh", "ja", "ko"]) {
        Kind::Eastern
    } else if starts(&["ru", "uk", "be", "bg", "sr-cyrl", "mk"]) {
        Kind::Cyrillic
    } else {
        Kind::Latin
    }
}

/// Строка снимка глазами каждого движка.
struct Row {
    top: f32,
    bottom: f32,
    left: f32,
    right: f32,
    seen: Vec<Vec<Line>>,
}

/// Верх и низ строки по большинству её слов: значок или портрет рядом с текстом бывает высотой
/// в две строки и склеил бы их в одну.
fn band(l: &Line) -> (f32, f32) {
    let mut v: Vec<&Word> = l.words.iter().collect();
    v.sort_by(|a, b| (a.bottom - a.top).total_cmp(&(b.bottom - b.top)));
    let usual = v[(v.len() - 1) / 2];
    (usual.top, usual.bottom)
}

/// Находит, какие строки разных движков на самом деле одна. Порядок строк остаётся таким, в
/// каком их прочитали: столбцы друг за другом, а не вперемешку.
fn rows(all: &[(Kind, Vec<Line>)]) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    // Порядок задаёт тот, кто увидел больше строк, остальные его только дополняют.
    let mut order: Vec<usize> = (0..all.len()).collect();
    order.sort_by_key(|n| std::cmp::Reverse(all[*n].1.len()));
    for n in order {
        let lines = &all[n].1;
        let mut next = 0;
        for l in lines {
            let (top, bottom) = band(l);
            let mut row = Row {
                top,
                bottom,
                left: l.left,
                right: l.right,
                seen: vec![Vec::new(); all.len()],
            };
            // Один движок делит строку на части, другой читает её целиком: тогда это одна строка.
            let same = |r: &Row| {
                let both = bottom.min(r.bottom) - top.max(r.top);
                let less = (bottom - top).min(r.bottom - r.top);
                // После имени в чате промежуток шире обычного, но строка та же.
                let gap = less * 0.8;
                both > less * 0.5 && l.left < r.right + gap && l.right + gap > r.left
            };
            let (mut place, mut rest) = (None, false);
            let mut i = 0;
            while i < rows.len() {
                if !same(&rows[i]) {
                    i += 1;
                    continue;
                }
                let r = rows.remove(i);
                place.get_or_insert(i);
                next -= (i < next) as usize;
                rest |= !r.seen[n].is_empty();
                (row.top, row.bottom) = (row.top.min(r.top), row.bottom.max(r.bottom));
                (row.left, row.right) = (row.left.min(r.left), row.right.max(r.right));
                for (to, from) in row.seen.iter_mut().zip(r.seen) {
                    to.extend(from);
                }
            }
            row.seen[n].push(l.clone());
            let place = place.unwrap_or(next.min(rows.len()));
            rows.insert(place, row);
            // Остаток прочитанной раньше строки не возвращает нас наверх.
            next = if rest { next.max(place) + 1 } else { place + 1 };
        }
    }
    rows
}

/// Насколько можно верить тому, что слово написано этим письмом.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum Sure {
    Cyrillic,
    Latin,
    /// Так могло прочитаться и то, и другое: «оно» и «OHO», «сап» и «can».
    #[default]
    Either,
}

/// Место в строке, которое кириллический и латинский движки прочитали по-своему.
#[derive(Default)]
struct Spot {
    cyrillic: Vec<Word>,
    latin: Vec<Word>,
    sure: Sure,
    /// Насколько больше здесь латинских букв, которые ни с чем не спутать, чем русских.
    lean: i32,
}

fn letters(s: &str) -> impl Iterator<Item = char> {
    s.chars().filter(|c| c.is_alphabetic())
}

fn bare(s: &str) -> &str {
    s.trim_matches(|c: char| !c.is_alphanumeric())
}

/// Части слова: «Wi-Fi», «т.е.», «км/ч».
fn parts(words: &[Word]) -> impl Iterator<Item = &str> {
    let split = |w| bare(w).split(['-', '\'', '’', '.', '/']);
    let all = words.iter().flat_map(move |w| split(&w.text));
    all.filter(|p| !p.is_empty())
}

/// Русские и украинские слова, в которых нет латиницы. Украинскую «і» русский движок читает как
/// латинскую, и это не ошибка.
fn pure_cyrillic(words: &[Word]) -> bool {
    let own = |c: char| matches!(c, 'а'..='я' | 'А'..='Я' | 'i' | 'I') || "ёЁіІїЇєЄґҐ".contains(c);
    let digits = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
    parts(words).any(|p| p.chars().any(is_cyrillic))
        && parts(words).all(|p| p.chars().all(own) || digits(p))
}

/// Латинские слова без цифр внутри и без больших букв посередине. «q» без «u» бывает только в
/// русских словах, прочитанных латиницей: «ceiqac».
fn pure_latin(words: &[Word]) -> bool {
    let mut any = false;
    for part in parts(words) {
        let small = part.chars().skip(1).all(char::is_lowercase);
        let big = part.chars().all(char::is_uppercase);
        let lost = part
            .split(['q', 'Q'])
            .skip(1)
            .any(|s| !s.starts_with(['u', 'U']));
        let own = part
            .chars()
            .all(|c| c.is_alphabetic() && (c as u32) < 0x250);
        if !(small || big) || lost || !own {
            return false;
        }
        any = true;
    }
    any
}

impl Spot {
    fn judge(&mut self) {
        let text = |v: &[Word]| -> String { v.iter().map(|w| w.text.as_str()).collect() };
        let (c, l) = (text(&self.cyrillic), text(&self.latin));
        let cyrillic = pure_cyrillic(&self.cyrillic);
        // «нужно» превращается в «HYXHO», а настоящие большие буквы остались бы большими у обоих.
        let small = |s: &str| s.contains(char::is_lowercase);
        // «BH-4052-KT»: русский движок прочитает этот код такими же русскими буквами.
        let digits = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
        let coded = |w: &Word| {
            let own = parts(std::slice::from_ref(w)).filter(|p| !digits(p));
            Word {
                text: own.collect::<Vec<_>>().join("-"),
                ..w.clone()
            }
        };
        let clean = pure_latin(&self.latin.iter().map(coded).collect::<Vec<_>>());
        // И наоборот, «Группа» превращается в «rpynna», а «Перевести» в «nepesecw».
        let first = |s: &str| bare(s).chars().next();
        let pairs = [('Г', 'r'), ('П', 'n'), ('И', 'u')];
        let lost = pairs
            .iter()
            .any(|p| (first(&c), first(&l)) == (Some(p.0), Some(p.1)));
        let latin = clean && !(cyrillic && (small(&c) && !small(&l) || lost));
        // Сколько букв, которые ни с чем не спутать.
        let own = letters(&c).filter(|c| "бджзйлфцчшщъыэюяёєїґ".contains(low(*c)));
        let own = if cyrillic { own.count() } else { 0 };
        let theirs = letters(&l).filter(|c| "dfghjkmqstvwz".contains(*c) || *c as u32 >= 0xc0);
        let theirs = if latin { theirs.count() } else { 0 };
        self.lean = theirs as i32 - own as i32;
        // В больших буквах ошибаются оба: «NOT» и «ГЧОТ», «КЛЮЧ» и «KJIIOL4».
        let big = cyrillic && clean && !small(&c) && !small(&l);
        // «YouTube» русский движок читает как «УоиТиЬе». А «МосМетро» латинский читает как
        // «MocMeTpo»: больших букв там больше, чем было.
        let sure = |c: char| "бджзйлфцчшщъыэюяё".contains(low(c));
        let upper = |s: &str| letters(s).filter(|c| c.is_uppercase()).count();
        let fake = camel(&c) && camel(&l) && name(&l) && upper(&l) <= upper(&c);
        let fake = fake && !letters(&c).any(sure);
        self.sure = match (own, theirs) {
            _ if fake => Sure::Latin,
            _ if big || cyrillic && clean && twins(&c, &l) => Sure::Either,
            // А эти не получаются из латинских никогда.
            _ if cyrillic && letters(&c).any(|c| "яжцщъэюф".contains(low(c))) => {
                Sure::Cyrillic
            }
            (1.., 0) => Sure::Cyrillic,
            // Такая буква может быть и ошибкой: «Мова» и «Mosa», «семь» и «cetvlb».
            (0, 1..) if cyrillic => Sure::Either,
            (0, 1..) => Sure::Latin,
            (1.., 1..) => Sure::Either,
            _ if cyrillic && !latin && !l.is_empty() => Sure::Cyrillic,
            _ if !cyrillic && latin => Sure::Latin,
            _ => Sure::Either,
        };
    }

    /// Кириллицы здесь на самом деле нет.
    fn forget(&mut self) {
        // Числа одинаковы у всех, а «2560x1440» латинский движок может и не увидеть.
        self.cyrillic.retain(numeric);
        self.judge();
    }

    /// Сколько букв увидели оба движка.
    fn size(&self) -> usize {
        let all = self.cyrillic.iter().chain(&self.latin);
        all.map(|w| letters(&w.text).count()).sum()
    }

    /// Слово большими буквами.
    fn caps(&self) -> bool {
        let words = || {
            self.cyrillic
                .iter()
                .chain(&self.latin)
                .map(|w| w.text.as_str())
        };
        words().all(|w| w.chars().count() > 1 && !w.contains(char::is_lowercase))
    }

    /// Латинский движок прочитал маленькие буквы без цифр. Русские слова у него другие: «MVIH».
    fn plain(&self) -> bool {
        let digit = |w: &Word| w.text.contains(|c: char| c.is_ascii_digit());
        self.latin
            .iter()
            .any(|w| w.text.contains(char::is_lowercase))
            && !self.latin.iter().any(digit)
    }

    /// Латинский движок прочитал здесь настоящее слово из `least` букв или длиннее.
    fn long(&self, least: usize) -> bool {
        // «支持» латинский движок читает как «fifi».
        let clear = |w: &Word| letters(&w.text).any(|c| !"fijlrtI".contains(c));
        let word = |w: &Word| letters(&w.text).count() >= least && clear(w);
        pure_latin(&self.latin) && self.latin.iter().any(word)
    }

    fn has(&self, w: &Word) -> bool {
        self.cyrillic.iter().chain(&self.latin).any(|o| meets(o, w))
    }

    /// Слова того движка, который здесь не ошибся.
    fn choose(&self, sure: Sure) -> Vec<(Kind, Word)> {
        let (c, l) = (&self.cyrillic, &self.latin);
        let long = |v: &[Word]| v.iter().map(|w| w.text.chars().count()).sum::<usize>();
        let number = !c
            .iter()
            .chain(l)
            .any(|w| w.text.contains(char::is_alphabetic));
        // Процент читается как «0/0» или «96».
        let ours = match sure {
            _ if number => long(c) < long(l),
            Sure::Cyrillic => true,
            Sure::Latin => false,
            // Не помогли и соседи. Английские слова русский движок хоть где-то да прочитал бы
            // латиницей, а русские из похожих букв латинский читает большими.
            Sure::Either => {
                pure_cyrillic(c) && !l.iter().any(|w| w.text.contains(char::is_lowercase))
            }
        };
        if (ours || l.is_empty()) && !c.is_empty() {
            return c.iter().map(|w| (Kind::Cyrillic, w.clone())).collect();
        }
        l.iter().map(|w| (Kind::Latin, w.clone())).collect()
    }

    /// Ноль вместо буквы: «0k», где русский движок прочитал «ок».
    fn fix(&mut self) {
        // «300» и «12.03.2026» русский движок читает как «зоо» и «л 2.03.2026».
        let text = |v: &[Word]| -> String { v.iter().map(|w| w.text.as_str()).collect() };
        let (c, l) = (text(&self.cyrillic), text(&self.latin));
        let digit = |c: char| match c {
            'з' | 'З' => '3',
            'о' | 'О' => '0',
            'л' | 'Л' => '1',
            'б' => '6',
            'Б' => '5',
            'ч' | 'Ч' => '4',
            c => c,
        };
        let number = l.contains(|c: char| c.is_ascii_digit()) && letters(&l).next().is_none();
        let word = ["з", "о"].contains(&c.as_str());
        if number && c != l && !word && c.chars().map(digit).eq(l.chars()) {
            self.cyrillic = self.latin.clone();
        }
        let same = |c: &Word, l: &Word| twins(&c.text, &l.text) && !c.text.contains('0');
        for (c, l) in self.cyrillic.iter().zip(&mut self.latin) {
            // «1 000» и «1 OOO».
            if c.text.len() > 1 && c.text.bytes().all(|b| b == b'0') {
                l.text = c.text.clone();
            } else if same(c, l) {
                let small = l.text.contains(char::is_lowercase);
                l.text = l.text.replace('0', if small { "o" } else { "O" });
            }
        }
    }
}

/// Сколько букв в словах, которые точно написаны этим письмом.
fn sum<'a>(spots: impl Iterator<Item = &'a Spot>, want: Sure) -> usize {
    spots.filter(|s| s.sure == want).map(Spot::size).sum()
}

/// Чего больше, русского или латиницы; `tie` на случай, когда поровну. Английские названия в
/// русском тексте языка не меняют, поэтому сначала считаем без слов с большой буквы.
fn more<'a>(spots: impl Iterator<Item = &'a Spot> + Clone, tie: Sure) -> Sure {
    let small = |s: &&Spot| {
        let first = |w: &Word| bare(&w.text).starts_with(char::is_lowercase);
        s.sure != Sure::Latin || s.latin.iter().any(first)
    };
    let russian = sum(spots.clone(), Sure::Cyrillic);
    let plain = russian.cmp(&sum(spots.clone().filter(small), Sure::Latin));
    // Одна буква ещё ничего не значит, когда весь снимок на другом языке.
    let lean = || match spots.clone().map(|s| s.lean).sum::<i32>() {
        -1..=1 if tie != Sure::Either => Ordering::Equal,
        n => 0.cmp(&n),
    };
    match plain.then_with(lean) {
        Ordering::Less => Sure::Latin,
        Ordering::Equal if tie == Sure::Either && sum(spots, Sure::Latin) > russian => Sure::Latin,
        Ordering::Equal => tie,
        Ordering::Greater => Sure::Cyrillic,
    }
}

/// Число, хотя бы и с буквой: «2560x1440», «15%».
fn numeric(w: &Word) -> bool {
    let digits = w.text.chars().filter(char::is_ascii_digit).count();
    digits * 2 > w.text.chars().count()
}

/// Большая буква после маленькой, а маленьких всё равно больше: «YouTube», «OpenAI».
fn camel(s: &str) -> bool {
    let all: Vec<char> = letters(s).collect();
    let small = all.iter().filter(|c| c.is_lowercase()).count();
    small * 2 > all.len()
        && all
            .windows(2)
            .any(|w| w[0].is_lowercase() && w[1].is_uppercase())
}

/// Название с большими буквами посередине: «GitHub».
fn name(s: &str) -> bool {
    bare(s).len() > 2 && bare(s).bytes().all(|b| b.is_ascii_alphabetic())
}

/// «13,7%», где другие движки прочитали «13,796», а китайский увидел знак процента.
fn percent(w: &Word, eastern: &[Word]) -> Option<String> {
    let key = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
    let e = eastern
        .iter()
        .find(|e| meets(e, w) && e.text.ends_with('%'))?;
    let cut = ["96", "0/0", "0/o", "0/о"]
        .iter()
        .find_map(|t| w.text.strip_suffix(t))?;
    (key(cut) == key(&e.text)).then(|| format!("{cut}%"))
}

fn low(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// «ок» и «0k» выглядят одинаково.
fn twins(c: &str, l: &str) -> bool {
    c.chars().map(shape).eq(l.chars().map(shape))
}

/// Русские и латинские буквы, которые выглядят одинаково, превращаются в одну.
fn shape(c: char) -> char {
    match low(c) {
        'а' => 'a',
        'в' => 'b',
        'е' => 'e',
        'к' => 'k',
        'м' => 'm',
        'н' => 'h',
        'о' | '0' => 'o',
        'р' => 'p',
        'с' => 'c',
        'т' => 't',
        'у' => 'y',
        'х' => 'x',
        c => c,
    }
}

/// Какая часть слова `a` занята словом `b`.
fn covered(a: &Word, b: &Word) -> f32 {
    ((a.right.min(b.right) - a.left.max(b.left)) / (a.right - a.left).max(1.0)).max(0.0)
}

fn meets(a: &Word, b: &Word) -> bool {
    covered(a, b).max(covered(b, a)) > 0.35
}

/// Слова строки у того движка этого письма, который увидел в ней больше своих букв.
fn best(row: &Row, all: &[(Kind, Vec<Line>)], want: Kind) -> Vec<Word> {
    let own = |c: char| match want {
        Kind::Eastern => is_east_asian(c),
        Kind::Cyrillic => is_cyrillic(c),
        Kind::Latin => !is_east_asian(c) && !is_cyrillic(c),
    };
    let count = |l: &[Line]| -> usize {
        let hits = l
            .iter()
            .map(|l| letters(&l.text).filter(|c| own(*c)).count());
        hits.sum()
    };
    let fit = all.iter().zip(&row.seen).filter(|(a, _)| a.0 == want);
    let lines = fit.map(|(_, l)| l).max_by_key(|l| count(l));
    let mut words: Vec<Word> = lines
        .into_iter()
        .flatten()
        .flat_map(|l| l.words.clone())
        .collect();
    words.sort_by(|a, b| a.left.total_cmp(&b.left));
    words
}

/// Китайский движок ставит знаки и цифры порознь: «1 ， 799 ． 00». Собирает из них число.
fn glued(words: Vec<Word>) -> Vec<Word> {
    let digit = |s: &str, last: bool| {
        let c = if last {
            s.chars().last()
        } else {
            s.chars().next()
        };
        c.is_some_and(|c| c.is_ascii_digit())
    };
    let sign = |s: &str| -> Option<char> {
        Some(match s {
            "，" | "," => ',',
            "．" | "." => '.',
            "：" | ":" => ':',
            "·" | "-" | "一" => '-',
            "／" | "/" => '/',
            _ => return None,
        })
    };
    let mut out: Vec<Word> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let w = &words[i];
        let near = |a: &Word, b: &Word| b.left - a.right < (a.bottom - a.top) * 0.6;
        let next = words.get(i + 1);
        let glue = match out.last().filter(|a| digit(&a.text, true) && near(a, w)) {
            Some(_) if digit(&w.text, false) => Some((w.text.clone(), 1)),
            Some(_) if matches!(w.text.as_str(), "％" | "%") => Some(("%".into(), 1)),
            Some(_) => sign(&w.text)
                .zip(next.filter(|n| digit(&n.text, false) && near(w, n)))
                .map(|(c, n)| (format!("{c}{}", n.text), 2)),
            None => None,
        };
        match (glue, out.last_mut()) {
            (Some((text, n)), Some(a)) => {
                let last = &words[i + n - 1];
                a.text.push_str(&text);
                a.right = last.right;
                (a.top, a.bottom) = (a.top.min(last.top), a.bottom.max(last.bottom));
                i += n;
            }
            _ => {
                out.push(w.clone());
                i += 1;
            }
        }
    }
    out
}

/// Сводит слова кириллического и латинского движков: границы слов у них не всегда совпадают.
fn spots(cyrillic: Vec<Word>, latin: Vec<Word>) -> Vec<Spot> {
    let c = cyrillic.into_iter().map(|w| (true, w));
    let mut words: Vec<_> = c.chain(latin.into_iter().map(|w| (false, w))).collect();
    words.sort_by(|a, b| a.1.left.total_cmp(&b.1.left));
    let mut out: Vec<Spot> = Vec::new();
    for (ours, w) in words {
        let same = |s: &&mut Spot| {
            let other = if ours { &s.latin } else { &s.cyrillic };
            other.iter().any(|o| meets(o, &w))
        };
        if out.last_mut().filter(same).is_none() {
            out.push(Spot::default());
        }
        let s = out.last_mut().expect("just added");
        if ours { &mut s.cyrillic } else { &mut s.latin }.push(w);
    }
    for s in &mut out {
        s.fix();
        s.judge();
    }
    out
}

/// Иероглифы, идущие подряд; знаки препинания между ними не в счёт.
fn runs(words: &[Word]) -> Vec<std::ops::Range<usize>> {
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    for (i, w) in words.iter().enumerate() {
        if !letters(&w.text).any(is_east_asian) {
            continue;
        }
        match out.last_mut() {
            Some(r)
                if words[r.end..i].iter().all(|w| w.text.chars().all(is_cjk))
                    && w.left - words[i - 1].right < w.bottom - w.top =>
            {
                r.end = i + 1
            }
            _ => out.push(i..i + 1),
        }
    }
    out
}

/// Половинки знаков.
const PARTS: &str = "丨丶丿亅乚冫匚冂凵勹刂卩阝亻彳氵忄扌犭讠饣纟钅礻衤疒宀冖辶";

/// Сколько в словах настоящих иероглифов. Чёрточки и половинки знаков движок видит и там, где
/// написано «I» или «Г».
fn signs(words: &[Word]) -> usize {
    let all = words.iter().flat_map(|w| letters(&w.text));
    all.filter(|c| is_east_asian(*c) && !PARTS.contains(*c))
        .count()
}

/// Одинокий иероглиф вплотную к числу: «2025年», «38元», «第3».
fn unit(all: &[Word], i: usize) -> bool {
    let w = &all[i];
    let tall = w.bottom - w.top;
    // За ноль китайский движок принимает и русскую «о».
    let digits = |o: &Word| o.text != "0" && o.text.starts_with(|c: char| c.is_ascii_digit());
    let near = |a: &Word, b: &Word| b.left - a.right < tall * 0.8;
    let before = i.checked_sub(1).map(|i| &all[i]);
    // «一 25%» это минус, а не «один».
    w.text != "一"
        && signs(std::slice::from_ref(w)) == 1
        && (before.is_some_and(|b| digits(b) && near(b, w))
            || all.get(i + 1).is_some_and(|n| digits(n) && near(w, n)))
}

/// Частый ли это знак. В старых китайских кодировках такие стоят отдельно от редких, а из
/// значков и узоров движок складывает какие попало.
fn common(c: char) -> bool {
    let code = |page: u32| -> [u8; 2] {
        let (mut wide, mut out) = ([0u16; 2], [0u8; 2]);
        let wide = c.encode_utf16(&mut wide);
        unsafe { WideCharToMultiByte(page, 0, wide, Some(&mut out), None, None) };
        out
    };
    let ([a, b], [x, _]) = (code(936), code(950));
    !matches!(c as u32, 0x3400..=0x9fff)
        || (0xb0..=0xd7).contains(&a) && b >= 0xa1
        || (0xa4..=0xc6).contains(&x)
}

/// Сколько среди иероглифов редких.
fn rare(run: &[Word]) -> usize {
    run.iter()
        .flat_map(|w| letters(&w.text))
        .filter(|c| *c != '囗' && !PARTS.contains(*c) && !common(*c))
        .count()
}

/// Что увидели в одной строке.
struct Sight {
    row: Row,
    spots: Vec<Spot>,
    eastern: Vec<Word>,
}

impl Sight {
    fn over<'a>(&'a self, run: &'a [Word]) -> impl Iterator<Item = &'a Spot> {
        let hit = |s: &&Spot| run.iter().any(|w| s.has(w));
        self.spots.iter().filter(hit)
    }

    /// Несколько частых иероглифов подряд: случайно такое получается редко. `real` значит, что
    /// китайский текст на снимке точно есть, и тогда хватит двух.
    fn whole(&self, run: &[Word], real: bool) -> bool {
        let read = |s: &Spot| s.sure == Sure::Cyrillic;
        let all = signs(run);
        match all {
            0 | 1 => false,
            2 => real && !self.russian(),
            _ => rare(run) * 4 <= all && (!self.russian() || !self.over(run).any(read)),
        }
    }

    /// Русская строка, в которой иероглифы китайскому движку только почудились.
    fn russian(&self) -> bool {
        let all: usize = self.eastern.iter().map(|w| letters(&w.text).count()).sum();
        signs(&self.eastern) * 10 < all * 3 && self.spots.iter().any(|s| s.sure == Sure::Cyrillic)
    }

    /// Одиночный иероглиф настоящий, если на его месте другие движки не прочитали слова.
    fn lone(&self, run: &[Word]) -> bool {
        let digits = |w: &Word| w.text.chars().filter(char::is_ascii_digit).count() > 1;
        let word = |s: &Spot| s.long(3) || s.sure == Sure::Cyrillic || s.latin.iter().any(digits);
        rare(run) == 0 && !self.over(run).any(word)
    }
}

/// Собирает строки снимка из прочтений всех движков.
fn merge(all: &[(Kind, Vec<Line>)]) -> Vec<Line> {
    if let [(_, only)] = all {
        return only.clone();
    }
    // Английского языка в Windows может и не быть, а латиницу и числа читают все.
    if !all.is_empty() && !all.iter().any(|a| a.0 == Kind::Latin) {
        let plain = |w: &&Word| !w.text.chars().any(is_east_asian);
        let words = |l: &Line| Line::of(l.words.iter().filter(plain).cloned().collect());
        let latin = |(_, own): &(Kind, Vec<Line>)| {
            let own = own.iter().filter_map(words).collect();
            (Kind::Latin, own)
        };
        // Когда прочитали одинаково много, `best` берёт последнего, а китайский рвёт слова.
        let (zh, ru): (Vec<_>, Vec<_>) = all.iter().partition(|a| a.0 == Kind::Eastern);
        let more: Vec<_> = zh.into_iter().chain(ru).map(latin).collect();
        return merge(&[all, &more].concat());
    }
    let mut sights: Vec<Sight> = rows(all)
        .into_iter()
        .map(|row| Sight {
            spots: spots(
                best(&row, all, Kind::Cyrillic),
                best(&row, all, Kind::Latin),
            ),
            eastern: glued(best(&row, all, Kind::Eastern)),
            row,
        })
        .collect();
    // На китайском снимке почти все иероглифы стоят подряд, а на шуме они разбросаны.
    let (mut good, mut all_signs) = (0, 0);
    for s in &sights {
        for r in runs(&s.eastern) {
            // «2025年3月» это и по-китайски одиночные знаки: ни за, ни против.
            if r.len() == 1 && unit(&s.eastern, r.start) {
                continue;
            }
            let run = &s.eastern[r];
            let n = signs(run);
            all_signs += n;
            let whole = n > 1 && rare(run) * 4 <= n && !s.russian();
            good += if whole { n } else { 0 };
        }
    }
    let others: usize = sights.iter().flat_map(|s| &s.spots).map(Spot::size).sum();
    let real = (good > 2 || good * 3 > others) && good > 0 && good * 3 >= all_signs * 2;
    // На китайском снимке бывает и подпись в один иероглиф, на остальных это скорее значок.
    let mostly = real && good * 3 > others;
    // Чего на снимке больше, русского или латиницы: по этому решаем там, где не видно по словам.
    let spots = || sights.iter().flat_map(|s| &s.spots);
    // В переписке на двух языках короткий ответ «Саша: ОК» такой же русский, как и длинный.
    let count = |s: &Sight| -> usize {
        let own = s.spots.iter().filter(|p| p.sure == Sure::Cyrillic);
        own.flat_map(|p| &p.cyrillic)
            .map(|w| letters(&w.text).count())
            .sum()
    };
    let russian = sights.iter().filter(|s| count(s) > 7).count() > 1;
    // В латинском тексте на пёстром фоне русскому движку чудятся обрывки слов.
    if real || sum(spots(), Sure::Cyrillic) * 20 < sum(spots(), Sure::Latin) {
        for s in &mut sights {
            let own = s.spots.iter().filter(|p| p.sure == Sure::Cyrillic);
            let all = own
                .flat_map(|p| &p.cyrillic)
                .map(|w| letters(&w.text).count());
            let own = all.sum::<usize>();
            let han = signs(&s.eastern);
            if own < 5 && (!russian || han > 0 && own <= han * 2) {
                s.spots.iter_mut().for_each(Spot::forget);
            }
        }
    }
    // На испанской странице «Mañana» русский движок видит как «Мабапа», а латинский как «Mariana».
    let accent = |w: &Word| {
        w.text
            .contains(|c: char| c as u32 >= 0xc0 && c.is_alphabetic())
    };
    let spots = || sights.iter().flat_map(|s| &s.spots);
    let foreign = spots()
        .filter(|p| p.sure == Sure::Latin && p.latin.iter().any(accent))
        .count()
        > 1;
    if foreign && sum(spots(), Sure::Cyrillic) * 4 < sum(spots(), Sure::Latin) {
        for p in sights.iter_mut().flat_map(|s| &mut s.spots) {
            if p.sure == Sure::Cyrillic && pure_latin(&p.latin) {
                p.sure = Sure::Latin;
            }
        }
    }
    let usual = more(sights.iter().flat_map(|s| &s.spots), Sure::Either);
    let mut out = Vec::new();
    for s in sights {
        compose(&s, all, (real, mostly), usual, &mut out);
    }
    out
}

fn compose(
    s: &Sight,
    all: &[(Kind, Vec<Line>)],
    (real, mostly): (bool, bool),
    usual: Sure,
    out: &mut Vec<Line>,
) {
    let mut words: Vec<(Kind, Word)> = Vec::new();
    for r in runs(&s.eastern) {
        let unit = r.len() == 1 && unit(&s.eastern, r.start) && !s.russian();
        let run = &s.eastern[r];
        // Значок латинский движок обычно не видит, а на месте иероглифа читает что попало.
        let text = || {
            s.over(run)
                .any(|p| !p.latin.is_empty() && !pure_latin(&p.latin))
        };
        let lone = || (mostly || signs(&s.eastern) > 1 || text()) && s.lone(run);
        if s.whole(run, real) || real && (unit || lone()) {
            // Край чужого слова рядом с иероглифом читается как чёрточка: «[Anna刂：».
            let alone =
                |w: &&Word| signs(std::slice::from_ref(w)) > 0 || !s.spots.iter().any(|s| s.has(w));
            words.extend(run.iter().filter(alone).map(|w| (Kind::Eastern, w.clone())));
        }
    }
    let han = words.len();
    // Значок часто читается как буква, и видит её только один движок. Если он не тот, который
    // читает почти весь снимок, верим ему, только когда это точно слово.
    let main = |p: &Spot| match usual {
        Sure::Cyrillic => !p.cyrillic.is_empty(),
        _ => !p.latin.is_empty(),
    };
    let word = |p: &&Spot| pure_latin(&p.latin) || pure_cyrillic(&p.cyrillic);
    let clear: usize = s.spots.iter().filter(word).map(Spot::size).sum();
    let letters_all: usize = s.spots.iter().map(Spot::size).sum();
    let digit = |w: &Word| w.text.contains(|c: char| c.is_ascii_digit());
    // «E:\Backup\2026», «report_05.docx»: значок так не прочитать.
    let path = |w: &Word| {
        let all = w.text.chars().filter(|c| c.is_alphanumeric()).count();
        all > 4 && w.text.is_ascii() && w.text.contains(['\\', '/', '.', '_', '-', ':', '@'])
    };
    // Строка, которую увидел один китайский движок: «2560», «Knight», «2 КБ», «E:\Backup».
    let lone = || {
        let text: String = s.eastern.iter().map(|w| w.text.as_str()).collect();
        let long = text.chars().filter(|c| c.is_alphanumeric()).count() > 1;
        let plain = |w: &Word| numeric(w) || pure_latin(std::slice::from_ref(w));
        let good = s.eastern.iter().all(plain) || s.eastern.iter().any(path);
        text.is_ascii() && long && (good || digit(&s.eastern[0]))
            || real && s.eastern.iter().any(digit)
    };
    // Цена в отдельном столбце китайской таблицы: «¥1,799.00».
    let eastern = han > 0
        || real && clear < 2 && s.eastern.iter().any(numeric)
        || s.spots.is_empty() && lone();
    let size = |w: &Word| numeric(w) && w.text.len() > 2;
    let main = |p: &Spot| main(p) || p.cyrillic.iter().any(size) || p.latin.iter().any(path);
    if !eastern && !s.spots.iter().any(main) && (clear < 2 || clear * 4 < letters_all * 3) {
        return;
    }
    let most = more(s.spots.iter(), usual);
    let free = |words: &[(Kind, Word)], w: &Word| {
        let taken: f32 = words.iter().map(|o| covered(w, &o.1)).sum();
        taken <= 0.35
    };
    let ours = s.spots.iter().any(|s| s.sure == Sure::Cyrillic);
    let small = |w: &Word| w.text.starts_with(char::is_lowercase);
    let plain = s.spots.iter().filter(|p| p.latin.iter().any(small));
    let latin = sum(plain, Sure::Latin) > sum(s.spots.iter(), Sure::Cyrillic) * 3;
    for (i, spot) in s.spots.iter().enumerate() {
        let near = |s: &&Spot| s.sure != Sure::Either;
        let sure = match spot.sure {
            // Русским среди чужого текста бывает имя, а не слово с маленькой буквы: «росфд».
            Sure::Cyrillic if latin && spot.cyrillic.iter().all(small) && spot.plain() => {
                Sure::Latin
            }
            Sure::Either => {
                // Имя в скобках пишут так же, как канал перед ним, а не как само сообщение, а
                // большая буква посередине строки продолжает название: «Mi Max».
                let big = |w: &Word| w.text.starts_with(|c: char| c == '[' || c.is_uppercase());
                let before = i.checked_sub(1).map(|i| &s.spots[i]).filter(near);
                let name = spot.cyrillic.first().is_some_and(big);
                // Надпись большими буквами: «NOT AVAILABLE», где русский движок увидел «ГЧОТ».
                let caps = |p: &&Spot| p.caps();
                let latin = || s.spots.iter().filter(caps).any(|p| p.sure == Sure::Latin);
                let sign = spot.caps() && latin();
                match before.filter(|_| name) {
                    Some(b) => b.sure,
                    None if sign => Sure::Latin,
                    None => most,
                }
            }
            sure => sure,
        };
        for (k, mut w) in spot.choose(sure) {
            if let Some(t) = percent(&w, &s.eastern) {
                w.text = t;
            }
            let one = std::slice::from_ref(&w);
            let word =
                !w.text.contains(char::is_alphabetic) || pure_latin(one) || pure_cyrillic(one);
            if !eastern {
                // Чего в русской строке не прочитал русский движок, то у латинского каша из букв,
                // а одинокая буква это стрелка или значок.
                let one =
                    letters(&w.text).count() == 1 && !["I", "a", "A"].contains(&bare(&w.text));
                let alone = one && usual != Sure::Latin;
                let missed = k == Kind::Latin && spot.cyrillic.is_empty();
                if !missed || !alone && (!ours || word) {
                    words.push((k, w));
                }
                continue;
            }
            // Рядом с иероглифами чужим словам верим, а числа и знаки китайский движок читает
            // лучше: «67％», а не «6796». Чего он не увидел совсем, того там обычно и нет.
            let own = |e: &&Word| !words[..han].iter().any(|o| o.1 == **e);
            let same: Vec<&Word> = s
                .eastern
                .iter()
                .filter(own)
                .filter(|e| meets(e, &w))
                .collect();
            let key = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
            let digits: String = same.iter().map(|e| key(&e.text)).collect();
            let word =
                letters(&w.text).next().is_some() && word || k == Kind::Latin && name(&w.text);
            let plain = !w
                .text
                .contains(|c: char| c.is_alphabetic() || "*#".contains(c));
            // Из двух одинаковых чисел лучше то, где больше знаков: «¥249.00», а не «24900».
            let long: usize = same.iter().map(|e| e.text.chars().count()).sum();
            let number = plain
                && !digits.is_empty()
                && digits == key(&w.text)
                && w.text.chars().count() >= long;
            let seen = !same.is_empty() || letters(&w.text).count() > 2;
            // «Windows IO» на самом деле «Windows 10».
            let word = word && (digits.is_empty() || w.text.contains(|c| !"IlOoXx,.".contains(c)));
            if free(&words[..han], &w) && (word && seen || number) {
                words.push((k, w));
            }
        }
    }
    if eastern {
        for w in &s.eastern {
            if free(&words, w) && !letters(&w.text).any(is_east_asian) {
                words.push((Kind::Eastern, w.clone()));
            }
        }
    }
    words.sort_by(|a, b| a.1.left.total_cmp(&b.1.left));
    // Столбцы таблицы остаются порознь, если так их увидел хоть кто-то из тех, чьи это слова.
    let joined = |a: &(Kind, Word), b: &(Kind, Word)| {
        let tall = (a.1.bottom - a.1.top).max(b.1.bottom - b.1.top);
        let near = b.1.left - a.1.right < tall * 0.8;
        near || all.iter().zip(&s.row.seen).any(|(_, lines)| {
            let spans = |l: &Line| {
                l.left <= a.1.right
                    && l.right >= b.1.left
                    && l.right > a.1.right
                    && l.left < b.1.left
            };
            lines.iter().any(spans)
        })
    };
    let mut line: Vec<(Kind, Word)> = Vec::new();
    for w in words {
        if line.last().is_some_and(|a| !joined(a, &w)) {
            out.extend(Line::of(line.drain(..).map(|w| w.1).collect()));
        }
        line.push(w);
    }
    out.extend(Line::of(line.into_iter().map(|w| w.1).collect()));
}

/// Читает снимок каждым из установленных языков.
fn by_all(shot: &Shot, tag: Option<&str>) -> Result<Option<Vec<(Kind, Vec<Line>)>>> {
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
    // Языки не ждут друг друга.
    let k = shot.w as f32 / prepared.w as f32;
    let done: Vec<Result<Vec<Line>>> = std::thread::scope(|s| {
        let bmp = &bmp;
        let all: Vec<_> = tags
            .iter()
            .take(6)
            .map(|t| s.spawn(move || run(t, bmp, k)))
            .collect();
        let join = |h: std::thread::ScopedJoinHandle<'_, _>| h.join().expect("recognition");
        all.into_iter().map(join).collect()
    });
    let (mut results, mut error) = (Vec::new(), None);
    for (t, r) in tags.iter().zip(done) {
        match r {
            Ok(l) => results.push((kind(t), l)),
            Err(e) => error = Some(e),
        }
    }
    match error {
        Some(e) if results.is_empty() => Err(e),
        _ => Ok(Some(results)),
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

    /// Слова строки, по десять точек на знак; иероглиф вдвое шире и сам по себе слово.
    fn seen(text: &str, row: f32) -> Line {
        let (mut x, mut words): (f32, Vec<Word>) = (0.0, Vec::new());
        let mut open = false;
        for c in text.chars() {
            let wide = is_east_asian(c);
            let w = if wide { 20.0 } else { 10.0 };
            if c == ' ' {
                open = false;
            } else if open && !wide {
                let last = words.last_mut().unwrap();
                last.text.push(c);
                last.right = x + w - 1.0;
            } else {
                words.push(Word {
                    text: c.into(),
                    left: x,
                    right: x + w - 1.0,
                    top: row * 30.0,
                    bottom: row * 30.0 + 20.0,
                });
                open = !wide;
            }
            x += w;
        }
        Line::of(words).unwrap()
    }

    fn merged(zh: &[&str], ru: &[&str], en: &[&str]) -> Vec<String> {
        let page = |v: &[&str]| -> Vec<Line> {
            let rows = v.iter().enumerate().filter(|r| !r.1.trim().is_empty());
            rows.map(|(i, s)| seen(s, i as f32)).collect()
        };
        let all = [
            (Kind::Latin, page(en)),
            (Kind::Cyrillic, page(ru)),
            (Kind::Eastern, page(zh)),
        ];
        merge(&all).into_iter().map(|l| l.text).collect()
    }

    #[test]
    fn every_word_comes_from_the_engine_that_knows_it() {
        let r = |zh, ru, en| merged(&[zh], &[ru], &[en]).join("|");
        assert_eq!(r("你好世界", "1ж7", "'hr"), "你好世界");
        assert_eq!(
            r("npuBeT, Mup", "Привет, мир", "npuBeT, Mup"),
            "Привет, мир"
        );
        assert_eq!(
            r("Hello wor1d", "Hello world", "Hello world!"),
            "Hello world!"
        );
        assert_eq!(r("48 西", "4827", "4827"), "4827");
        assert_eq!(
            r("第3页共12页的内容", "%3", "%3      12"),
            "第 3 页共 12 页的内容"
        );
        assert_eq!(r("", "", ""), "");
        assert!(merge(&[]).is_empty());
    }

    #[test]
    fn chinese_keeps_its_numbers() {
        let zh = [
            "活动时间 2025年3月15日",
            "订单已经完成 5．2％。",
            "38元",
            "¥1，799．00",
            "我们用 Windows 10",
        ];
        let ru = [
            "2025#ЗЯ15В",
            "5.296",
            "3856",
            "У1,799.оо",
            "       Windows 10",
        ];
        let en = ["2025#3H15B", "5.2%o", "38jt", "", "       Windows IO"];
        assert_eq!(
            merged(&zh, &ru, &en),
            [
                "活动时间 2025 年 3 月 15 日",
                "订单已经完成 5.2% 。",
                "38 元",
                "¥1,799.00",
                "我们用 Windows 10"
            ]
        );
    }

    #[test]
    fn product_names_do_not_change_the_language() {
        let ru = [
            "Bluetooth не работает",
            "Файлы Word в папке",
            "Группа в Discord",
            "по т.е. км/ч",
            "Ключ API",
        ];
        let en = [
            "Bluetooth He pa6oTaeT",
            "OaUbl Word B nanKe",
            "rpynna B Discord",
            "no T.e. KM/u",
            "K.mou API",
        ];
        assert_eq!(merged(&[], &ru, &en), ru);
        // Английские сообщения среди русских и слова большими буквами.
        let ru = ["Я уже иду домой", "Тот: ок see уои soon", "ГЧОТ AVAILABLE"];
        let en = ["9 yxe VIAY AOMOV7", "Tom: 0k see you soon", "NOT AVAILABLE"];
        assert_eq!(
            merged(&[], &ru, &en),
            ["Я уже иду домой", "Tom: ok see you soon", "NOT AVAILABLE"]
        );
    }

    #[test]
    fn a_chat_line_stays_whole_after_the_name() {
        // Все движки прочитали имя отдельно от сообщения, а внизу есть ещё одна строка.
        let apart = |s: &str, row: f32, from: usize| {
            let l = seen(s, row);
            [&l.words[..from], &l.words[from..]].map(|w| Line::of(w.to_vec()).unwrap())
        };
        let page = |rest: &str| {
            let [name, words] = apart(&format!("Tom: {rest}"), 0.0, 1);
            vec![name, seen("next message", 1.0), words]
        };
        let all = [
            (Kind::Latin, page("ok see you there")),
            (Kind::Cyrillic, page("ok see you there")),
        ];
        let got: Vec<String> = merge(&all).into_iter().map(|l| l.text).collect();
        assert_eq!(got, ["Tom: ok see you there", "next message"]);
    }

    #[test]
    fn numbers_and_codes_keep_their_signs() {
        let ru = [
            "Total: зоо зоз",
            "Date л2.ОЗ.2026",
            "Code: АК-47",
            "УоиТиЬе video",
        ];
        let en = [
            "Total: 300 303",
            "Date 12.03.2026",
            "Code: AK-47",
            "YouTube video",
        ];
        assert_eq!(merged(&[], &ru, &en), en);
        // Процент, путь и номер поезда, которые прочитал один китайский движок.
        let zh = [
            "PeHTa 13，7％",
            "E:\\Backup\\2026",
            "Z6",
            "日志文件已经保存",
        ];
        let ru = ["Рента 13,796", "", "", ""];
        let en = ["PeHTa 13,796", "", "", ""];
        assert_eq!(
            merged(&zh, &ru, &en),
            ["Рента 13,7%", "E:\\Backup\\2026", "Z6", "日志文件已经保存"]
        );
    }

    #[test]
    fn rows_keep_the_order_of_the_page() {
        // Первую строку латинский и русский движки не увидели.
        let zh = ["离开用户的电脑", "OpenAI 今年发布", "延迟也更低了"];
        let en = ["", "OpenAI", ""];
        let got = merged(&zh, &en, &en);
        assert_eq!(got, ["离开用户的电脑", "OpenAI 今年发布", "延迟也更低了"]);
    }

    #[test]
    fn english_is_read_without_its_engine() {
        let page = |s| vec![seen(s, 0.0)];
        let all = [
            (Kind::Cyrillic, page("Settings 2024")),
            (Kind::Eastern, page("Se ttings 2024")),
        ];
        assert_eq!(merge(&all)[0].text, "Settings 2024");
    }

    #[test]
    fn a_portrait_does_not_mix_two_rows() {
        let at = |s: &str, left: f32, top: f32, h: f32| Word {
            text: s.into(),
            left,
            right: left + 9.0 * s.len() as f32,
            top,
            bottom: top + h,
        };
        let name = Line::of(vec![at("O", 0.0, 0.0, 40.0), at("Bob", 50.0, 2.0, 14.0)]);
        let words = Line::of(vec![
            at("yes", 50.0, 24.0, 14.0),
            at("sure", 90.0, 24.0, 14.0),
        ]);
        let own = vec![name.unwrap(), words.unwrap()];
        let all = [(Kind::Latin, own.clone()), (Kind::Cyrillic, own)];
        let got: Vec<String> = merge(&all).into_iter().map(|l| l.text).collect();
        assert_eq!(got, ["O Bob", "yes sure"]);
    }

    #[test]
    fn every_row_gets_its_own_language() {
        let words = |list: &[(&str, f32, f32)], row: f32| {
            let w = list.iter().map(|(t, l, r)| Word {
                text: t.to_string(),
                left: *l,
                right: *r,
                top: row * 30.0,
                bottom: row * 30.0 + 20.0,
            });
            Line::of(w.collect()).unwrap()
        };
        let head = |row| [("[Party]", 0.0, 60.0), ("[Anna]:", 65.0, 120.0)].map(|w| (w, row));
        let row = |rest: &[(&str, f32, f32)], n: f32| {
            let mut v: Vec<_> = head(n).iter().map(|h| h.0).collect();
            v.extend(rest);
            words(&v, n)
        };
        let latin = vec![
            row(&[("Hola", 125.0, 160.0), ("amigos", 165.0, 210.0)], 0.0),
            row(&[("npuBeT", 125.0, 180.0), ("Bcem", 185.0, 220.0)], 1.0),
            row(&[("1XIlJ", 125.0, 200.0)], 2.0),
        ];
        let cyrillic = vec![
            words(&[("Но1а", 125.0, 160.0), ("amigos", 165.0, 210.0)], 0.0),
            words(&[("привет", 125.0, 180.0), ("всем", 185.0, 220.0)], 1.0),
            words(&[("1Х", 125.0, 200.0)], 2.0),
        ];
        let han = vec![
            words(&[("Hola", 125.0, 160.0), ("amigos", 165.0, 210.0)], 0.0),
            words(&[("npuBeT", 125.0, 180.0)], 1.0),
            words(
                &[
                    ("凶", 70.0, 90.0),
                    ("我", 125.0, 145.0),
                    ("在", 150.0, 170.0),
                    ("等", 175.0, 195.0),
                ],
                2.0,
            ),
        ];
        let got = merge(&[
            (Kind::Latin, latin),
            (Kind::Cyrillic, cyrillic),
            (Kind::Eastern, han),
        ]);
        let got: Vec<&str> = got.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            got,
            [
                "[Party] [Anna]: Hola amigos",
                "[Party] [Anna]: привет всем",
                "[Party] [Anna]: 我在等"
            ]
        );
        assert!(misread("Продам хороший меч", "Продам хороший меч!"));
        assert!(misread("Puedo ayudar", "Puedo ayudor") && misread("I'm here", "I’m here"));
        for (a, b) in [
            (
                "Puedo ir a la torre con ustedes ahora",
                "No puedo ir a la torre con ustedes ahora",
            ),
            (
                "I can help you with the quest",
                "I can't help you with the quest",
            ),
            ("Меч за 25 золота", "Меч за 26 золота"),
            ("我在城门口等大家", "我在城门外等大家"),
            ("yes", "yet"),
        ] {
            assert!(!misread(a, b), "{a}");
        }
        assert!(merge(&[(Kind::Latin, vec![])]).is_empty());
        // Короткий ответ после длинного имени и украинская «і» глазами русского движка.
        let latin = vec![
            row(&[("Aa", 125.0, 145.0)], 0.0),
            words(&[("npuBiT", 0.0, 60.0), ("yciM", 65.0, 100.0)], 1.0),
        ];
        let cyrillic = vec![
            words(&[("[Аппа]:", 65.0, 120.0), ("да", 125.0, 145.0)], 0.0),
            words(&[("Привiт", 0.0, 60.0), ("усiм", 65.0, 100.0)], 1.0),
        ];
        let han = vec![words(&[("凶", 70.0, 90.0), ("Aa", 125.0, 145.0)], 0.0)];
        let got = merge(&[
            (Kind::Latin, latin),
            (Kind::Cyrillic, cyrillic),
            (Kind::Eastern, han),
        ]);
        let got: Vec<&str> = got.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(got, ["[Party] [Anna]: да", "Привiт усiм"]);
        assert_eq!(
            numbers("Boss 4:35, 25 gold (10%) in 1а"),
            ["4:35", "25", "10"]
        );
        assert_eq!(odd("Perfecto, nos vemos en la puerta"), 0);
        assert_eq!(odd("Perfecto, nos vemos еп 1а риег*а"), 3);
        assert_eq!(odd("Продаю меч за 25 золота, пишите!"), 0);
        // Имя без скобок читает свой движок.
        let time = ("[18:30]", 0.0, 50.0);
        let latin = vec![words(
            &[time, ("AHHa:", 55.0, 100.0), ("npuBeT", 105.0, 160.0)],
            0.0,
        )];
        let whole = [time, ("Анна:", 55.0, 100.0), ("привет", 105.0, 160.0)];
        let got = merge(&[
            (Kind::Latin, latin),
            (Kind::Cyrillic, vec![words(&whole, 0.0)]),
        ]);
        assert_eq!(got[0].text, "[18:30] Анна: привет");
        // Первый движок разделил строку, второй прочитал целиком: повторов быть не должно.
        let latin = vec![
            words(&[("npuBeT", 0.0, 60.0)], 0.0),
            words(&[("Bcem", 200.0, 260.0)], 0.0),
        ];
        let whole = [("Привет", 0.0, 60.0), ("Всем", 200.0, 260.0)];
        let got = merge(&[
            (Kind::Latin, latin),
            (Kind::Cyrillic, vec![words(&whole, 0.0)]),
        ]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].text, "Привет Всем");
        assert!(same_text(
            "I'll be there in ten minutes",
            "Ill be tnere in ten minutes!"
        ));
        assert!(
            !same_text("I can help", "I can't help")
                && !same_text("Hello there Anna", "Goodbye my friend")
        );
    }

    fn line(text: &str, left: f32, right: f32, row: f32) -> Line {
        Line {
            text: text.into(),
            left,
            right,
            top: row * 30.0,
            bottom: row * 30.0 + 20.0,
            first: text.split(' ').next().unwrap_or("").chars().count() as f32 * 10.0,
            words: Vec::new(),
            item: false,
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

    /// Как `line`, но с высотой букв, как их видит распознавание.
    fn real(text: &str, left: f32, right: f32, base: f32, em: f32) -> Line {
        let (up, down) = reach(text);
        Line {
            top: base - up * em,
            bottom: base + down * em,
            first: text.split(' ').next().unwrap_or("").chars().count() as f32 * em * 0.52,
            item: opens_item(
                text.split(' ').next().unwrap(),
                text.split(' ').nth(1).unwrap_or(""),
            ),
            ..line(text, left, right, 0.0)
        }
    }

    #[test]
    fn spacing_tells_lists_from_paragraphs() {
        // Последняя строка без высоких букв и хвостов.
        let l = [
            real(
                "Delivery is free for orders over fifty",
                46.0,
                447.0,
                180.0,
                20.0,
            ),
            real("euros.", 46.0, 98.0, 208.0, 20.0),
        ];
        assert_eq!(paragraphs(&l).len(), 1);
        // Задания стоят реже строк абзаца, а хвостов у букв нет.
        let l = [
            real(
                "Find the lost sword in the old mine",
                10.0,
                240.0,
                20.0,
                15.0,
            ),
            real("Talk to the blacksmith about it", 10.0, 214.0, 47.0, 15.0),
            real("Defeat the bandits at the mill", 10.0, 206.0, 74.0, 15.0),
            real("Return to the elder for a reward", 10.0, 220.0, 101.0, 15.0),
        ];
        assert_eq!(paragraphs(&l).len(), 4);
        // Маркер стоит левее текста, но это не выравнивание по середине.
        let l = [
            real(
                "• Fixed a crash that happened when the window",
                20.5,
                351.0,
                20.0,
                16.0,
            ),
            real(
                "was closed while a recording was still active",
                40.0,
                342.0,
                42.0,
                16.0,
            ),
            real(
                "• Added a button that hides every open note at once",
                20.5,
                376.0,
                64.0,
                16.0,
            ),
            real("and shows them again later on", 40.0, 250.0, 86.0, 16.0),
        ];
        assert_eq!(paragraphs(&l).len(), 2);
        // Шаги с номерами и сообщения из разных каналов игры.
        let l = [
            real(
                "1. Download the installer from our website",
                40.0,
                330.0,
                20.0,
                14.0,
            ),
            real("2. Run it and wait", 40.0, 170.0, 41.0, 14.0),
        ];
        assert_eq!(paragraphs(&l).len(), 2);
        let l = [
            real(
                "[1. General] [Anna]: looking for two more players",
                12.0,
                380.0,
                20.0,
                14.0,
            ),
            real("[1. General] [Bob]: me", 12.0, 160.0, 38.0, 14.0),
        ];
        assert_eq!(paragraphs(&l).len(), 2);
        // Перенос перед тире предложения не кончает.
        assert!(!opens_item("—", "it") && opens_item("—", "Yes") && opens_item("•", "it"));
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
    fn chinese_paragraphs_and_menus() {
        let rows = |v: &[&str]| {
            let l = v.iter().enumerate();
            paragraphs(&l.map(|(i, s)| seen(s, i as f32)).collect::<Vec<_>>())
        };
        let narrow = [
            "请在三个工作日内完成",
            "付款否则订单会被系统",
            "自动取消不再保留",
        ];
        assert_eq!(rows(&narrow).len(), 1);
        assert_eq!(rows(&["蓝牙和其他设备", "退出", "语言"]).len(), 3);
        // Название в целую строку не рвёт фразу, а чужое сообщение начинает новую.
        let long = [
            "如果电脑上还没有安装请先下载",
            "Microsoft Visual Studio Code",
            "然后重新启动电脑再打开项目",
        ];
        assert_eq!(rows(&long).len(), 1);
        let chat = [
            "я уже бегу подождите минуту там",
            "我在桥的另一边等你们大家一起",
        ];
        assert_eq!(rows(&chat).len(), 2);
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
