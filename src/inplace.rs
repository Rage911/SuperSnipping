//! Перевод прямо на снимке: стирает исходный текст и пишет на его месте перевод.
//! Про окна и настройки здесь ничего не известно, поэтому подойдёт и для живого перевода.

use crate::draw::{Canvas, Color, colorref, make_font};
use crate::local::heading;
use crate::ocr::{Block, Line, Word, blocks, is_cjk, opens_item, together};
use crate::shot::Shot;
use crate::util::{inflate, intersect, rect, rh, rw, union};
use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Foundation::{RECT, SIZE};
use windows::Win32::Graphics::Gdi::*;
use windows::core::Result;

/// Шрифт перевода. Знаки, которых в нём нет, Windows сама берёт из подходящих шрифтов.
const FACE: &str = "Segoe UI";
/// Мельче этого текст уже не прочитать.
const LEAST: i32 = 8;

// ---- Что переводить ----

/// Собирает абзацы для перевода на месте. Пункты меню и кнопки, прочитанные одной строкой,
/// разделяются, а значки и маркеры списков остаются на снимке как есть.
pub fn find(lines: &[Line], s: &Shot) -> Vec<Block> {
    gather(lines, |l| tone(s, l), |a, b| unread(s, a, b))
}

/// `tone` это цвет букв строки: рядом с сообщением игрока бывает системное, и отличается оно
/// только цветом. `unread` говорит, что между словами не пусто, а непрочитанный текст.
fn gather(
    lines: &[Line],
    tone: impl Fn(&Line) -> Rgb,
    unread: impl Fn(&Word, &Word) -> bool,
) -> Vec<Block> {
    let mut parts: Vec<Line> = lines.iter().flat_map(|l| split(l, &unread)).collect();
    parts.sort_by(|a, b| a.top.total_cmp(&b.top));
    let mut columns: Vec<Vec<Line>> = Vec::new();
    for l in parts {
        let far = |a: &Line| (a.left - l.left).abs();
        let best = columns
            .iter_mut()
            .filter(|c| c.last().is_some_and(|a| together(a, &l)))
            .min_by(|a, b| far(&a[a.len() - 1]).total_cmp(&far(&b[b.len() - 1])));
        match best {
            Some(c) => c.push(l),
            None => columns.push(vec![l]),
        }
    }
    let mut out = Vec::new();
    for c in &columns {
        let mut start = 0;
        for i in 1..=c.len() {
            // Строка с маленькой буквы продолжает предложение, даже если это цветная ссылка.
            let new = c.get(i).is_none_or(|l| {
                let small = l.text.chars().next().is_some_and(char::is_lowercase);
                !small && distance(tone(&c[i - 1]), tone(l)) > 75
            });
            if new {
                out.extend(blocks(&c[start..i]).into_iter().filter_map(behead));
                start = i;
            }
        }
    }
    out
}

/// Убирает из абзаца начало вида «[Канал] [Имя]:». Его не переводят, поэтому на снимке оно
/// остаётся нетронутым, вместе со своими цветами и точным написанием имени.
fn behead(mut b: Block) -> Option<Block> {
    let Some((head, words)) = heading(&b.text) else {
        return Some(b);
    };
    let first = &b.lines[0];
    let mut starts = (1..=first.words.len()).map(|n| Line::of(first.words[..n].to_vec()));
    let Some(whole) = starts.find_map(|l| l.filter(|l| l.text == head)) else {
        return Some(b);
    };
    let n = whole.words.len();
    b.text = words.to_string();
    b.head = Some(whole);
    match Line::of(first.words[n..].to_vec()) {
        Some(l) => b.lines[0] = l,
        // Сообщение началось со следующей строки.
        None => {
            b.lines.remove(0);
        }
    }
    (!b.lines.is_empty()).then_some(b)
}

/// Цвет букв строки: самое непохожее на то, что вокруг неё.
pub fn tone(s: &Shot, l: &Line) -> Rgb {
    let all = rect(0, 0, s.w, s.h);
    let Some(r) = hole(l, 0.0, &all) else {
        return [0; 3];
    };
    let out = intersect(&inflate(&r, 2), &all).unwrap_or(r);
    let mean = |v: &[Rgb]| {
        let sum = |k: usize| v.iter().map(|c| c[k] as usize).sum::<usize>();
        [0, 1, 2].map(|k| (sum(k) / v.len().max(1)) as u8)
    };
    let (mut ring, mut ink) = (Vec::new(), Vec::new());
    for y in out.top..out.bottom {
        for x in out.left..out.right {
            let inside = x >= r.left && x < r.right && y >= r.top && y < r.bottom;
            if inside { &mut ink } else { &mut ring }.push(pixel(s, x, y));
        }
    }
    let back = mean(&ring);
    ink.sort_unstable_by_key(|c| -distance(*c, back));
    ink.truncate((ink.len() / 20).max(1));
    mean(&ink)
}

/// Есть ли между словами непрочитанные иероглифы. Движок пропускает их поодиночке, и без этой
/// проверки фраза распалась бы на куски, у которых по отдельности нет смысла.
fn unread(s: &Shot, a: &Word, b: &Word) -> bool {
    let near = |w: &Word| w.text.chars().any(is_cjk);
    let em = (a.bottom - a.top).max(b.bottom - b.top);
    let gap = RECT {
        left: a.right.ceil() as i32,
        top: a.top.min(b.top) as i32,
        right: b.left as i32,
        bottom: a.bottom.max(b.bottom).ceil() as i32,
    };
    let Some(r) = intersect(&gap, &rect(0, 0, s.w, s.h)) else {
        return false;
    };
    if !(near(a) || near(b)) || rw(&r) as f32 > em * 5.0 {
        return false;
    }
    let all = (r.top..r.bottom).flat_map(|y| (r.left..r.right).map(move |x| (x, y)));
    let Some(back) = usual(all.map(|(x, y)| pixel(s, x, y))) else {
        return false;
    };
    // Самая широкая пустая полоса: между пунктами меню она есть, а между иероглифами нет.
    let (mut blank, mut most, mut inked) = (0, 0, 0);
    for x in r.left..r.right {
        let ink = (r.top..r.bottom).any(|y| distance(pixel(s, x, y), back) > 90);
        blank = if ink { 0 } else { blank + 1 };
        most = most.max(blank);
        inked += ink as i32;
    }
    inked as f32 > em * 0.5 && (most as f32) < em * 0.7
}

/// Делит строку там, где между словами слишком широко, и убирает по краям то, что не текст.
fn split(l: &Line, unread: &impl Fn(&Word, &Word) -> bool) -> Vec<Line> {
    let em = l.em();
    let mut out = Vec::new();
    let mut parts: Vec<Vec<Word>> = Vec::new();
    for w in &l.words {
        match parts.last_mut() {
            Some(p)
                if p.last()
                    .is_some_and(|a| w.left - a.right <= em || unread(a, w)) =>
            {
                p.push(w.clone())
            }
            _ => parts.push(vec![w.clone()]),
        }
    }
    // Маркер списка мог оказаться далеко от своего текста.
    let mut marked = false;
    for p in parts {
        let mark = matches!(&p[..], [w] if opens_item(&w.text, ""));
        out.extend(trim(p, em).map(|mut l| {
            l.item |= marked;
            l
        }));
        marked = mark;
    }
    out
}

fn trim(mut words: Vec<Word>, em: f32) -> Option<Line> {
    let sign = |w: &Word| !w.text.chars().any(char::is_alphanumeric);
    let letter = |w: &Word| {
        let mut c = w.text.chars();
        let one = c.next().filter(|_| c.next().is_none());
        one.is_some_and(|c| c.is_alphabetic() && !is_cjk(c))
    };
    // Значок рядом с текстом обычно читается как одна буква, но стоит заметно дальше, чем
    // остальные слова друг от друга.
    let far = |gap: f32, rest: &[Word]| {
        let mut gaps: Vec<f32> = rest.windows(2).map(|w| w[1].left - w[0].right).collect();
        gaps.sort_by(f32::total_cmp);
        // Среди остальных промежутков может быть ещё один значок, поэтому берём меньший средний.
        let usual = gaps.get(gaps.len().saturating_sub(1) / 2);
        gap > (usual.unwrap_or(&0.0) * 1.5).max(em * if rest.len() > 1 { 0.5 } else { 0.7 })
    };
    let mut item = false;
    while let [a, b, ..] = &words[..] {
        let opens = a.text.starts_with([
            '"', '\'', '«', '“', '„', '‘', '(', '[', '{', '¿', '¡', '#', '@', '（', '《', '〈',
            '【', '「', '『', '〔', '［',
        ]);
        let dash = a.text.starts_with(['-', '–', '—', '*', '·']) && !opens_item(&a.text, &b.text);
        if (sign(a) && !opens && !dash) || (letter(a) && far(b.left - a.right, &words[1..])) {
            words.remove(0);
            item = true;
        } else {
            break;
        }
    }
    while let [rest @ .., b] = &words[..]
        && let Some(a) = rest.last()
    {
        if (sign(b) || letter(b)) && far(b.left - a.right, rest) {
            words.pop();
        } else {
            break;
        }
    }
    Line::of(words).map(|mut l| {
        l.item |= item;
        l
    })
}

// ---- Шрифт ----

/// Меряет и пишет текст. Шрифты живут вместе с холстом.
struct Pen {
    fonts: RefCell<HashMap<(i32, bool), HFONT>>,
    canvas: Canvas,
}

impl Pen {
    fn new(w: i32, h: i32) -> Result<Pen> {
        Ok(Pen {
            fonts: RefCell::default(),
            canvas: Canvas::new(w, h)?,
        })
    }

    fn with<R>(&self, size: i32, bold: bool, f: impl FnOnce(HDC) -> R) -> R {
        let font = *self
            .fonts
            .borrow_mut()
            .entry((size, bold))
            .or_insert_with(|| make_font(FACE, size, if bold { 700 } else { 400 }));
        unsafe {
            let old = SelectObject(self.canvas.dc, font.into());
            let r = f(self.canvas.dc);
            SelectObject(self.canvas.dc, old);
            r
        }
    }

    fn width(&self, s: &str, size: i32, bold: bool) -> i32 {
        let t: Vec<u16> = s.encode_utf16().collect();
        let mut out = SIZE::default();
        self.with(size, bold, |dc| unsafe {
            let _ = GetTextExtentPoint32W(dc, &t, &mut out);
        });
        out.cx
    }

    /// Пишет строку; `y` это линия, на которой стоят буквы.
    fn write(&self, s: &str, (x, y): (i32, i32), size: i32, bold: bool, ink: Color) {
        let t: Vec<u16> = s.encode_utf16().collect();
        self.with(size, bold, |dc| unsafe {
            SetTextColor(dc, colorref(ink));
            let old = SetTextAlign(dc, TA_BASELINE | TA_LEFT);
            let _ = TextOutW(dc, x, y, &t);
            SetTextAlign(dc, TEXT_ALIGN_OPTIONS(old));
        });
    }

    /// Сколько краски уходит на строку: по этому жирный текст отличается от обычного.
    fn weight(&self, s: &str, size: i32, bold: bool) -> f32 {
        let (w, h) = (self.width(s, size, bold) + size, size * 2);
        let Ok(mut to) = Canvas::new(w, h) else {
            return 0.0;
        };
        to.pixels_mut().fill(0);
        let t: Vec<u16> = s.encode_utf16().collect();
        self.with(size, bold, |dc| unsafe {
            let font = GetCurrentObject(dc, OBJ_FONT);
            let old = SelectObject(to.dc, font);
            SetTextColor(to.dc, colorref(0xffffff));
            let _ = TextOutW(to.dc, size / 2, size / 4, &t);
            SelectObject(to.dc, old);
        });
        let sum = |p: &[u8]| p[0] as u32 + p[1] as u32 + p[2] as u32;
        to.pixels().chunks_exact(4).map(sum).sum::<u32>() as f32 / 765.0
    }
}

impl Drop for Pen {
    fn drop(&mut self) {
        for f in self.fonts.borrow().values() {
            unsafe {
                let _ = DeleteObject((*f).into());
            }
        }
    }
}

// ---- Фон ----

pub type Rgb = [u8; 3];

pub fn pixel(s: &Shot, x: i32, y: i32) -> Rgb {
    let i = ((y * s.w + x) * 4) as usize;
    [s.px[i], s.px[i + 1], s.px[i + 2]]
}

fn put(s: &mut Shot, x: i32, y: i32, c: Rgb) {
    let i = ((y * s.w + x) * 4) as usize;
    s.px[i..i + 3].copy_from_slice(&c);
}

fn close(a: Rgb, b: Rgb, by: u8) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= by)
}

pub fn distance(a: Rgb, b: Rgb) -> i32 {
    a.iter().zip(b).map(|(x, y)| x.abs_diff(y) as i32).sum()
}

fn light(c: Rgb) -> i32 {
    (c[0] as i32 * 11 + c[1] as i32 * 59 + c[2] as i32 * 30) / 100
}

/// Прямоугольник строки вместе с краями букв, по которым распознавание проходит впритык.
fn hole(l: &Line, pad: f32, all: &RECT) -> Option<RECT> {
    let r = RECT {
        left: (l.left - pad).floor() as i32,
        top: (l.top - pad).floor() as i32,
        right: (l.right + pad).ceil() as i32,
        bottom: (l.bottom + pad).ceil() as i32,
    };
    intersect(&r, all)
}

/// Не даёт дыре задеть текст, который остаётся на снимке: в тесном чате строки почти касаются.
/// Свои буквы `tight` дыра закрывает в любом случае.
fn spare(mut r: RECT, tight: &RECT, keep: &[RECT]) -> RECT {
    for k in keep {
        if intersect(&r, k).is_none() {
            continue;
        }
        let (mid, half) = ((k.top + k.bottom) / 2, rh(tight) / 2);
        if mid < tight.top + half / 2 {
            r.top = r.top.max(k.bottom).min(tight.top);
        } else if mid > tight.bottom - half / 2 {
            r.bottom = r.bottom.min(k.top).max(tight.bottom);
        } else if k.left < tight.left {
            r.left = r.left.max(k.right).min(tight.left);
        } else {
            r.right = r.right.min(k.left).max(tight.right);
        }
    }
    r
}

/// Цвет вокруг прямоугольника, если он там один.
fn flat(s: &Shot, r: &RECT) -> Option<Rgb> {
    let out = intersect(&inflate(r, 2), &rect(0, 0, s.w, s.h))?;
    let mut ring = Vec::new();
    for y in out.top..out.bottom {
        for x in out.left..out.right {
            if !(x >= r.left && x < r.right && y >= r.top && y < r.bottom) {
                ring.push(pixel(s, x, y));
            }
        }
    }
    let most = usual(ring.iter().copied())?;
    let same = ring.iter().filter(|c| close(**c, most, 6)).count();
    (same * 10 >= ring.len() * 7).then_some(most)
}

/// Самый частый цвет.
fn usual(all: impl Iterator<Item = Rgb>) -> Option<Rgb> {
    let mut count: HashMap<Rgb, usize> = HashMap::new();
    for c in all {
        *count.entry(c).or_default() += 1;
    }
    let most = count.into_iter().max_by_key(|(c, n)| (*n, *c));
    most.map(|m| m.0)
}

/// Закрашивает дыры плавным продолжением того, что вокруг: картинка сжимается, пока дыры не
/// исчезнут, а потом они заполняются из сжатых копий. `text` это все стёртые места: чужие буквы
/// рядом с дырой тоже не фон.
fn mend(s: &mut Shot, area: &RECT, holes: &[RECT], text: &[RECT], passes: usize) {
    struct Level {
        w: usize,
        h: usize,
        /// Три цвета и доля известного.
        px: Vec<[f32; 4]>,
    }
    let (w, h) = (rw(area) as usize, rh(area) as usize);
    let mut px = vec![[0.0f32; 4]; w * h];
    for (i, p) in px.iter_mut().enumerate() {
        let c = pixel(s, area.left + (i % w) as i32, area.top + (i / w) as i32);
        *p = [c[0] as f32, c[1] as f32, c[2] as f32, 1.0];
    }
    for r in holes.iter().chain(text).filter_map(|r| intersect(r, area)) {
        for y in (r.top - area.top) as usize..(r.bottom - area.top) as usize {
            let row = y * w + (r.left - area.left) as usize;
            px[row..row + rw(&r) as usize].fill([0.0; 4]);
        }
    }
    let mut levels = vec![Level { w, h, px }];
    while let Some(l) = levels.last()
        && (l.w > 1 || l.h > 1)
    {
        let (w, h) = (l.w.div_ceil(2), l.h.div_ceil(2));
        let mut px = vec![[0.0f32; 4]; w * h];
        for y in 0..l.h {
            for x in 0..l.w {
                let (c, to) = (l.px[y * l.w + x], &mut px[y / 2 * w + x / 2]);
                for k in 0..3 {
                    to[k] += c[k] * c[3];
                }
                to[3] += c[3];
            }
        }
        for c in &mut px {
            if c[3] > 0.0 {
                for k in 0..3 {
                    c[k] /= c[3];
                }
                c[3] = c[3].min(1.0);
            }
        }
        levels.push(Level { w, h, px });
    }
    if let Some(l) = levels.last_mut()
        && l.px[0][3] == 0.0
    {
        // Букв вокруг столько, что фона не осталось. Самый частый из грубых оттенков всё равно фон.
        let all = holes.iter().filter_map(|r| intersect(r, area));
        let all = all.flat_map(|r| (r.top..r.bottom).map(move |y| (r, y)));
        let all = all.flat_map(|(r, y)| (r.left..r.right).map(move |x| (x, y)));
        let c = usual(all.map(|(x, y)| pixel(s, x, y).map(|v| v & 0xf0 | 8)));
        let c = c.unwrap_or_default();
        l.px[0] = [c[0] as f32, c[1] as f32, c[2] as f32, 1.0];
    }
    for i in (1..levels.len()).rev() {
        let (fine, rough) = levels.split_at_mut(i);
        let (fine, rough) = (&mut fine[i - 1], &rough[0]);
        for y in 0..fine.h {
            for x in 0..fine.w {
                let c = &mut fine.px[y * fine.w + x];
                if c[3] >= 1.0 {
                    continue;
                }
                // Берём четыре ближние точки: иначе были бы видны квадраты.
                let side = |v: usize, n: usize| {
                    let near = (v / 2).min(n - 1);
                    let next = if v % 2 == 0 {
                        near.saturating_sub(1)
                    } else {
                        (near + 1).min(n - 1)
                    };
                    (near, next)
                };
                let ((x0, x1), (y0, y1)) = (side(x, rough.w), side(y, rough.h));
                for k in 0..3 {
                    let p = |x: usize, y: usize| rough.px[y * rough.w + x][k];
                    let v =
                        (p(x0, y0) * 9.0 + p(x1, y0) * 3.0 + p(x0, y1) * 3.0 + p(x1, y1)) / 16.0;
                    c[k] = c[k] * c[3] + v * (1.0 - c[3]);
                }
                c[3] = 1.0;
            }
        }
    }
    // Сглаживаем переход: внутри дыры цвет должен меняться так же ровно, как вокруг неё.
    let px = &mut levels[0].px;
    let holes: Vec<RECT> = holes.iter().filter_map(|r| intersect(r, area)).collect();
    for _ in 0..passes {
        for r in &holes {
            for y in (r.top - area.top) as usize..(r.bottom - area.top) as usize {
                for x in (r.left - area.left) as usize..(r.right - area.left) as usize {
                    let i = y * w + x;
                    let near = [
                        px[if x > 0 { i - 1 } else { i }],
                        px[if x + 1 < w { i + 1 } else { i }],
                        px[if y > 0 { i - w } else { i }],
                        px[if y + 1 < h { i + w } else { i }],
                    ];
                    for k in 0..3 {
                        let mean = near.iter().map(|c| c[k]).sum::<f32>() / 4.0;
                        px[i][k] += (mean - px[i][k]) * 1.6;
                    }
                }
            }
        }
    }
    for r in &holes {
        for y in r.top..r.bottom {
            for x in r.left..r.right {
                let c = px[(y - area.top) as usize * w + (x - area.left) as usize];
                put(s, x, y, [c[0], c[1], c[2]].map(|v| (v + 0.5) as u8));
            }
        }
    }
}

// ---- Как был написан оригинал ----

struct Look {
    /// Кегль в точках.
    size: f32,
    bold: bool,
    ink: Rgb,
    /// Одноцветный фон: на нём видно, сколько вокруг свободного места.
    back: Option<Rgb>,
    /// Где стоят буквы первой строки и сколько от строки до строки.
    base: f32,
    pitch: f32,
    /// Стёртое место и края самих букв.
    own: RECT,
    left: f32,
    right: f32,
    /// На сколько первая строка начинается правее остальных: перед ней осталось имя.
    indent: f32,
    /// Каким был бы кегль у обычного и у жирного текста.
    sizes: [f32; 2],
    /// Насколько текст похож на жирный: больше нуля значит, что похож.
    heavy: f32,
}

/// Цвет букв: самое непохожее на фон из того, что было на их месте.
fn ink(orig: &Shot, clean: &Shot, holes: &[RECT]) -> Option<Rgb> {
    let mut far: Vec<(i32, Rgb, bool)> = Vec::new();
    for r in holes {
        for y in r.top..r.bottom {
            for x in r.left..r.right {
                let (a, b) = (pixel(orig, x, y), pixel(clean, x, y));
                let d = distance(a, b);
                if d > 24 {
                    far.push((d, a, light(a) > light(b)));
                }
            }
        }
    }
    far.sort_unstable_by_key(|f| -f.0);
    // Слабые отличия это неровный фон. У светлых букв в играх и субтитрах есть тёмная обводка,
    // и её бывает больше, чем самих букв, а светлой обводки у тёмных букв почти не бывает.
    let strong = far.get(far.len() / 50)?.0 * 3 / 5;
    let count = |up: bool| {
        let side = far.iter().take_while(|f| f.0 >= strong);
        side.filter(|f| f.2 == up).count()
    };
    let up = count(true) * 3 > count(false);
    far.retain(|f| f.2 == up);
    // Одна-две случайные точки не должны решать за всех.
    let top = far.get(far.len() / 50)?.0;
    let (mut sum, mut n) = ([0u32; 3], 0);
    for (_, c, _) in far.iter().take_while(|f| f.0 * 100 >= top * 88) {
        for k in 0..3 {
            sum[k] += c[k] as u32;
        }
        n += 1;
    }
    (n > 0).then(|| sum.map(|v| (v / n) as u8))
}

fn color(c: Rgb) -> Color {
    (c[2] as u32) << 16 | (c[1] as u32) << 8 | c[0] as u32
}

fn median(mut v: Vec<f32>) -> f32 {
    v.sort_by(f32::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or_default()
}

fn look(
    orig: &Shot,
    clean: &Shot,
    b: &Block,
    holes: &[RECT],
    back: Option<Rgb>,
    pen: &Pen,
) -> Look {
    let own = holes.iter().fold(RECT::default(), |a, r| union(&a, r));
    let sizes = [false, true].map(|bold| {
        let one = |l: &Line| {
            let wide = pen.width(&l.text, 100, bold).max(1) as f32;
            let tall = l.em();
            // Ширина точнее высоты, но чужой шрифт может быть заметно уже или шире.
            ((l.right - l.left) / wide * 100.0).clamp(tall * 0.88, tall * 1.12)
        };
        median(b.lines.iter().map(one).collect())
    });
    let under = pixel(
        clean,
        (own.left + own.right) / 2,
        (own.top + own.bottom) / 2,
    );
    let found = ink(orig, clean, holes);
    let ink = found.unwrap_or(if light(under) > 128 {
        [27; 3]
    } else {
        [255; 3]
    });
    // Сравниваем, сколько краски ушло на строку, с обычным и жирным начертанием.
    let (mut real, mut thin, mut thick) = (0.0, 0.0, 0.0);
    for (l, r) in b.lines.iter().zip(holes).take(3) {
        for y in r.top..r.bottom {
            for x in r.left..r.right {
                let (a, c) = (pixel(orig, x, y), pixel(clean, x, y));
                let part = distance(a, c) as f32 / distance(ink, c).max(1) as f32;
                // Слабые отличия это неровный фон, а не краска.
                if back.is_some() || part > 0.3 {
                    real += part.min(1.0);
                }
            }
        }
        // Жирный текст шире, поэтому той же строке соответствует меньший кегль.
        let px = |em: f32| (em.round() as i32).max(LEAST);
        thin += pen.weight(&l.text, px(sizes[0]), false);
        thick += pen.weight(&l.text, px(sizes[1]), true);
    }
    // Светлые буквы на тёмном всегда выглядят толще, а у иероглифов жирные почти не отличаются.
    let edge = match b.text.chars().any(is_cjk) {
        true => 2.15,
        false if light(ink) > light(under) => 0.75,
        false => 0.55,
    };
    Look {
        size: sizes[0],
        bold: false,
        ink,
        back,
        base: 0.0,
        pitch: 0.0,
        own,
        left: b.lines.iter().map(|l| l.left).fold(f32::MAX, f32::min),
        right: b.lines.iter().map(|l| l.right).fold(0.0, f32::max),
        indent: match &b.lines[..] {
            // Небольшая разница это только поля разных букв.
            [a, rest @ ..] => {
                let left = rest.iter().map(|l| l.left).fold(f32::MAX, f32::min);
                Some(a.left - left).filter(|d| *d > sizes[0] * 2.5 && !rest.is_empty())
            }
            [] => None,
        }
        .unwrap_or(0.0),
        sizes,
        heavy: (real - thin) / (thick - thin).max(1.0) - edge,
    }
}

/// Объединяет почти равные числа и заменяет каждое тем, что выберет `one`. `near` это допуск
/// в долях кегля; с `alike` объединяются только надписи одного кегля.
fn even(
    looks: &mut [Look],
    by: fn(&mut Look) -> &mut f32,
    (near, alike): (f32, bool),
    one: fn(&[f32]) -> f32,
) {
    let values: Vec<f32> = looks.iter_mut().map(|l| *by(l)).collect();
    let mut order: Vec<usize> = (0..looks.len()).collect();
    order.sort_by(|&a, &b| values[a].total_cmp(&values[b]));
    while let Some(&first) = order.first() {
        let size = looks[first].size;
        let (group, rest): (Vec<usize>, Vec<usize>) = order.into_iter().partition(|&i| {
            values[i] - values[first] <= size * near && (!alike || looks[i].size == size)
        });
        let v: Vec<f32> = group.iter().map(|&i| values[i]).collect();
        for i in group {
            *by(&mut looks[i]) = one(&v);
        }
        order = rest;
    }
}

/// Одинаковые надписи измеряются чуть по-разному, и рядом разница бросалась бы в глаза.
fn settle(looks: &mut [Look], blocks: &[&Block]) {
    const SURE: f32 = 0.22;
    let bold: Vec<bool> = looks
        .iter()
        .map(|l| {
            // В сомнительном случае решают надписи того же цвета и размера.
            let alike = looks.iter().filter(|o| {
                o.heavy.abs() > SURE
                    && distance(o.ink, l.ink) < 60
                    && (o.sizes[0] / l.sizes[0]).max(l.sizes[0] / o.sizes[0]) < 1.12
            });
            let votes: i32 = alike.map(|o| if o.heavy > 0.0 { 1 } else { -1 }).sum();
            if l.heavy.abs() > SURE || votes == 0 {
                l.heavy > 0.0
            } else {
                votes > 0
            }
        })
        .collect();
    for (l, bold) in looks.iter_mut().zip(bold) {
        l.bold = bold;
        l.size = l.sizes[bold as usize];
    }
    let middle = |v: &[f32]| v[(v.len() - 1) / 2];
    even(looks, |l| &mut l.size, (0.12, false), middle);
    for (l, b) in looks.iter_mut().zip(blocks) {
        let bases: Vec<f32> = b.lines.iter().map(|x| x.base(l.size)).collect();
        let (first, last) = (bases[0], bases[bases.len() - 1]);
        l.base = first;
        l.pitch = match bases.len() {
            1 => l.size * 1.35,
            n => ((last - first) / (n - 1) as f32).clamp(l.size, l.size * 2.5),
        };
    }
    even(looks, |l| &mut l.left, (0.2, true), |v| v[0]);
    even(looks, |l| &mut l.base, (0.12, true), middle);
}

// ---- Сколько места ----

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Left,
    /// Текст стоял посередине кнопки или заголовка.
    Centre,
    Right,
}

/// Свободное место вокруг текста: докуда можно писать, не задев ничего другого.
struct Room {
    left: i32,
    right: i32,
    bottom: i32,
    side: Side,
}

/// Сколько рядов точек от `from` в сторону `step` целиком закрашены фоном.
fn run(from: i32, step: i32, most: i32, clear: impl Fn(i32) -> bool) -> i32 {
    (0..most.max(0))
        .take_while(|i| clear(from + i * step))
        .count() as i32
}

///
/// `others` это места, занятые чужим текстом, а `column`: рядом есть строки, выровненные
/// по тому же левому краю.
fn room(s: &Shot, l: &Look, b: &Block, others: &[RECT], column: bool) -> Room {
    let (own, gap) = (l.own, (l.size * 0.4).ceil() as i32);
    let many = b.lines.len() > 1;
    let far = rw(&own) / 2 + (l.size * 8.0) as i32;
    // Места соседних строк немного перекрываются, потому что взяты с запасом.
    let touch = (l.size * 0.35) as i32;
    let near = |r: &&RECT| r.top + touch < own.bottom && r.bottom - touch > own.top;
    let stop_right = others.iter().filter(near).map(|r| r.left);
    let stop_right = stop_right.filter(|x| *x + touch >= own.right);
    let stop_right = stop_right.min().unwrap_or(s.w).max(own.right);
    let stop_left = others.iter().filter(near).map(|r| r.right);
    let stop_left = stop_left.filter(|x| *x - touch <= own.left);
    let stop_left = stop_left.max().unwrap_or(0).min(own.left);
    let (free_left, free_right) = match l.back {
        Some(back) => {
            let column = |x: i32| (own.top..own.bottom).all(|y| close(pixel(s, x, y), back, 12));
            (
                run(own.left - 1, -1, own.left - stop_left, column),
                run(own.right, 1, stop_right - own.right, column),
            )
        }
        // На фотографии края не видно, поэтому далеко не уходим.
        None => (
            (own.left - stop_left).min(far),
            (stop_right - own.right).min(far),
        ),
    };
    // Соседний столбец не должен слиться с этим.
    let gap_right = gap
        * if many && own.right + free_right == stop_right {
            2
        } else {
            1
        };
    let left = (l.left as i32).min(own.left - free_left + gap);
    let right = (l.right.ceil() as i32).max(own.right + free_right - gap_right);
    let centre = if many {
        let spread = |f: fn(&Line) -> f32| {
            let v = b.lines.iter().map(f);
            v.clone().fold(f32::MIN, f32::max) - v.fold(f32::MAX, f32::min)
        };
        spread(|l| l.left) > l.size * 0.6 && spread(|l| l.left + l.right) < l.size * 0.8
    } else {
        let (a, b) = (free_left as f32, free_right as f32);
        let even = (a - b).abs() <= (3.0f32).max((a + b) * 0.06);
        // Без видимых краёв серединой считается только середина всего снимка: так стоят субтитры.
        let whole = (l.left + l.right - s.w as f32).abs() < l.size;
        let edges = l.back.is_some() || whole || (free_left < far && free_right < far);
        // Между соседними надписями середины нет: они просто стоят в ряд.
        let row = (stop_left > 0 && own.left - free_left == stop_left)
            || (stop_right < s.w && own.right + free_right == stop_right);
        a > l.size * 0.3 && even && edges && !column && !row
    };
    let edge = !column && free_left as f32 > l.size * 4.0 && (free_right as f32) < l.size * 2.5;
    let under = |r: &&RECT| r.left < right && r.right > left && r.top + touch >= own.bottom;
    let stop = others.iter().filter(under).map(|r| r.top).min();
    let stop = stop.unwrap_or(s.h).max(own.bottom);
    let free = match l.back {
        Some(back) => {
            let row = |y: i32| (own.left..right.min(s.w)).all(|x| close(pixel(s, x, y), back, 12));
            run(own.bottom, 1, stop - own.bottom, row)
        }
        None => (stop - own.bottom).min(l.pitch as i32),
    };
    Room {
        left,
        right,
        bottom: own.bottom + (free - gap).max(0),
        side: match (centre && l.indent == 0.0, edge && !many) {
            (true, _) => Side::Centre,
            (_, true) => Side::Right,
            _ => Side::Left,
        },
    }
}

/// Раздвигает соседей по строке, если переводу тесно: пункты меню, вкладки, ссылки. Возвращает
/// кегль и начало каждой надписи; `None`, если свободного места справа нет.
///
/// `after` это правый край того, что стоит в строке перед ними.
fn spread(pen: &Pen, row: &[(&str, &Look)], after: i32, right: i32) -> Option<(i32, Vec<i32>)> {
    let full = (row[0].1.size.round() as i32).max(1);
    let least = ((full as f32 * 0.7).round() as i32).max(LEAST.min(full));
    (least..=full).rev().find_map(|size| {
        let mut out = Vec::new();
        let mut end = after;
        for (i, (s, l)) in row.iter().enumerate() {
            // Между надписями остаётся столько же, сколько было, но без лишнего.
            let wide = l.size * 1.4;
            let gap = match i {
                0 => wide,
                _ => wide.min(l.left - row[i - 1].1.right),
            };
            let x = (l.left as i32).max(end + gap as i32);
            end = x + pen.width(s, size, l.bold);
            out.push(x);
        }
        (end <= right).then_some((size, out))
    })
}

// ---- Раскладка ----

/// Готовые строки перевода и как их писать.
struct Text {
    rows: Vec<String>,
    size: i32,
    pitch: f32,
    left: i32,
    right: i32,
    /// Перевод уместился, только когда стал заметно мельче или занял чужое место.
    squeezed: bool,
}

/// Делит текст на части, между которыми можно перенести строку. `true`: перед частью пробел.
fn units(s: &str) -> Vec<(bool, String)> {
    let mut out: Vec<(bool, String)> = Vec::new();
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        // Знак препинания не должен оказаться в начале строки.
        let tail = matches!(
            c,
            '，' | '。' | '、' | '！' | '？' | '：' | '；' | '）' | '》' | '”' | '’' | '…'
        );
        let glued = out.last().is_some_and(|(_, u)| {
            let last = u.chars().last().unwrap_or(' ');
            tail || matches!(last, '（' | '《' | '“' | '‘') || (!is_cjk(c) && !is_cjk(last))
        });
        match out.last_mut().filter(|_| glued && !space) {
            Some((_, u)) => u.push(c),
            None => out.push((space && !out.is_empty(), c.to_string())),
        }
        space = false;
    }
    out
}

/// Раскладывает текст по строкам. `None`, если какое-то слово шире строки; с `force` такое
/// слово режется.
fn wrap(
    pen: &Pen,
    text: &str,
    size: i32,
    bold: bool,
    (whole, indent): (i32, i32),
    force: bool,
) -> Option<Vec<String>> {
    let mut rows: Vec<String> = Vec::new();
    let mut now = String::new();
    for (space, u) in units(text) {
        // Первая строка начинается правее, если перед ней осталось имя.
        if rows.is_empty() && indent > 0 && now.is_empty() {
            let first = pen.width(&u, size, bold);
            if first > whole - indent {
                rows.push(String::new());
            }
        }
        let most = whole - if rows.is_empty() { indent } else { 0 };
        let more = format!(
            "{now}{}{u}",
            if space && !now.is_empty() { " " } else { "" }
        );
        if pen.width(&more, size, bold) <= most {
            now = more;
            continue;
        }
        if !now.is_empty() {
            rows.push(std::mem::take(&mut now));
        }
        let most = whole;
        if pen.width(&u, size, bold) <= most {
            now = u;
            continue;
        }
        if !force {
            return None;
        }
        for c in u.chars() {
            now.push(c);
            if pen.width(&now, size, bold) > most && now.chars().count() > 1 {
                now.pop();
                rows.push(std::mem::replace(&mut now, c.to_string()));
            }
        }
    }
    if !now.is_empty() {
        rows.push(now);
    }
    Some(rows)
}

/// Подбирает раскладку: сначала как в оригинале, потом с занятым рядом местом и всё мельче.
fn fit(pen: &Pen, text: &str, l: &Look, r: &Room, rows: usize) -> Text {
    let full = (l.size.round() as i32).max(1);
    let least = LEAST.min(full);
    let own = (l.left as i32, l.right.ceil() as i32);
    let whole = (r.left, r.right);
    let grown = match r.side {
        Side::Left => (own.0, r.right),
        Side::Centre => whole,
        Side::Right => (r.left, own.1),
    };
    // Ширина, до какой доли кегля можно уменьшить, и можно ли занять место снизу.
    let mut tries = Vec::new();
    if rows > 1 {
        tries.extend([(own, 0.92, false), (grown, 0.92, false), (own, 1.0, true)]);
        tries.extend([(own, 0.85, true), (grown, 0.7, true)]);
    } else {
        tries.extend([(grown, 0.85, false), (whole, 0.85, false)]);
        tries.extend([(grown, 0.85, true), (grown, 0.7, false)]);
    }
    tries.push((whole, 0.0, true));
    let last = tries.len() - 1;
    for (i, ((left, right), floor, down)) in tries.into_iter().enumerate() {
        let floor = ((l.size * floor).round() as i32).max(least);
        let mut size = full;
        loop {
            let k = size as f32 / full as f32;
            let pitch = l.pitch * k;
            let fits = if down {
                // Под буквами последней строки нужно место для хвостов.
                let free = r.bottom as f32 - l.base - size as f32 * 0.2;
                (free / pitch).floor().max(0.0) as usize + 1
            } else {
                rows
            };
            let done = i == last && size == least;
            // Место после имени отсчитывается от того края, который пробуем.
            let indent = if l.indent > 0.0 {
                (l.left + l.indent) as i32 - left
            } else {
                0
            };
            let got = wrap(pen, text, size, l.bold, (right - left, indent), done);
            if let Some(mut v) = got.filter(|v| v.len() <= fits.max(rows) || done) {
                if v.len() > fits.max(rows) {
                    v.truncate(fits.max(rows));
                    if let Some(s) = v.last_mut() {
                        while !s.is_empty()
                            && pen.width(&format!("{s}…"), size, l.bold) > right - left
                        {
                            s.pop();
                        }
                        s.push('…');
                    }
                }
                return Text {
                    rows: v,
                    size,
                    pitch,
                    left,
                    right,
                    squeezed: i > 0,
                };
            }
            if size <= floor {
                break;
            }
            // Крупный шрифт уменьшаем заметными шагами, мелкий по одной точке.
            size = (size - (size / 24).max(1)).max(floor);
        }
    }
    unreachable!("последняя попытка всегда удаётся")
}

// ---- Готовый снимок ----

/// Рисует перевод на месте оригинала. `None` значит, что абзац остаётся как есть.
pub fn draw(orig: &Shot, texts: &[(Block, Option<String>)]) -> Result<Shot> {
    let (plan, clean) = arrange(orig, texts)?;
    plan.write(clean)
}

/// Строка перевода и её место.
struct Item {
    text: String,
    at: (i32, i32),
    size: i32,
    bold: bool,
    ink: Color,
}

/// Стёртый абзац: дыры впритык к буквам для ровного фона и посвободнее для пёстрого.
struct Spot {
    tight: Vec<RECT>,
    loose: Vec<RECT>,
    em: f32,
}

/// Готовая раскладка. Пока текст стоит на месте, под неё можно подставлять новые кадры.
pub struct Plan {
    spots: Vec<Spot>,
    /// Весь текст: и стёртый, и тот, что остаётся. Фоном он быть не может.
    text: Vec<RECT>,
    items: Vec<Item>,
}

/// Сколько раз сглаживать фон: на неподвижном снимке тщательно, в живом переводе быстро.
const CAREFUL: usize = 40;
const QUICK: usize = 10;

impl Plan {
    /// Убирает с кадра исходный текст.
    fn erase(&self, now: &Shot, passes: usize) -> (Shot, Vec<Option<Rgb>>) {
        let all = rect(0, 0, now.w, now.h);
        let mut clean = now.clone();
        let mut backs = Vec::new();
        for s in &self.spots {
            let v: Vec<Option<Rgb>> = s.tight.iter().map(|r| flat(now, r)).collect();
            let even = v.iter().all(Option::is_some);
            if even {
                for (r, c) in s.tight.iter().zip(&v) {
                    clean.fill(r, c.unwrap_or_default());
                }
            }
            backs.push(v.first().copied().flatten().filter(|_| even));
        }
        for (s, _) in self.spots.iter().zip(&backs).filter(|b| b.1.is_none()) {
            let area = s.loose.iter().fold(RECT::default(), |a, r| union(&a, r));
            if let Some(area) = intersect(&inflate(&area, (s.em * 1.5) as i32 + 4), &all) {
                mend(&mut clean, &area, &s.loose, &self.text, passes);
            }
        }
        (clean, backs)
    }

    fn write(&self, clean: Shot) -> Result<Shot> {
        let mut pen = Pen::new(clean.w, clean.h)?;
        pen.canvas.pixels_mut().copy_from_slice(&clean.px);
        for i in &self.items {
            pen.write(&i.text, i.at, i.size, i.bold, i.ink);
        }
        let all = rect(0, 0, clean.w, clean.h);
        Ok(pen.canvas.crop(&all).unwrap_or(clean))
    }

    /// Подставляет под перевод новый кадр того же размера.
    pub fn paint(&self, now: &Shot) -> Result<Shot> {
        self.write(self.erase(now, QUICK).0)
    }

    /// Места, где кадр изменён: стёртый текст и сам перевод.
    pub fn patches(&self) -> Vec<RECT> {
        let holes = self.spots.iter().flat_map(|s| s.loose.iter().copied());
        let pen = Pen::new(1, 1).ok();
        let text = self.items.iter().map(|i| {
            let w = pen.as_ref().map_or(0, |p| p.width(&i.text, i.size, i.bold));
            // Над линией строки помещаются и заглавные буквы со знаками, под ней хвосты.
            rect(i.at.0 - 2, i.at.1 - i.size, w + 4, i.size * 13 / 10)
        });
        holes.chain(text).collect()
    }
}

/// Раскладывает перевод по снимку. Возвращает и сам снимок без исходного текста.
pub fn plan(orig: &Shot, texts: &[(Block, Option<String>)]) -> Result<Plan> {
    arrange(orig, texts).map(|p| p.0)
}

fn arrange(orig: &Shot, texts: &[(Block, Option<String>)]) -> Result<(Plan, Shot)> {
    let all = rect(0, 0, orig.w, orig.h);
    let own = |b: &Block| {
        let r = b.lines.iter().filter_map(|l| hole(l, 1.0, &all));
        r.fold(RECT::default(), |a, r| union(&a, &r))
    };
    let mut others: Vec<RECT> = texts.iter().map(|(b, _)| own(b)).collect();
    let places = others.clone();
    // Есть ли неподалёку строки с тем же левым краем, но другой длины.
    let column = |i: usize| {
        let a = &places[i];
        places.iter().enumerate().any(|(n, b)| {
            let close = rh(a).min(rh(b));
            n != i
                && rw(b) > 0
                && (a.left - b.left).abs() * 4 <= close
                && (a.right - b.right).abs() > close
                && (a.top - b.bottom).max(b.top - a.bottom) < close * 4
        })
    };

    // Имена и абзацы без перевода остаются как есть.
    let heads = texts.iter().filter_map(|(b, _)| b.head.as_ref());
    let whole = texts.iter().filter(|t| t.1.is_none());
    let keep = heads.chain(whole.flat_map(|t| &t.0.lines));
    let keep: Vec<RECT> = keep.filter_map(|l| hole(l, 0.0, &all)).collect();

    // Сначала стираем всё, что будет заменено.
    let mut jobs = Vec::new();
    let mut plan = Plan {
        spots: Vec::new(),
        // Чужие буквы рядом с дырой не фон, даже если они остаются.
        text: keep.iter().map(|r| inflate(r, 2)).collect(),
        items: Vec::new(),
    };
    for (i, (b, s)) in texts.iter().enumerate() {
        let Some(s) = s else { continue };
        let em = median(b.lines.iter().map(Line::em).collect());
        let holes = |pad: f32| -> Vec<RECT> {
            let v = b.lines.iter().filter_map(|l| {
                let (r, tight) = (hole(l, pad, &all)?, hole(l, 0.0, &all)?);
                Some(spare(r, &tight, &keep))
            });
            v.collect()
        };
        let tight = holes(1.0 + em * 0.06);
        if tight.len() != b.lines.len() {
            continue;
        }
        // У букв на фотографии бывает тень или обводка.
        let loose = holes(1.0 + em * 0.16);
        plan.text.extend(&loose);
        plan.spots.push(Spot { tight, loose, em });
        jobs.push((i, b, s));
    }
    let (clean, backs) = plan.erase(orig, CAREFUL);

    let pen = Pen::new(1, 1)?;
    let mut looks: Vec<Look> = jobs
        .iter()
        .zip(plan.spots.iter().zip(&backs))
        .map(|((_, b, _), (s, back))| {
            let holes = if back.is_some() { &s.tight } else { &s.loose };
            look(orig, &clean, b, holes, *back, &pen)
        })
        .collect();
    settle(&mut looks, &jobs.iter().map(|j| j.1).collect::<Vec<_>>());
    let items = RefCell::new(Vec::new());
    let write = |s: &str, x: i32, y: f32, size: i32, l: &Look| {
        let y = y.round() as i32;
        items.borrow_mut().push(Item {
            text: s.to_string(),
            at: (x, y),
            size,
            bold: l.bold,
            ink: color(l.ink),
        });
        rect(x, y - size, pen.width(s, size, l.bold), size * 5 / 4)
    };
    // Слева направо: так соседи справа ещё не написаны, и их можно подвинуть.
    let mut order: Vec<usize> = (0..jobs.len()).collect();
    order.sort_by(|&a, &b| looks[a].left.total_cmp(&looks[b].left));
    let mut ready = vec![false; jobs.len()];
    for (at, &n) in order.iter().enumerate() {
        if ready[n] {
            continue;
        }
        let ((i, b, s), l) = (&jobs[n], &looks[n]);
        let rest = |but: &[usize]| -> Vec<RECT> {
            let v = others.iter().enumerate();
            v.filter(|(n, r)| !but.contains(n) && rw(r) > 0)
                .map(|(_, r)| *r)
                .collect()
        };
        let r = room(orig, l, b, &rest(&[*i]), column(*i));
        let t = fit(&pen, s, l, &r, b.lines.len());
        // Меню лучше раздвинуть, чем измельчить, а в таблице важнее ровные столбцы.
        let tight = t.squeezed || (t.size < l.size.round() as i32 && !column(*i));
        if tight && b.lines.len() == 1 && r.side != Side::Right {
            let mut row = vec![n];
            for &m in &order[at + 1..] {
                let (a, z) = (&looks[row[row.len() - 1]], &looks[m]);
                let same = jobs[m].1.lines.len() == 1
                    && !ready[m]
                    && (z.base - l.base).abs() < l.size * 0.3
                    && z.size == l.size
                    && z.left >= a.right
                    && l.back
                        .is_some_and(|c| z.back.is_some_and(|d| close(c, d, 6)));
                // Между ними не должно быть ни значков, ни разделителей.
                let clear = |x: i32| {
                    let back = l.back.unwrap_or_default();
                    (l.own.top..l.own.bottom).all(|y| close(pixel(&clean, x, y), back, 12))
                };
                if same && (a.own.right..z.own.left).all(clear) {
                    row.push(m);
                } else if same {
                    break;
                }
            }
            // Чужой текст посередине раздвинуть нельзя.
            let ids: Vec<usize> = row.iter().map(|&m| jobs[m].0).collect();
            let inside = |a: &RECT, end: i32| {
                rest(&ids).iter().any(|r| {
                    r.top < l.own.bottom
                        && r.bottom > l.own.top
                        && r.left < end
                        && r.right > a.right
                })
            };
            let whole = (1..row.len()).take_while(|&k| !inside(&l.own, looks[row[k]].own.right));
            row.truncate(whole.count() + 1);
            let ids: Vec<usize> = row.iter().map(|&m| jobs[m].0).collect();
            let last = row[row.len() - 1];
            let end = room(orig, &looks[last], jobs[last].1, &rest(&ids), false).right;
            let texts: Vec<_> = row
                .iter()
                .map(|&m| (jobs[m].2.as_str(), &looks[m]))
                .collect();
            let before = rest(&ids);
            let before = before
                .iter()
                .filter(|r| r.top < l.own.bottom && r.bottom > l.own.top && r.left < l.own.left);
            let after = before.map(|r| r.right).max().unwrap_or(i32::MIN / 2);
            if row.len() > 1
                && let Some((size, xs)) = spread(&pen, &texts, after, end)
            {
                for ((&m, x), (s, l)) in row.iter().zip(xs).zip(texts) {
                    others[jobs[m].0] = write(s, x, l.base, size, l);
                    ready[m] = true;
                }
                continue;
            }
        }
        // Середина оригинала, если вокруг неё хватает места.
        let middle = ((l.left + l.right) / 2.0).round() as i32;
        let widths = t.rows.iter().map(|s| pen.width(s, t.size, l.bold));
        let widest = widths.max().unwrap_or(0);
        let left = match r.side {
            Side::Right => l.right.round() as i32 - widest,
            _ => (l.left.round() as i32).min(t.right - widest),
        };
        let left = left.max(t.left);
        let mut used = RECT::default();
        for (n, row) in t.rows.iter().enumerate() {
            let w = pen.width(row, t.size, l.bold);
            let x = if r.side == Side::Centre {
                (middle - w / 2).min(t.right - w).max(t.left)
            } else if n == 0 && l.indent > 0.0 {
                (l.left + l.indent).round() as i32
            } else {
                left
            };
            let y = l.base + t.pitch * n as f32;
            used = union(&used, &write(row, x, y, t.size, l));
        }
        others[*i] = used;
    }
    plan.items = items.into_inner();
    Ok((plan, clean))
}

impl Shot {
    fn fill(&mut self, r: &RECT, c: Rgb) {
        for y in r.top..r.bottom {
            for x in r.left..r.right {
                put(self, x, y, c);
            }
        }
    }
}

/// Перевод, который стоит написать поверх оригинала. Значки, прочитанные как буквы, размеры,
/// сочетания клавиш и непереведённые названия лучше оставить как есть.
pub fn worth(from: &str, to: &str) -> Option<String> {
    let key = |s: &str| -> String {
        let s = s.chars().filter(|c| c.is_alphanumeric());
        s.flat_map(char::to_lowercase).collect()
    };
    let to = to.trim();
    let keys = ["ctrl", "alt", "shift", "win", "fn", "cmd"];
    // Кроме самого сочетания, в тексте ничего нет.
    let mut parts = from.split('+').map(str::trim);
    let combo = from.contains('+')
        && keys.contains(&parts.next().unwrap_or("").to_lowercase().as_str())
        && parts.all(|p| p.chars().count() < 4 || !p.contains(' '));
    let word = |w: &str| w.chars().filter(|c| c.is_alphabetic()).count() > 1;
    let text = from.split_whitespace().any(word) || from.chars().any(is_cjk);
    if to.is_empty() || combo || !text || key(from) == key(to) {
        return None;
    }
    // Точка, которой не было, на кнопке или в меню лишняя.
    let ended = from.trim_end().ends_with(|c: char| !c.is_alphanumeric());
    Some(
        to.strip_suffix('.')
            .filter(|_| !ended)
            .unwrap_or(to)
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, left: f32, right: f32) -> Word {
        Word {
            text: text.into(),
            left,
            right,
            top: 10.0,
            bottom: 24.0,
        }
    }

    fn texts(words: Vec<Word>) -> Vec<String> {
        split(&Line::of(words).unwrap(), &|_, _| false)
            .into_iter()
            .map(|l| l.text)
            .collect()
    }

    #[test]
    fn menu_words_are_separated_and_icons_are_left_alone() {
        let menu = vec![
            word("File", 10.0, 40.0),
            word("Save", 70.0, 100.0),
            word("as", 105.0, 118.0),
        ];
        assert_eq!(texts(menu), ["File", "Save as"]);
        // Лупа прочиталась как буква, а стрелка как знак.
        let search = vec![
            word("Q", 10.0, 24.0),
            word("Search", 38.0, 90.0),
            word("mail", 95.0, 120.0),
            word("›", 134.0, 140.0),
        ];
        assert_eq!(texts(search), ["Search mail"]);
        assert_eq!(
            texts(vec![word("A", 10.0, 20.0), word("dog", 25.0, 50.0)]),
            ["A dog"]
        );
        // В шрифте с буквами одной ширины пробелы велики, но одинаковы.
        let mono = |a: &str| {
            let mut x = 10.0;
            let words = format!("{a} subdirectory or file is a");
            let words = words.split(' ').map(|w| {
                let w = word(w, x, x + w.len() as f32 * 11.0 - 2.0);
                x = w.right + 13.0;
                w
            });
            texts(words.collect())
        };
        assert_eq!(mono("A"), ["A subdirectory or file is a"]);
        let dash = |next| {
            let l = Line::of(vec![word("—", 10.0, 24.0), word(next, 30.0, 70.0)]);
            let l = split(&l.unwrap(), &|_, _| false).remove(0);
            (l.text, l.item)
        };
        assert_eq!(dash("it"), ("— it".into(), false));
        assert_eq!(dash("Yes"), ("Yes".into(), true));
        let list = Line::of(vec![word("•", 10.0, 14.0), word("Bread", 30.0, 70.0)]).unwrap();
        assert!(list.item);
        assert!(split(&list, &|_, _| false)[0].item);
        // Маркер далеко от текста.
        let list = Line::of(vec![word("•", 10.0, 14.0), word("Bread", 44.0, 84.0)]).unwrap();
        let l = split(&list, &|_, _| false).pop().unwrap();
        assert_eq!((l.text.as_str(), l.item), ("Bread", true));
    }

    #[test]
    fn unread_hieroglyphs_do_not_break_the_phrase() {
        let page = |marks: &[(i32, i32)]| {
            let mut s = Shot::new(200, 40, vec![255; 200 * 40 * 4]);
            for (from, to) in marks {
                for (x, y) in (*from..*to).flat_map(|x| (12..22).map(move |y| (x, y))) {
                    put(&mut s, x, y, [20; 3]);
                }
            }
            s
        };
        let count = |s: &Shot, a: &str, b: &str| {
            let l = Line::of(vec![word(a, 10.0, 24.0), word(b, 72.0, 86.0)]).unwrap();
            split(&l, &|a, b| unread(s, a, b)).len()
        };
        // Между словами три знака, которые распознавание пропустило.
        let whole = page(&[(26, 38), (41, 53), (56, 69)]);
        assert_eq!(count(&whole, "我", "好"), 1);
        assert_eq!(count(&whole, "File", "Edit"), 2);
        // Пусто или один значок посередине: это соседние пункты меню.
        assert_eq!(count(&page(&[]), "我", "好"), 2);
        assert_eq!(count(&page(&[(42, 54)]), "我", "好"), 2);
    }

    #[test]
    fn columns_do_not_mix() {
        let line = |text: &str, left: f32, row: f32| {
            let mut x = left;
            let words = text.split(' ').map(|w| {
                let mut w = word(w, x, x + w.len() as f32 * 8.0);
                x = w.right + 4.0;
                w.top += row * 24.0;
                w.bottom += row * 24.0;
                w
            });
            Line::of(words.collect()).unwrap()
        };
        let lines = [
            line("The first column is about bees", 10.0, 0.0),
            line("The second column is about cats", 400.0, 0.0),
            line("and their way home", 10.0, 1.0),
            line("and their long sleep", 400.0, 1.0),
        ];
        let plain = |_: &Line| [0; 3];
        let got = gather(&lines, plain, |_, _| false);
        let got: Vec<String> = got.into_iter().map(|b| b.text).collect();
        assert_eq!(
            got,
            [
                "The first column is about bees and their way home",
                "The second column is about cats and their long sleep"
            ]
        );
    }

    #[test]
    fn game_chat_keeps_names_and_colours_apart() {
        let line = |text: &str, row: f32| {
            let mut x = 10.0;
            let words = text.split(' ').map(|w| {
                let mut w = word(w, x, x + w.len() as f32 * 8.0);
                x = w.right + 4.0;
                w.top += row * 18.0;
                w.bottom += row * 18.0;
                w
            });
            Line::of(words.collect()).unwrap()
        };
        let lines = [
            line("[1. General] [Anna]: looking for two more players", 0.0),
            line("to visit the old tower", 1.0),
            line("The merchant has arrived", 2.0),
            line("[Group] [Bob]:", 3.0),
            line("me", 4.0),
        ];
        let yellow = |l: &Line| {
            if l.text.starts_with("The") {
                [0, 230, 255]
            } else {
                [200; 3]
            }
        };
        let got = gather(&lines, yellow, |_, _| false);
        let texts: Vec<&str> = got.iter().map(|b| b.text.as_str()).collect();
        let first = "looking for two more players to visit the old tower";
        assert_eq!(texts[..2], [first, "The merchant has arrived"]);
        // Имя осталось на снимке, поэтому строка начинается после него.
        assert!(got[0].lines[0].left > 150.0 && got[0].lines[1].left == 10.0);
        assert!(!texts.iter().any(|t| t.contains("Anna")));
        assert_eq!(got[0].head.as_ref().unwrap().text, "[1. General] [Anna]:");
        assert_eq!(texts[2..], ["[Group] [Bob]:", "me"]);
        // Дыра не задевает соседнюю строку, но свои буквы закрывает целиком.
        let tight = rect(10, 30, 100, 14);
        let hole = inflate(&tight, 4);
        let near = [
            rect(0, 10, 200, 18),
            rect(0, 46, 200, 14),
            rect(0, 30, 9, 14),
        ];
        let r = spare(hole, &tight, &near);
        assert_eq!((r.top, r.bottom, r.left, r.right), (28, 46, 9, 114));
        let r = spare(hole, &tight, &[rect(0, 12, 200, 20)]);
        assert_eq!(r.top, 30);
    }

    #[test]
    fn only_real_text_is_replaced() {
        assert_eq!(worth("Save", "Сохранить."), Some("Сохранить".into()));
        assert_eq!(worth("Save it.", "Сохраните."), Some("Сохраните.".into()));
        for (from, to) in [
            ("O", "О"),
            ("Ctrl+O", "Контрол+О"),
            ("Alt + F4", "Альт + F4"),
            ("Alt+ F 4", "Альт+ F 4"),
            ("128 M B", "128 М Б"),
            ("OneDrive", "Onedrive"),
            ("Save", " "),
        ] {
            assert_eq!(worth(from, to), None, "{from}");
        }
        assert_eq!(worth("知", "Знать"), Some("Знать".into()));
        let tip = "Ctrl + щелчок открывает ссылку";
        let got = worth("Ctrl + click to follow the link", tip);
        assert_eq!(got.as_deref(), Some(tip));
    }

    #[test]
    fn holes_are_filled_smoothly() {
        let (w, h) = (120, 60);
        let colour = |x: i32, y: i32| [(x + 60) as u8, (y * 2 + 40) as u8, 90];
        let mut s = Shot::new(w, h, vec![255; (w * h * 4) as usize]);
        for y in 0..h {
            for x in 0..w {
                put(&mut s, x, y, colour(x, y));
            }
        }
        let hole = rect(20, 20, 70, 18);
        s.fill(&hole, [255, 255, 255]);
        mend(&mut s, &rect(0, 0, w, h), &[hole], &[], CAREFUL);
        for y in 0..h {
            for x in 0..w {
                let (a, b) = (pixel(&s, x, y), colour(x, y));
                assert!(close(a, b, 6), "{x},{y}: {a:?} {b:?}");
            }
        }
        // Букв столько, что вокруг ничего не осталось: фон берётся из самого частого цвета.
        for x in 0..w {
            for y in 0..h {
                let ink = x % 4 == 0;
                put(&mut s, x, y, if ink { [20; 3] } else { [230, 226, 228] });
            }
        }
        mend(&mut s, &rect(0, 0, w, h), &[rect(0, 0, w, h)], &[], CAREFUL);
        assert!(close(pixel(&s, 40, 30), [230, 226, 228], 12));
    }

    #[test]
    fn long_text_is_wrapped() {
        let pen = Pen::new(10, 10).unwrap();
        let all = |s: &str, most| wrap(&pen, s, 14, false, (most, 0), false);
        // Перед первой строкой осталось имя.
        let rows = wrap(&pen, "one two three four", 14, false, (80, 40), false).unwrap();
        assert_eq!(rows[0], "one");
        let rows = wrap(&pen, "seventeen two", 14, false, (80, 40), false).unwrap();
        assert_eq!(rows[..2], ["", "seventeen"]);
        let rows = all("one two three four five six", 80).unwrap();
        assert!(rows.len() > 1 && rows.iter().all(|r| pen.width(r, 14, false) <= 80));
        assert_eq!(rows.join(" "), "one two three four five six");
        assert_eq!(all("incomprehensibilities", 30), None);
        let cut = wrap(&pen, "incomprehensibilities", 14, false, (30, 0), true).unwrap();
        assert_eq!(cut.concat(), "incomprehensibilities");
        // Иероглифы переносятся без пробелов, а точка не начинает строку.
        let zh = all("更新后的版本改进了电池。", 60).unwrap();
        assert_eq!(zh.concat(), "更新后的版本改进了电池。");
        assert!(zh.len() > 1 && zh.iter().all(|r| !r.starts_with('。')));
        assert_eq!(all("", 60), Some(vec![]));
    }

    /// Пишет строки на снимке и заменяет их: так видно, не залез ли перевод на соседей.
    fn page(back: impl Fn(i32, i32) -> Rgb, rows: &[(&str, i32, i32, &str)]) -> (Shot, Shot) {
        let (w, h) = (420, 160);
        let mut pen = Pen::new(w, h).unwrap();
        let mut s = Shot::new(w, h, vec![255; (w * h * 4) as usize]);
        for y in 0..h {
            for x in 0..w {
                put(&mut s, x, y, back(x, y));
            }
        }
        pen.canvas.pixels_mut().copy_from_slice(&s.px);
        let mut texts = Vec::new();
        for (from, x, y, to) in rows {
            pen.write(from, (*x, *y), 14, false, 0xf0f0f0);
            let mut x = *x as f32;
            let words = from.split(' ').map(|t| {
                let wide = pen.width(t, 14, false) as f32;
                let word = Word {
                    text: t.into(),
                    left: x,
                    right: x + wide,
                    top: *y as f32 - 10.0,
                    bottom: *y as f32
                        + if t.contains(['g', 'p', 'q', 'y']) {
                            3.0
                        } else {
                            0.0
                        },
                };
                x += wide + pen.width(" ", 14, false) as f32;
                word
            });
            let l = Line::of(words.collect()).unwrap();
            let b = Block {
                text: l.text.clone(),
                lines: vec![l],
                head: None,
            };
            texts.push((b, (!to.is_empty()).then(|| to.to_string())));
        }
        let before = pen.canvas.crop(&rect(0, 0, w, h)).unwrap();
        let after = draw(&before, &texts).unwrap();
        (before, after)
    }

    /// Густые иероглифы не должны превращать обычную строку в жирную, а заголовок жирный.
    #[test]
    fn dense_hieroglyphs_are_not_bold() {
        const YAHEI: &str = "Microsoft YaHei UI";
        let (w, h) = (640, 330);
        // Светлые буквы на тёмном выглядят толще.
        for (paper, ink) in [(255, 0x101010), (32, 0xececec)] {
            let mut c = Canvas::new(w, h).unwrap();
            c.pixels_mut().fill(paper);
            let rows = [
                ("森林咖啡馆", 30, 700),
                ("咖啡馆每天早上八点开门，晚上六点关门。", 22, 400),
                ("我们的蛋糕每天早上新鲜烘焙。", 22, 400),
                ("今天推荐苹果派和热巧克力。", 22, 400),
                ("周日咖啡馆不营业。", 22, 400),
            ];
            let mut texts = Vec::new();
            for (i, (s, size, weight)) in rows.into_iter().enumerate() {
                let y = 20 + i as i32 * 58;
                unsafe {
                    let font = make_font(YAHEI, size, weight);
                    let old = SelectObject(c.dc, font.into());
                    SetTextColor(c.dc, colorref(ink));
                    let t: Vec<u16> = s.encode_utf16().collect();
                    let _ = TextOutW(c.dc, 26, y, &t);
                    SelectObject(c.dc, old);
                    let _ = DeleteObject(font.into());
                }
                // Как и распознавание, обводим сами буквы.
                let dark =
                    |x: i32, y: i32| c.pixels()[((y * w + x) * 4) as usize].abs_diff(paper) > 95;
                let across = |y: i32| (0..w).any(|x| dark(x, y));
                let down = |x: i32| (y..y + 50).any(|y| dark(x, y));
                let word = Word {
                    text: s.into(),
                    left: (0..w).find(|x| down(*x)).unwrap() as f32,
                    right: (0..w).rev().find(|x| down(*x)).unwrap() as f32 + 1.0,
                    top: (y..y + 50).find(|y| across(*y)).unwrap() as f32,
                    bottom: (y..y + 50).rev().find(|y| across(*y)).unwrap() as f32 + 1.0,
                };
                let l = Line::of(vec![word]).unwrap();
                let b = Block {
                    text: l.text.clone(),
                    lines: vec![l],
                    head: None,
                };
                texts.push((b, Some(format!("Translation {i}"))));
            }
            let shot = c.crop(&rect(0, 0, w, h)).unwrap();
            let (plan, _) = arrange(&shot, &texts).unwrap();
            let bold: Vec<bool> = plan.items.iter().map(|i| i.bold).collect();
            assert_eq!(bold, [true, false, false, false, false], "{paper}");
        }
    }

    #[test]
    fn neighbours_are_not_overwritten() {
        let long = "Очень длинный перевод короткого сообщения, который не помещается в одну строку";
        let noise = |x: i32, y: i32| [(x / 3 + 20) as u8, (y / 2 + 10) as u8, ((x ^ y) & 31) as u8];
        // Строки игрового чата идут вплотную, и вторая не переводится: она должна уцелеть.
        let rows = [
            ("A message to all", 12, 60, long),
            ("Second message", 12, 78, ""),
        ];
        let (a, b) = page(noise, &rows);
        for y in 67..82 {
            for x in 12..100 {
                assert_eq!(pixel(&a, x, y), pixel(&b, x, y), "{x},{y}");
            }
        }
        // Между надписями в строке стоит чужой текст: через него писать нельзя.
        let rows = [
            ("Status", 12, 60, "Состояние соединения"),
            ("Big", 90, 60, ""),
            ("Active", 150, 60, "Включено"),
        ];
        let (a, b) = page(|_, _| [40, 40, 40], &rows);
        for y in 45..66 {
            for x in 88..112 {
                assert_eq!(pixel(&a, x, y), pixel(&b, x, y), "{x},{y}");
            }
        }
    }

    #[test]
    fn menu_words_move_apart_together() {
        let rows = [
            ("File", 12, 40, "Файл"),
            ("Edit", 57, 40, "Правка"),
            ("View", 102, 40, "Вид"),
            ("Tools", 152, 40, "Инструменты"),
            ("Help", 206, 40, "Справка"),
        ];
        let (_, b) = page(|_, _| [40, 40, 40], &rows);
        // Крайняя правая точка: при полном кегле строка заметно длиннее исходной.
        let lit = |x: &i32| (28..46).any(|y| light(pixel(&b, *x, y)) > 150);
        let last = (0..b.w).rev().find(lit).unwrap();
        let pen = Pen::new(10, 10).unwrap();
        let words: i32 = rows.iter().map(|r| pen.width(r.3, 14, false)).sum();
        assert!(last > 12 + words + 40, "{last} {words}");
    }

    #[test]
    fn a_long_cell_stays_in_its_column() {
        let rows = [
            ("Invoice 12", 12, 40, "Счёт 12"),
            ("Waiting for approval from manager", 150, 40, "Ожидает"),
            ("Active", 150, 70, "Действует"),
        ];
        let (_, b) = page(|_, _| [40, 40, 40], &rows);
        let lit = |x: &i32| (28..46).any(|y| light(pixel(&b, *x, y)) > 150);
        let first = (110..b.w).find(lit).unwrap();
        assert!((148..=154).contains(&first), "{first}");
    }

    #[test]
    fn chat_lines_keep_their_left_edge() {
        let noise = |x: i32, y: i32| [(x / 3 + 20) as u8, (y / 2 + 10) as u8, ((x ^ y) & 31) as u8];
        let rows = [
            ("Hello there my friends", 150, 40, "Привет"),
            ("Yes", 150, 64, "Да, конечно, всегда"),
        ];
        let (_, b) = page(noise, &rows);
        let first = |y0: i32, y1: i32| {
            let lit = |x: &i32| (y0..y1).any(|y| light(pixel(&b, *x, y)) > 200);
            (0..b.w).find(lit).unwrap()
        };
        assert!((148..=153).contains(&first(30, 44)), "{}", first(30, 44));
        assert!((148..=153).contains(&first(54, 68)), "{}", first(54, 68));
    }

    /// Рисует строку, заменяет её и смотрит, что стало со снимком.
    fn replaced(back: u32, ink: u32, to: &str) -> (Shot, Shot, RECT) {
        let mut pen = Pen::new(420, 90).unwrap();
        let all = rect(0, 0, 420, 90);
        pen.canvas.pix().fill(&all, back);
        // Кнопка, за края которой выходить нельзя.
        pen.canvas
            .pix()
            .round_frame(&rect(20, 15, 200, 50), 0.0, 2.0, 0x808080);
        pen.write("Save all files", (40, 46), 18, false, ink);
        let before = pen.canvas.crop(&all).unwrap();
        let mut x = 40.0;
        let words = "Save all files".split(' ').map(|w| {
            let wide = pen.width(w, 18, false) as f32;
            let word = Word {
                text: w.into(),
                left: x,
                right: x + wide,
                top: 33.0,
                bottom: 46.0,
            };
            x += wide + pen.width(" ", 18, false) as f32;
            word
        });
        let blocks = gather(
            &[Line::of(words.collect()).unwrap()],
            |_| [0; 3],
            |_, _| false,
        );
        assert_eq!(blocks.len(), 1);
        let after = draw(&before, &[(blocks[0].clone(), Some(to.into()))]).unwrap();
        (before, after, rect(22, 17, 196, 46))
    }

    #[test]
    fn text_is_replaced_inside_the_button() {
        for (back, ink) in [
            (0xffffff, 0x202020),
            (0x2b2b2b, 0xf0f0f0),
            (0x0067c0, 0xffffff),
        ] {
            for to in [
                "Да",
                "Сохранить все файлы",
                "Сохранить совершенно все открытые сейчас файлы в эту папку",
            ] {
                let (a, b, button) = replaced(back, ink, to);
                assert_eq!((a.w, a.h), (b.w, b.h));
                let (mut changed, mut inked) = (0, 0);
                for y in 0..a.h {
                    for x in 0..a.w {
                        let (p, q) = (pixel(&a, x, y), pixel(&b, x, y));
                        assert_eq!(b.px[((y * b.w + x) * 4 + 3) as usize], 255);
                        if p != q {
                            changed += 1;
                            let inside = x >= button.left
                                && x < button.right
                                && y >= button.top
                                && y < button.bottom;
                            assert!(inside, "{to}: {x},{y}");
                        }
                        let want = [ink & 255, (ink >> 8) & 255, (ink >> 16) & 255];
                        // Тонкие линии мелкого шрифта до полного цвета не доходят.
                        if distance(q, want.map(|v| v as u8)) < 260 {
                            inked += 1;
                        }
                    }
                }
                assert!(changed > 100 && inked > 10, "{to}: {changed} {inked}");
            }
        }
    }

    #[test]
    fn nothing_to_replace_changes_nothing() {
        let s = Shot::new(40, 30, [10, 20, 30, 255].repeat(1200));
        assert!(draw(&s, &[]).unwrap().px == s.px);
        let block = |l, r, t, b| {
            let w = Word {
                text: "Text".into(),
                left: l,
                right: r,
                top: t,
                bottom: b,
            };
            gather(&[Line::of(vec![w]).unwrap()], |_| [0; 3], |_, _| false).remove(0)
        };
        assert!(draw(&s, &[(block(5.0, 30.0, 5.0, 20.0), None)]).unwrap().px == s.px);
        // Место за краем снимка, пустое место и слишком длинный текст.
        for (l, r, t, b) in [
            (-20.0, 90.0, -5.0, 60.0),
            (100.0, 200.0, 100.0, 120.0),
            (3.0, 3.0, 4.0, 4.0),
            (0.0, 40.0, 0.0, 30.0),
        ] {
            let to = Some("Очень длинный перевод, которому здесь нет места".to_string());
            let got = draw(&s, &[(block(l, r, t, b), to)]).unwrap();
            assert_eq!((got.w, got.h), (40, 30));
        }
    }
}
