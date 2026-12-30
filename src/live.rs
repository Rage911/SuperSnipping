//! Живой перевод: следит за областью экрана и держит перевод поверх исходного текста.
//!
//! Один поток снимает и рисует кадры, другой читает и переводит, поэтому картинка не замирает.
//! Окон здесь нет: готовый кадр забирает тот, кому пришла весть о нём.

use crate::config::Config;
use crate::i18n::{T, t, tf};
use crate::inplace::{self, Plan, Rgb};
use crate::language::{self, Script, script};
use crate::local::{self, Translator};
use crate::ocr::{self, Block, Line};
use crate::shot::Shot;
use crate::util::{inflate, intersect, rect, rw};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::RECT;

/// Кадр с переводом.
pub struct View {
    /// Место на экране, с которого он снят.
    pub area: RECT,
    pub picture: Shot,
    /// Непрозрачность каждой точки слоя, который лежит поверх области: 255 там, где перевод.
    pub mask: Arc<Vec<u8>>,
}

pub enum News {
    /// Готов новый кадр.
    Frame,
    /// Чем занята программа или что не получилось; пустая строка убирает прежнее сообщение.
    Status(String, bool),
    /// Для этого языка нужна модель, а загружать её без спроса нельзя.
    Need(&'static str, String),
    /// Область прочитана, даже если переводить на ней нечего.
    Read,
}

/// Место для движка, который за время записи экрана могут сменить или выключить.
pub type Slot = Arc<Mutex<Option<Arc<Shared>>>>;

pub fn put(slot: &Slot, s: Option<Arc<Shared>>) {
    *lock(slot) = s;
}

/// Последний кадр нынешнего движка.
pub fn last(slot: &Slot) -> Option<Arc<View>> {
    let s = lock(slot).clone();
    s.and_then(|s| s.view())
}

/// Работающий живой перевод; останавливается, когда его отпускают.
pub struct Live(Arc<Shared>);

pub struct Shared {
    stop: Arc<AtomicBool>,
    area: Mutex<RECT>,
    view: Mutex<Option<Arc<View>>>,
    /// Языки, для которых модель разрешили загрузить.
    approved: Mutex<Vec<&'static str>>,
    /// Языки, модель которых не загрузилась: о них можно спросить снова.
    failed: Mutex<Vec<&'static str>>,
    /// Прочитать область заново, даже если на ней ничего не изменилось.
    again: AtomicBool,
    /// Отдавать все кадры, даже без перевода.
    always: bool,
}

/// Поток, упавший с замком в руках, не должен ронять остальные.
fn lock<X>(m: &Mutex<X>) -> MutexGuard<'_, X> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    pub fn view(&self) -> Option<Arc<View>> {
        lock(&self.view).clone()
    }
}

const TICK: Duration = Duration::from_millis(80);

impl Live {
    pub fn start(area: RECT, cfg: Config, tell: impl Fn(News) + Send + Clone + 'static) -> Live {
        let shared = Arc::new(Shared {
            stop: Arc::default(),
            area: Mutex::new(area),
            view: Mutex::default(),
            approved: Mutex::default(),
            failed: Mutex::default(),
            again: AtomicBool::new(false),
            always: cfg.live_in_window,
        });
        let (jobs, work) = channel::<Job>();
        let (done, answers) = channel();
        let (s, say) = (shared.clone(), tell.clone());
        std::thread::spawn(move || think(&s, cfg, &work, &done, &say));
        let s = shared.clone();
        std::thread::spawn(move || watch(&s, &jobs, &answers, &tell));
        Live(shared)
    }

    pub fn shared(&self) -> Arc<Shared> {
        self.0.clone()
    }

    pub fn view(&self) -> Option<Arc<View>> {
        self.0.view()
    }

    pub fn move_to(&self, area: RECT) {
        *lock(&self.0.area) = area;
    }

    /// Загрузить модель для этого языка разрешили.
    pub fn approve(&self, language: &'static str) {
        lock(&self.0.approved).push(language);
        self.0.again.store(true, Relaxed);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.0.stop.store(true, Relaxed);
        // Запись экрана могла ещё не кончиться, а этот перевод уже застыл.
        *lock(&self.0.view) = None;
    }
}

/// Снимок для чтения. Число это место, где его сняли: область могли уже передвинуть.
type Job = (u32, Shot);
type Texts = Vec<(Block, Option<String>)>;
/// `None` вместо текста: прочитать не получилось.
type Answer = (u32, Shot, Option<Texts>);

fn watch(s: &Shared, jobs: &Sender<Job>, answers: &Receiver<Answer>, tell: &impl Fn(News)) {
    let mut eye = Eye::default();
    let mut area = RECT::default();
    let (mut place, mut shown) = (0, false);
    // В окне картинка нужна и тогда, когда переводить на ней нечего.
    let always = s.always;
    while !s.stop.load(Relaxed) {
        let start = Instant::now();
        let now = *lock(&s.area);
        if now != area {
            area = now;
            eye = Eye::default();
            eye.always = always;
            place += 1;
        }
        let Ok(shot) = crate::capture::grab_quick(&area) else {
            std::thread::sleep(TICK * 4);
            continue;
        };
        while let Ok((from, shot, texts)) = answers.try_recv() {
            // Ответ о прежнем месте к новому не относится.
            match texts {
                _ if from != place => {}
                Some(t) => eye.learn(shot, t),
                None => eye.failed(),
            }
        }
        if s.again.swap(false, Relaxed) {
            eye.reread();
        }
        let step = eye.step(shot);
        if let Some(shot) = step.read {
            let _ = jobs.send((place, shot));
        }
        match step.view {
            Some((picture, mask)) => {
                let v = View {
                    area,
                    picture,
                    mask,
                };
                let mut slot = lock(&s.view);
                if s.stop.load(Relaxed) {
                    return;
                }
                *slot = Some(Arc::new(v));
                drop(slot);
                shown = true;
                tell(News::Frame);
            }
            None if shown && eye.empty() => {
                *lock(&s.view) = None;
                shown = false;
                tell(News::Frame);
            }
            None => {}
        }
        // Игре процессор нужнее: тяжёлые кадры рисуем реже.
        let spent = start.elapsed();
        std::thread::sleep(TICK.saturating_sub(spent).max(spent / 2));
    }
}

// ---- Глаза: где текст и не изменился ли он ----

/// Точка буквы: по таким точкам видно, стоит ли текст на месте.
struct Mark {
    x: i32,
    y: i32,
    c: Rgb,
    /// Номер слова: смена одного числа в длинной строке почти не меняет остальных точек.
    word: usize,
}

/// Кусочек слова шириной примерно в букву. По нему видно, что сменилась всего одна цифра.
struct Cell {
    ink: Rgb,
    /// Ближе этого к цвету букв бывают только сами буквы.
    close: i32,
    letters: Vec<(i32, i32, Rgb)>,
    /// Точки, где букв точно нет.
    paper: Vec<(i32, i32)>,
}

impl Cell {
    fn altered(&self, now: &Shot) -> bool {
        let at = |x: i32, y: i32| inplace::pixel(now, x, y);
        let lost = |p: &&(i32, i32, Rgb)| inplace::distance(at(p.0, p.1), p.2) >= 110;
        let come = |p: &&(i32, i32)| inplace::distance(at(p.0, p.1), self.ink) < self.close;
        let n = self.letters.iter().filter(lost).count() + self.paper.iter().filter(come).count();
        n >= 4 && n * 5 >= self.letters.len()
    }
}

/// Абзац на экране и его перевод.
struct Known {
    block: Block,
    to: Option<String>,
    marks: Vec<Mark>,
    cells: Vec<Cell>,
    /// Точки рядом с буквами, где цвет был другим. Когда всё вокруг становится одного цвета
    /// с буквами, текста там уже нет.
    rims: Vec<(i32, i32)>,
    ink: Rgb,
    /// Сколько кадров текст уже простоял на одном месте.
    age: u32,
    /// Какое-то слово выглядит иначе, и текст читают снова.
    suspect: bool,
}

/// Сколько точек одного слова запоминать.
const MARKS: usize = 8;
/// Столько точек должно совпасть, чтобы поверить в прокрутку.
const ENOUGH: usize = 14;
/// Доля точек на своих местах, при которой текст считается прежним.
const HOLD: f32 = 0.72;
/// Столько кадров подряд текст должен простоять, прежде чем его читать.
const CALM: u32 = 3;

impl Known {
    fn new(picture: &Shot, block: Block, to: Option<String>) -> Known {
        let (mut marks, mut rims) = (Vec::new(), Vec::new());
        let mut cells: Vec<Cell> = Vec::new();
        let mut first = [0; 3];
        for (n, l) in block.lines.iter().enumerate() {
            let ink = inplace::tone(picture, l);
            if n == 0 {
                first = ink;
            }
            let near = |x: i32, y: i32| inplace::distance(inplace::pixel(picture, x, y), ink);
            for w in &l.words {
                let word = marks.last().map_or(0, |m: &Mark| m.word + 1);
                let Some(r) = inside((w.left, w.top, w.right, w.bottom), picture) else {
                    continue;
                };
                let rows = r.top..r.bottom;
                let points = rows.flat_map(|y| (r.left..r.right).map(move |x| (x, y)));
                let mut all: Vec<(i32, i32)> = points.collect();
                all.sort_by_key(|p| near(p.0, p.1));
                // Тонкие буквы мелкого шрифта нарисованы полутонами, поэтому меряем от фона.
                let far = all.get(all.len() * 3 / 4).map_or(0, |p| near(p.0, p.1));
                let many = (rw(&r) as f32 / (l.em() * 0.5).max(4.0)).round().max(1.0) as i32;
                let from = cells.len();
                cells.extend((0..many).map(|_| Cell {
                    ink,
                    close: (far / 4).clamp(60, 135),
                    letters: Vec::new(),
                    paper: Vec::new(),
                }));
                for &(x, y) in &all {
                    let cell = &mut cells[from + ((x - r.left) * many / rw(&r)) as usize];
                    let d = near(x, y);
                    if d < (far / 2).max(80) {
                        cell.letters.push((x, y, inplace::pixel(picture, x, y)));
                    } else if d > (far * 3 / 4).max(150) {
                        cell.paper.push((x, y));
                    }
                }
                // У разноцветной строки точно такого цвета может не быть: берём самые похожие
                // точки.
                let close = all.iter().take_while(|p| near(p.0, p.1) < 80).count();
                let mut own = all[..close.max(all.len() / 25).min(all.len())].to_vec();
                own.sort_unstable_by_key(|p| (p.1, p.0));
                let step = (own.len() / MARKS).max(1);
                for (x, y) in own.into_iter().step_by(step).take(MARKS) {
                    let c = inplace::pixel(picture, x, y);
                    marks.push(Mark { x, y, c, word });
                    let around = [(3, 0), (-3, 0), (0, 3), (0, -3), (5, 0), (-5, 0)];
                    let around = around.map(|(dx, dy)| (x + dx, y + dy));
                    rims.extend(around.into_iter().find(|p| {
                        let there = p.0 >= 0 && p.1 >= 0 && p.0 < picture.w && p.1 < picture.h;
                        there && near(p.0, p.1) > 150
                    }));
                }
            }
        }
        // Слово другого цвета судим только по его точкам.
        cells.retain(|c| c.letters.len() > 4);
        Known {
            block,
            to,
            marks,
            cells,
            rims,
            ink: first,
            age: 0,
            suspect: false,
        }
    }

    /// Изменилось ли одно из слов, хотя строка в целом стоит на месте.
    fn altered(&self, now: &Shot) -> bool {
        let word = |w: &[Mark]| {
            let lost = |m: &&Mark| inplace::distance(inplace::pixel(now, m.x, m.y), m.c) >= 110;
            w.len() > 3 && w.iter().filter(lost).count() * 5 >= w.len() * 2
        };
        self.cells.iter().any(|c| c.altered(now))
            || self.marks.chunk_by(|a, b| a.word == b.word).any(word)
    }

    /// Текст тот же самый, до буквы: все его точки на месте.
    fn stands(&self, now: &Shot) -> bool {
        !self.marks.is_empty() && self.holds(now) && !self.altered(now)
    }

    /// Стоит ли текст на месте, если он сдвинулся на `dy`: сколько его точек совпало. `None`,
    /// если хотя бы часть ушла за край и судить не по чему.
    fn at(&self, now: &Shot, dy: i32) -> Option<(bool, usize)> {
        let mut same = 0;
        for m in &self.marks {
            let y = m.y + dy;
            if y < 0 || y >= now.h {
                return None;
            }
            // Сглаженные края букв чуть меняются вместе с фоном.
            same += (inplace::distance(inplace::pixel(now, m.x, y), m.c) < 110) as usize;
        }
        let differs = |p: &&(i32, i32)| {
            let y = (p.1 + dy).clamp(0, now.h - 1);
            inplace::distance(inplace::pixel(now, p.0, y), self.ink) > 90
        };
        let clear = self.rims.iter().filter(differs).count() * 2 >= self.rims.len();
        let held = clear && same as f32 >= self.marks.len() as f32 * HOLD;
        (!self.marks.is_empty()).then_some((held, same))
    }

    fn holds(&self, now: &Shot) -> bool {
        // Без единой точки судить не по чему: такой абзац уберёт следующее чтение.
        self.at(now, 0).is_none_or(|h| h.0)
    }

    /// Сдвигает абзац. `false`, если он хотя бы частично ушёл за край.
    fn shift(&mut self, dy: i32, h: i32) -> bool {
        let d = dy as f32;
        let lines = self.block.lines.iter_mut().chain(&mut self.block.head);
        let mut whole = true;
        for l in lines {
            for w in &mut l.words {
                (w.top, w.bottom) = (w.top + d, w.bottom + d);
            }
            (l.top, l.bottom) = (l.top + d, l.bottom + d);
            whole &= l.top >= -1.0 && l.bottom <= h as f32 + 1.0;
        }
        self.marks.iter_mut().for_each(|m| m.y += dy);
        self.rims.iter_mut().for_each(|p| p.1 += dy);
        for c in &mut self.cells {
            c.letters.iter_mut().for_each(|p| p.1 += dy);
            c.paper.iter_mut().for_each(|p| p.1 += dy);
            c.letters.retain(|p| p.1 >= 0 && p.1 < h);
            c.paper.retain(|p| p.1 >= 0 && p.1 < h);
        }
        whole && self.marks.iter().all(|m| m.y >= 0 && m.y < h)
    }

    fn places(&self) -> impl Iterator<Item = &Line> {
        self.block.lines.iter().chain(&self.block.head)
    }
}

fn inside((left, top, right, bottom): (f32, f32, f32, f32), s: &Shot) -> Option<RECT> {
    let r = RECT {
        left: left as i32,
        top: top as i32,
        right: right.ceil() as i32,
        bottom: bottom.ceil() as i32,
    };
    intersect(&r, &rect(0, 0, s.w, s.h))
}

/// Что делать после очередного кадра.
#[derive(Default)]
struct Step {
    /// Готовый кадр и непрозрачность слоя.
    view: Option<(Shot, Arc<Vec<u8>>)>,
    /// Этот снимок пора прочитать.
    read: Option<Shot>,
}

struct Eye {
    known: Vec<Known>,
    plan: Option<Plan>,
    mask: Arc<Vec<u8>>,
    /// Точки, занятые известным текстом: искать там новый незачем.
    taken: Vec<bool>,
    prev: Option<Shot>,
    /// Кадр, который читали последним: новое ищем в сравнении с ним.
    base: Option<Shot>,
    /// Сумма кадров с тех пор, как текст стоит на месте.
    sum: Vec<u32>,
    count: u32,
    /// Кадров подряд, на которых виден непрочитанный текст.
    fresh: u32,
    /// Есть что прочитать; ответа на прошлый снимок ещё нет.
    unread: bool,
    waiting: bool,
    /// Сколько кадров подряд картинка не менялась вовсе.
    quiet: u32,
    /// Сколько кадров ещё не читать: прошлая попытка не удалась.
    pause: u32,
    /// Сколько раз подряд прочитанное сразу же исчезало: так ведут себя надписи в самой игре.
    flops: u32,
    /// Сколько кадров прочитанное уже держится.
    steady: u32,
    /// Сколько кадров подряд какое-то слово выглядит иначе, чем при чтении.
    changed: u32,
    /// Читаем именно поэтому. Если текст окажется прежним, это было мигание.
    doubt: bool,
    /// Слово сменилось сразу же после чтения: успевать за ним бесполезно.
    hasty: bool,
    always: bool,
}

impl Default for Eye {
    fn default() -> Eye {
        Eye {
            known: Vec::new(),
            plan: None,
            mask: Arc::default(),
            taken: Vec::new(),
            prev: None,
            base: None,
            sum: Vec::new(),
            count: 0,
            fresh: 0,
            unread: true,
            waiting: false,
            quiet: 0,
            pause: 0,
            flops: 0,
            steady: 0,
            changed: 0,
            doubt: false,
            hasty: false,
            always: false,
        }
    }
}

impl Eye {
    /// Показывать нечего.
    fn empty(&self) -> bool {
        self.plan.is_none() && !self.always
    }

    fn reread(&mut self) {
        self.unread = true;
        self.count = 0;
    }

    /// Прочитанное сразу же исчезло или сменилось. Имена над головами и пятна, похожие на буквы,
    /// живут пару кадров: гоняться за ними значило бы читать без остановки.
    fn flop(&mut self) {
        self.flops = (self.flops + 1).min(4);
        self.pause = self.pause.max(3 << self.flops);
        self.steady = 0;
    }

    fn step(&mut self, now: Shot) -> Step {
        let still = self.prev.as_ref().is_some_and(|p| p.px == now.px);
        let mut redraw = !still;
        self.quiet = if still { self.quiet + 1 } else { 0 };
        self.pause = self.pause.saturating_sub(1);
        self.known.iter_mut().for_each(|k| k.age += 1);
        if !still && self.known.iter().any(|k| !k.holds(&now)) {
            let dy = self.scrolled(&now).unwrap_or(0);
            let (mut gone, mut old) = (false, false);
            // Вместе с чатом могла исчезнуть и строка: на новом месте её уже нет.
            self.known.retain_mut(|k| {
                let stays = (dy == 0 || k.shift(dy, now.h)) && k.holds(&now);
                gone |= !stays && k.to.is_some();
                if !stays || dy != 0 {
                    old |= k.age >= 8;
                    k.age = 0;
                }
                stays
            });
            (self.changed, self.doubt) = (0, false);
            if old {
                // Сдвинулся или пропал текст, который стоял на месте: это сам чат, и ждать незачем.
                (self.flops, self.pause) = (0, 0);
            } else if dy == 0 {
                self.flop();
            }
            if gone || dy != 0 {
                self.arrange(&now);
                self.reread();
            } else {
                self.occupy(&now);
                // Вместе с этой строкой могло смениться слово в другой, а дальше картинка
                // будет стоять: проверим её на следующем кадре.
                self.changed = 1;
            }
        } else if !self.unread && !self.waiting && (!still || self.changed > 0) {
            // Вспышка поверх текста длится один кадр, и читать из-за неё незачем.
            let mut youngest = None;
            for k in &mut self.known {
                k.suspect = k.altered(&now);
                if k.suspect {
                    youngest = Some(youngest.unwrap_or(k.age).min(k.age));
                }
            }
            self.changed = if youngest.is_some() {
                self.changed + 1
            } else {
                0
            };
            if self.changed > 1 {
                (self.changed, self.doubt) = (0, true);
                // Часы меняются раз в секунду, и за ними мы успеваем, а за десятыми долями нет.
                self.hasty = youngest.is_some_and(|a| a < 5);
                self.reread();
            }
        }
        if !self.unread && !self.waiting && self.pause == 0 {
            self.steady += 1;
            if self.steady > 25 {
                self.flops = 0;
            }
        }
        if !self.unread {
            // На ровном фоне после нового сообщения кадры снова одинаковы: первые из них тоже
            // нужно проверить.
            let new = self.quiet < 3 && self.new_text(&now);
            self.fresh = if new { self.fresh + 1 } else { 0 };
            if self.fresh > 1 {
                self.reread();
            }
        }
        redraw &= !self.empty();
        let mut step = Step::default();
        if self.unread {
            self.add(&now);
            // Неподвижной картинке усреднение ничего не даст, и ждать незачем.
            let calm = self.count >= CALM || still && self.count > 1;
            if !self.waiting && self.pause == 0 && calm {
                let mean = self.mean(&now);
                // Строка, которая появилась только что, в среднем почти не видна: её увидим
                // в сравнении с ним и прочитаем в следующий раз.
                self.base = Some(mean.clone());
                (self.unread, self.waiting, self.fresh) = (false, true, 0);
                step.read = Some(mean);
            }
        }
        if redraw {
            let picture = match &self.plan {
                Some(p) => p.paint(&now).ok(),
                None => Some(now.clone()),
            };
            step.view = picture.map(|p| (p, self.mask.clone()));
        }
        self.prev = Some(now);
        step
    }

    /// Насколько прокрутился весь текст, если он прокрутился.
    fn scrolled(&self, now: &Shot) -> Option<i32> {
        let mut best = (0, 0, 0);
        // Сначала прежнее место: если исчезла одна строка, остальные никуда не сдвигались.
        for dy in std::iter::once(0).chain((1..now.h).flat_map(|d| [-d, d])) {
            let (mut held, mut seen, mut points) = (0, 0, 0);
            for (own, same) in self.known.iter().filter_map(|k| k.at(now, dy)) {
                seen += 1;
                if own {
                    held += 1;
                    points += same;
                }
            }
            // На новом месте должен оказаться почти весь видимый текст, а не случайная строка.
            let enough = held * 4 >= seen * 3 && held * 3 >= self.known.len();
            if enough && points > ENOUGH && (held, points) > (best.0, best.1) {
                best = (held, points, dy);
            }
        }
        (best.2 != 0).then_some(best.2)
    }

    /// Появился ли текст там, где его не было. Его выдают резкие края, которые стоят на месте:
    /// у игры за ним края либо мягкие, либо движутся.
    fn new_text(&self, now: &Shot) -> bool {
        let (Some(prev), Some(base)) = (&self.prev, &self.base) else {
            return false;
        };
        let mut n = 0;
        for (i, taken) in self.taken.iter().enumerate().skip(2) {
            if *taken || (i as i32) % now.w < 2 {
                continue;
            }
            let at = |s: &Shot, i: usize| [s.px[i * 4], s.px[i * 4 + 1], s.px[i * 4 + 2]];
            let (a, b) = (at(now, i - 2), at(now, i));
            let edge = inplace::distance(a, b);
            // Строка, которая попала лишь в последние кадры среднего, видна на нём слабо, и
            // прочитать её не могли.
            n += (edge > 120
                && inplace::distance(a, at(prev, i - 2)) < 40
                && inplace::distance(b, at(prev, i)) < 40
                && inplace::distance(at(base, i - 2), at(base, i)) * 2 < edge)
                as usize;
        }
        n > 24
    }

    /// Прибавляет кадр к среднему. Буквы стоят на месте и остаются чёткими, а игра под ними
    /// смазывается, и текст читается надёжнее.
    fn add(&mut self, now: &Shot) {
        if self.count == 0 || self.sum.len() != now.px.len() {
            self.sum = vec![0; now.px.len()];
            self.count = 0;
        }
        if self.count > 11 {
            self.sum.iter_mut().for_each(|v| *v /= 2);
            self.count /= 2;
        }
        for (s, v) in self.sum.iter_mut().zip(&now.px) {
            *s += *v as u32;
        }
        self.count += 1;
    }

    fn mean(&self, now: &Shot) -> Shot {
        let n = self.count.max(1);
        let px = self.sum.iter().map(|v| ((v + n / 2) / n) as u8).collect();
        Shot::new(now.w, now.h, px)
    }

    /// Прочитать не получилось: пробуем ещё раз, но не сразу.
    fn failed(&mut self) {
        self.waiting = false;
        self.pause = 25;
        self.reread();
    }

    /// Пришёл прочитанный и переведённый текст.
    fn learn(&mut self, picture: Shot, texts: Texts) {
        self.waiting = false;
        let old = std::mem::take(&mut self.known);
        // Строку, которая никуда не делась, распознавание могло разок и пропустить.
        let near = |a: &Line, b: &Line| {
            a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
        };
        let lost = |k: &&Known| {
            let read = texts.iter().flat_map(|t| &t.0.lines);
            let mut both = read.flat_map(|b| k.block.lines.iter().map(move |a| (a, b)));
            !k.marks.is_empty() && k.holds(&picture) && !both.any(|(a, b)| near(a, b))
        };
        // А та, в которой что-то сменилось, со старым переводом остаться не может.
        let (lost, missed): (Vec<&Known>, Vec<&Known>) =
            old.iter().filter(lost).partition(|k| !k.altered(&picture));
        let missed = !missed.is_empty();
        let lost: Texts = lost
            .into_iter()
            .map(|k| (k.block.clone(), k.to.clone()))
            .collect();
        self.steady = 0;
        // Сменился ли на самом деле текст, из-за которого читали.
        let news = old.iter().filter(|k| k.suspect).any(|k| {
            let was = &k.block.text;
            let over = |b: &Block| b.lines.iter().any(|b| k.places().any(|a| near(a, b)));
            let now = texts.iter().map(|t| &t.0).filter(|b| over(b));
            now.map(|b| &b.text)
                .any(|now| ocr::numbers(was) != ocr::numbers(now) || !ocr::same_text(was, now))
        });
        for (block, to) in texts.into_iter().chain(lost) {
            // Тот же абзац на том же месте остаётся как был, чтобы перевод не дрожал.
            let same = old.iter().find(|k| {
                let (a, b) = (&k.block.lines[0], &block.lines[0]);
                let (was, now) = (&k.block.text, &block.text);
                // Если точки букв на месте, то и текст тот же, как бы он ни прочитался. Только
                // числам верим больше, чем точкам: восьмёрка так похожа на девятку.
                let stands = || ocr::numbers(was) == ocr::numbers(now) && k.stands(&picture);
                k.block.lines.len() == block.lines.len()
                    && (a.top - b.top).abs() < 3.0
                    && (a.left - b.left).abs() < 3.0
                    && (a.right - b.right).abs() < a.em() * 0.5
                    && (ocr::same_text(was, now) || stands())
            });
            let (block, to, age) = match same {
                Some(k) => {
                    // Новый перевод обычно точнее: к этому времени могло стать ясно, что это за
                    // язык. Но в этот раз строка могла прочитаться и хуже.
                    let (was, now) = (&k.block.text, &block.text);
                    let better = to.is_some() && (was == now || ocr::odd(now) < ocr::odd(was));
                    // Если слово на экране сменилось, прежний перевод уже неверен.
                    if better || !k.stands(&picture) {
                        (block, to, k.age)
                    } else {
                        (k.block.clone(), k.to.clone().or(to), k.age)
                    }
                }
                None => (block, to, 0),
            };
            let mut new = Known::new(&picture, block, to);
            new.age = age;
            self.known.push(new);
        }
        self.arrange(&picture);
        // Следующий кадр нужно нарисовать, даже если он не отличается от прошлого.
        self.prev = None;
        if std::mem::take(&mut self.doubt) {
            if news && !self.hasty {
                self.flops = 0;
            } else {
                // Слово только мигает или меняется слишком быстро: проверяем его всё реже.
                self.flop();
            }
        }
        if missed {
            self.flop();
            self.reread();
        }
    }

    /// Отмечает места, занятые известным текстом.
    fn occupy(&mut self, picture: &Shot) {
        let (w, h) = (picture.w, picture.h);
        let all = rect(0, 0, w, h);
        self.taken = vec![false; (w * h) as usize];
        for l in self.known.iter().flat_map(Known::places) {
            let r = inside((l.left, l.top, l.right, l.bottom), picture).map(|r| inflate(&r, 3));
            if let Some(r) = r.and_then(|r| intersect(&r, &all)) {
                for y in r.top..r.bottom {
                    let a = (y * w + r.left) as usize;
                    self.taken[a..a + rw(&r) as usize].fill(true);
                }
            }
        }
    }

    /// Заново раскладывает перевод по местам.
    fn arrange(&mut self, picture: &Shot) {
        let (w, h) = (picture.w, picture.h);
        self.occupy(picture);
        self.plan = None;
        if self.known.iter().any(|k| k.to.is_some()) {
            let texts: Texts = self
                .known
                .iter()
                .map(|k| (k.block.clone(), k.to.clone()))
                .collect();
            self.plan = inplace::plan(picture, &texts).ok();
        }
        let patches = self.plan.as_ref().map(Plan::patches).unwrap_or_default();
        self.mask = Arc::new(soft(&patches, w, h));
    }
}

/// Непрозрачность слоя: внутри мест с переводом полная, а к краю плавно сходит на нет. Кадр
/// под переводом чуть старше того, что вокруг, и без этого на бегу были бы видны углы.
fn soft(patches: &[RECT], w: i32, h: i32) -> Vec<u8> {
    const EDGE: i32 = 4;
    let mut out = vec![0u8; (w * h) as usize];
    for p in patches {
        let Some(r) = intersect(&inflate(p, EDGE), &rect(0, 0, w, h)) else {
            continue;
        };
        for y in r.top..r.bottom {
            let dy = (p.top - y).max(y - p.bottom + 1).max(0);
            for x in r.left..r.right {
                let dx = (p.left - x).max(x - p.right + 1).max(0);
                let v = (255 * (EDGE + 1 - dx.max(dy)) / (EDGE + 1)).clamp(0, 255) as u8;
                let o = &mut out[(y * w + x) as usize];
                *o = (*o).max(v);
            }
        }
    }
    out
}

// ---- Голова: прочитать и перевести ----

/// Переводчик с памятью: одно и то же сообщение видно на многих снимках подряд.
struct Mind {
    cfg: Config,
    known: Vec<(String, Option<String>)>,
    engines: HashMap<&'static str, Translator>,
    /// Сколько сообщений было на каждом языке: короткое «ок» считаем самым частым из них.
    seen: HashMap<&'static str, u32>,
}

/// Что вышло с одним абзацем.
enum Said {
    Ready(Option<String>),
    /// Нет модели для этого языка.
    Need(&'static str),
}

impl Mind {
    fn new(cfg: Config) -> Mind {
        Mind {
            cfg,
            known: Vec::new(),
            engines: HashMap::new(),
            seen: HashMap::new(),
        }
    }

    /// Язык сообщения и можно ли на это положиться.
    fn language(&mut self, text: &str) -> (&'static str, bool) {
        let text = &language::telling(text, self.cfg.target());
        if let Some(l) = language::sure(text) {
            *self.seen.entry(l).or_default() += 1;
            return (l, true);
        }
        // Короткую реплику понимаем на том языке, на котором здесь пишут чаще всего.
        let own = script(text);
        let alike = self.seen.iter().filter(|s| Some(Script::of(s.0)) == own);
        let usual = alike.max_by_key(|s| (*s.1, *s.0)).map(|s| *s.0);
        let guess = match own {
            Some(Script::Latin) => "en",
            _ => language::guess(text).unwrap_or("en"),
        };
        (usual.unwrap_or(guess), usual.is_some())
    }

    fn say(&mut self, text: &str, stop: &AtomicBool) -> Said {
        if script(text).is_none_or(|s| s == Script::Other) {
            return Said::Ready(None);
        }
        if let Some(k) = self.known.iter().find(|k| ocr::misread(&k.0, text)) {
            return Said::Ready(k.1.clone());
        }
        let (from, firm) = self.language(text);
        let to = self.cfg.target();
        let ready = if from == to {
            None
        } else {
            let Some(route) = local::route(from, to) else {
                return Said::Ready(None);
            };
            if !local::missing(&route).is_empty() {
                return Said::Need(from);
            }
            if !self.engines.contains_key(from) {
                // Больше трёх языков сразу бывает редко, а память у каждого своя.
                if self.engines.len() > 3 {
                    self.engines.clear();
                }
                match Translator::load(&route) {
                    Ok(e) => self.engines.insert(from, e),
                    Err(_) => return Said::Ready(None),
                };
            }
            let said = self.engines[from].message(text, stop);
            said.and_then(|s| inplace::worth(text, &s))
        };
        if self.known.len() > 400 {
            self.known.drain(..200);
        }
        // Догадку не запоминаем: когда станет ясно, на каком языке здесь пишут, она изменится.
        if firm {
            self.known.push((text.to_string(), ready.clone()));
        }
        Said::Ready(ready)
    }

    /// Читает снимок. Возвращает абзацы с переводом и языки, для которых нет моделей.
    fn read(
        &mut self,
        shot: &Shot,
        stop: &AtomicBool,
    ) -> Result<(Texts, Vec<&'static str>), String> {
        let lines = match ocr::read(shot, None) {
            Ok(Some(l)) => l,
            Ok(None) => return Err(t(T::ErrNoOcr).into()),
            Err(e) => return Err(format!("{}\n{}", t(T::ErrOcr), e.message())),
        };
        let mut need = Vec::new();
        let found = inplace::find(&lines, shot);
        // По первой короткой фразе языка не узнать, поэтому сначала смотрим на все.
        if self.seen.is_empty() {
            for b in &found {
                self.language(&b.text);
            }
        }
        let texts = found
            .into_iter()
            .map(|b| {
                let to = match self.say(&b.text, stop) {
                    Said::Ready(s) => s,
                    Said::Need(l) => {
                        if !need.contains(&l) {
                            need.push(l);
                        }
                        None
                    }
                };
                (b, to)
            })
            .collect();
        Ok((texts, need))
    }
}

fn think(
    s: &Arc<Shared>,
    cfg: Config,
    work: &Receiver<Job>,
    done: &Sender<Answer>,
    tell: &(impl Fn(News) + Send + Clone + 'static),
) {
    if !local::supported() {
        tell(News::Status(t(T::ErrCpu).into(), true));
        return;
    }
    let to = cfg.target();
    let auto = cfg.auto_download;
    let mut mind = Mind::new(cfg);
    // Языки, о которых уже спросили или модель которых уже загружается.
    let mut asked: Vec<&'static str> = Vec::new();
    let mut bad = false;
    while let Ok(mut job) = work.recv() {
        while let Ok(newer) = work.try_recv() {
            job = newer;
        }
        if s.stop.load(Relaxed) {
            return;
        }
        let (place, shot) = job;
        let (texts, need) = match mind.read(&shot, &s.stop) {
            Ok((t, need)) => {
                tell(News::Read);
                (Some(t), need)
            }
            Err(e) => {
                bad = true;
                tell(News::Status(e, true));
                (None, Vec::new())
            }
        };
        if bad && texts.is_some() {
            bad = false;
            tell(News::Status(String::new(), false));
        }
        if done.send((place, shot, texts)).is_err() {
            return;
        }
        let failed = std::mem::take(&mut *lock(&s.failed));
        asked.retain(|l| !failed.contains(l));
        // Пока человек отвечал, само сообщение могло уже исчезнуть, но разрешение в силе.
        for l in std::mem::take(&mut *lock(&s.approved)) {
            fetch(s.clone(), l, to, tell.clone());
        }
        for l in need
            .into_iter()
            .filter(|l| !asked.contains(l))
            .collect::<Vec<_>>()
        {
            if auto {
                asked.push(l);
                fetch(s.clone(), l, to, tell.clone());
            } else if let Some(route) = local::route(l, to) {
                asked.push(l);
                let mb = local::megabytes(&local::missing(&route));
                let name = crate::translate::name;
                let what = format!("{} → {}, {mb} {}", name(l), name(to), t(T::Megabytes));
                tell(News::Need(l, what));
            }
        }
    }
}

/// Загружает модель, не останавливая перевод с других языков.
fn fetch(s: Arc<Shared>, from: &'static str, to: &str, tell: impl Fn(News) + Send + 'static) {
    let Some(route) = local::route(from, to) else {
        return;
    };
    let missing = local::missing(&route);
    let mb = local::megabytes(&missing);
    std::thread::spawn(move || {
        let mut progress = |p: u32| {
            let what = format!("{p} %, {mb} {}", t(T::Megabytes));
            tell(News::Status(tf(T::LoadingModel, &what), false));
        };
        match local::download(&missing, &s.stop, &s.stop, &mut progress) {
            Ok(true) => {
                tell(News::Status(String::new(), false));
                s.again.store(true, Relaxed);
            }
            Ok(false) => {}
            Err(e) => {
                tell(News::Status(format!("{}\n{e}", t(T::ErrModel)), true));
                // Сеть могла пропасть ненадолго: чуть позже пробуем или спрашиваем снова.
                for _ in 0..150 {
                    if s.stop.load(Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
                lock(&s.failed).push(from);
                s.again.store(true, Relaxed);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::Canvas;
    use crate::ocr::Word;
    use crate::util::rh;
    use windows::Win32::Graphics::Gdi::DT_LEFT;

    const W: i32 = 360;
    const H: i32 = 200;
    const ROW: i32 = 24;

    /// Тёмная земля, которая едет вниз: у каждого кадра она своя.
    fn ground(n: i32) -> Canvas {
        let mut c = Canvas::new(W, H).unwrap();
        for (i, p) in c.pixels_mut().chunks_exact_mut(4).enumerate() {
            let (x, y) = (i as i32 % W, i as i32 / W - n * 9);
            let v = ((x / 5 * 31) ^ (y.div_euclid(4) * 57)) & 31;
            p.copy_from_slice(&[(20 + v) as u8, (28 + v) as u8, (24 + v / 2) as u8, 255]);
        }
        c
    }

    /// Чат: строки и высота первой из них.
    fn chat(n: i32, lines: &[&str], top: i32) -> Shot {
        let c = ground(n);
        let fonts = crate::draw::Fonts::new(110);
        for (i, s) in lines.iter().enumerate() {
            let r = rect(12, top + i as i32 * ROW, W - 12, ROW);
            c.text(s, &r, fonts.ui, 0xf0c8b8, DT_LEFT);
        }
        c.crop(&rect(0, 0, W, H)).unwrap()
    }

    /// Абзац там, где `chat` написал строку `i`.
    fn block(s: &str, i: i32, top: i32) -> Block {
        let y = (top + i * ROW) as f32;
        let wide = s.chars().count() as f32 * 7.0;
        let word = Word {
            text: s.into(),
            left: 13.0,
            right: 13.0 + wide,
            top: y + 6.0,
            bottom: y + 19.0,
        };
        Block {
            text: s.into(),
            lines: vec![Line::of(vec![word]).unwrap()],
            head: None,
        }
    }

    fn texts(lines: &[&str], top: i32) -> Texts {
        let v = lines.iter().enumerate();
        v.map(|(i, s)| (block(s, i as i32, top), Some(format!("Перевод {s}"))))
            .collect()
    }

    /// Крутит кадры, пока не попросят чтения. Возвращает снимок и число кадров.
    fn until_read(e: &mut Eye, from: i32, lines: &[&str], top: i32) -> (Shot, i32) {
        for n in from..from + 20 {
            if let Some(s) = e.step(chat(n, lines, top)).read {
                return (s, n - from + 1);
            }
        }
        panic!("nobody asked to read");
    }

    const CHAT: [&str; 4] = [
        "We need a healer now",
        "I can help you later",
        "Selling a good sword",
        "Meet me at the gates",
    ];

    #[test]
    fn standing_text_is_read_once() {
        let mut e = Eye::default();
        let (s, n) = until_read(&mut e, 0, &CHAT, 10);
        assert!(n <= CALM as i32, "{n}");
        assert!(e.empty());
        e.learn(s, texts(&CHAT, 10));
        // Земля едет, а текст стоит: читать снова нечего, но кадры рисуются.
        for n in 10..40 {
            let step = e.step(chat(n, &CHAT, 10));
            assert!(step.read.is_none(), "{n}");
            assert!(step.view.is_some(), "{n}");
        }
        assert_eq!(e.known.len(), 4);
        // На застывшей картинке рисовать заново незачем.
        e.step(chat(50, &CHAT, 10));
        assert!(e.step(chat(50, &CHAT, 10)).view.is_none());
    }

    #[test]
    fn scrolled_chat_keeps_its_translation() {
        let mut e = Eye::default();
        let (s, _) = until_read(&mut e, 0, &CHAT, 10);
        e.learn(s, texts(&CHAT, 10));
        e.step(chat(9, &CHAT, 10));
        // Чат поднялся на строку: первая ушла, снизу пришла новая.
        let now = [CHAT[1], CHAT[2], CHAT[3], "The boss is almost dead"];
        let step = e.step(chat(10, &now, 10));
        assert!(step.view.is_some());
        assert_eq!(e.known.len(), 3);
        // На следующих кадрах перевод тоже на месте, хотя новое ещё не прочитано.
        assert!(e.step(chat(11, &now, 10)).view.is_some());
        assert_eq!(e.known[0].block.text, CHAT[1]);
        assert!((e.known[0].block.lines[0].top - 16.0).abs() < 1.5);
        let (s, _) = until_read(&mut e, 12, &now, 10);
        e.learn(s, texts(&now, 10));
        assert_eq!(e.known.len(), 4);
    }

    #[test]
    fn new_line_and_vanished_text_are_noticed() {
        let mut e = Eye::default();
        let (s, _) = until_read(&mut e, 0, &CHAT[..2], 10);
        e.learn(s, texts(&CHAT[..2], 10));
        e.step(chat(9, &CHAT[..2], 10));
        let (s, n) = until_read(&mut e, 10, &CHAT[..3], 10);
        assert!(n < 8, "{n}");
        e.learn(s, texts(&CHAT[..3], 10));
        e.step(chat(30, &CHAT[..3], 10));
        // Чат погас.
        e.step(chat(31, &[], 10));
        assert!(e.empty() && e.known.is_empty());
    }

    /// Обычное окно: ровный фон, и кадры отличаются только текстом.
    #[test]
    fn new_line_on_a_plain_page_is_noticed() {
        let mut e = Eye::default();
        // Кадр 0 у земли всегда один и тот же.
        let page = |n: usize| chat(0, &CHAT[..n], 10);
        let read = |e: &mut Eye, n: usize| {
            (0..9)
                .find_map(|_| e.step(page(n)).read)
                .expect("nobody asked to read")
        };
        let s = read(&mut e, 2);
        e.learn(s, texts(&CHAT[..2], 10));
        for _ in 0..20 {
            assert!(e.step(page(2)).read.is_none());
        }
        let s = read(&mut e, 3);
        e.learn(s, texts(&CHAT[..3], 10));
        assert_eq!(e.known.len(), 3);
        // Распознавание разок пропустило строку, но она никуда не делась.
        e.reread();
        let s = read(&mut e, 3);
        let mut some = texts(&CHAT[..3], 10);
        some.remove(1);
        e.learn(s, some);
        assert_eq!(e.known.len(), 3);
        // Чтение не удалось: повтор будет, но не сразу.
        e.reread();
        let _ = read(&mut e, 3);
        e.failed();
        assert_eq!(e.known.len(), 3);
        let again = (0..40).position(|_| e.step(page(3)).read.is_some());
        assert!((20..30).contains(&again.unwrap()), "{again:?}");
    }

    /// Абзац с настоящими местами слов: так их даёт распознавание.
    fn measured(text: &str) -> Block {
        let fonts = crate::draw::Fonts::new(110);
        let wide = |s: &str| crate::draw::text_width(s, fonts.ui) as f32;
        let mut x = 12.0;
        let words = text.split(' ').map(|w| {
            let word = Word {
                text: w.into(),
                left: x,
                right: x + wide(w),
                top: 16.0,
                bottom: 29.0,
            };
            x += wide(w) + wide(" ");
            word
        });
        let l = Line::of(words.collect()).unwrap();
        Block {
            text: l.text.clone(),
            lines: vec![l],
            head: None,
        }
    }

    /// В длинной строке сменилась одна цифра или одно слово: перевод должен обновиться.
    #[test]
    fn a_small_change_is_read_again() {
        let pairs = [
            (
                "Enemies left in the tower: 38",
                "Enemies left in the tower: 71",
            ),
            (
                "Enemies left in the tower: 38",
                "Enemies left in the tower: 37",
            ),
            ("Boss respawns in 4:35", "Boss respawns in 4:34"),
            ("Lives left: 3", "Lives left: 8"),
            ("Lives left: 9", "Lives left: 8"),
            ("Lives left: 5", "Lives left: 6"),
            (
                "Meet the captain and his soldiers behind the tower",
                "Meet the captain and his soldiers behind the house",
            ),
        ];
        for (was, now) in pairs {
            let mut e = Eye::default();
            let (s, _) = until_read(&mut e, 0, &[was], 10);
            e.learn(s, vec![(measured(was), Some("old".into()))]);
            // Пока всё на месте, читать нечего, хотя земля под чатом бежит.
            for n in 10..60 {
                assert!(e.step(chat(n, &[was], 10)).read.is_none(), "{was}: {n}");
            }
            let (s, n) = until_read(&mut e, 60, &[now], 10);
            assert!(n < 8, "{now}: {n}");
            e.learn(s, vec![(measured(now), Some("new".into()))]);
            assert_eq!(e.known.len(), 1);
            assert_eq!(e.known[0].to.as_deref(), Some("new"), "{now}");
        }
    }

    /// Слово мигает, но текст тот же: читать его при каждой вспышке незачем.
    #[test]
    fn a_blinking_word_does_not_cause_endless_reading() {
        let mut e = Eye::default();
        let line = "Press ENTER to continue";
        let b = measured(line);
        let blink = (
            b.lines[0].words[1].left as i32,
            b.lines[0].words[1].right as i32,
        );
        let mut reads = 0;
        for n in 0..300 {
            let mut s = chat(n, &[line], 10);
            if n / 6 % 2 == 1 {
                for y in 10..34 {
                    for x in blink.0..blink.1 {
                        let i = ((y * W + x) * 4) as usize;
                        s.px[i..i + 3].iter_mut().for_each(|v| *v = *v / 2 + 10);
                    }
                }
            }
            if let Some(s) = e.step(s).read {
                reads += 1;
                e.learn(s, vec![(measured(line), Some("Нажмите ENTER".into()))]);
            }
        }
        assert!(reads < 14, "{reads}");
        assert_eq!(e.known.len(), 1);
    }

    /// Любая цифра на месте другой заметна и в мелком шрифте, где тонкие штрихи нарисованы
    /// полутонами.
    #[test]
    fn every_digit_differs_from_every_other() {
        use crate::draw::make_font;
        use windows::Win32::Foundation::SIZE;
        use windows::Win32::Graphics::Gdi::*;
        let (mut missed, mut seen) = (Vec::new(), 0);
        for (face, size) in [
            ("Segoe UI", 12),
            ("Segoe UI", 14),
            ("Arial", 13),
            ("Segoe UI", 18),
        ] {
            for (paper, ink) in [([28, 32, 24], 0xb8c8f0), ([250; 3], 0x202020)] {
                let font = make_font(face, size, 400);
                let draw = |digit: char| {
                    let mut c = Canvas::new(200, 40).unwrap();
                    for p in c.pixels_mut().chunks_exact_mut(4) {
                        p[..3].copy_from_slice(&paper);
                    }
                    let mut words = Vec::new();
                    let mut x = 10;
                    for w in ["Enemies".to_string(), "left:".into(), format!("2{digit}")] {
                        let t: Vec<u16> = w.encode_utf16().collect();
                        let mut wide = SIZE::default();
                        unsafe {
                            let old = SelectObject(c.dc, font.into());
                            SetBkMode(c.dc, TRANSPARENT);
                            SetTextColor(c.dc, windows::Win32::Foundation::COLORREF(ink));
                            let _ = GetTextExtentPoint32W(c.dc, &t, &mut wide);
                            let _ = TextOutW(c.dc, x, 8, &t);
                            SelectObject(c.dc, old);
                        }
                        words.push(Word {
                            text: w,
                            left: x as f32,
                            right: (x + wide.cx) as f32,
                            top: 8.0 + size as f32 * 0.3,
                            bottom: 8.0 + size as f32 * 1.1,
                        });
                        x += wide.cx + size / 3;
                    }
                    let l = Line::of(words).unwrap();
                    let b = Block {
                        text: l.text.clone(),
                        lines: vec![l],
                        head: None,
                    };
                    (c.crop(&rect(0, 0, 200, 40)).unwrap(), b)
                };
                let all: Vec<_> = ('0'..='9').map(draw).collect();
                for (i, (a, b)) in all.iter().enumerate() {
                    let k = Known::new(a, b.clone(), None);
                    assert!(k.stands(a));
                    for (j, (other, _)) in all.iter().enumerate().filter(|x| x.0 != i) {
                        seen += 1;
                        if !k.altered(other) {
                            missed.push(format!("{face} {size} {ink:x}: {i}>{j}"));
                        }
                    }
                }
                unsafe {
                    let _ = DeleteObject(font.into());
                }
            }
        }
        // Тройка и пятёрка в мелком шрифте иногда отличаются всего парой точек.
        let few = missed.len() * 100 <= seen;
        assert!(few, "{} из {seen}: {missed:?}", missed.len());
    }

    /// Десятые доли секунды меняются быстрее, чем их можно прочитать.
    #[test]
    fn a_racing_number_does_not_cause_endless_reading() {
        let mut e = Eye::default();
        let mut reads = 0;
        for n in 0..300 {
            let line = format!("Boss respawns in 4:{:02}", n / 2 % 60);
            if let Some(s) = e.step(chat(n, &[&line], 10)).read {
                reads += 1;
                e.learn(s, vec![(measured(&line), Some(format!("Босс {n}")))]);
            }
        }
        assert!(reads < 16, "{reads}");
        // А за секундами успеваем.
        let mut e = Eye::default();
        let mut late = 0;
        for n in 0..300 {
            let line = format!("Boss respawns in 4:{:02}", n / 12 % 60);
            if let Some(s) = e.step(chat(n, &[&line], 10)).read {
                e.learn(s, vec![(measured(&line), Some(line.clone()))]);
            }
            late += (n > 12 && e.known.first().and_then(|k| k.to.as_ref()) != Some(&line)) as i32;
        }
        assert!(late < 150, "{late}");
    }

    /// Исчезла одна строка, а в другой в тот же миг сменилась цифра, и дальше всё стоит.
    #[test]
    fn a_change_is_noticed_on_a_still_page() {
        let mut e = Eye::default();
        let was = ["Moves left: 7", "Waiting for opponent"];
        let (s, _) = until_read(&mut e, 0, &was, 10);
        let mut wait = block(was[1], 1, 10);
        wait.lines[0].words[0].right -= 20.0;
        e.learn(
            s,
            vec![(measured(was[0]), Some("old".into())), (wait, None)],
        );
        assert!(e.step(chat(0, &was, 10)).read.is_none());
        let now = chat(0, &["Moves left: 6"], 10);
        assert!((0..8).any(|_| e.step(now.clone()).read.is_some()));
    }

    /// Строка стоит на месте, но читается то лучше, то хуже.
    #[test]
    fn a_worse_reading_does_not_spoil_the_translation() {
        let mut e = Eye::default();
        let line = "Perfecto, nos vemos en la puerta";
        let said = |s: &str, to: &str| vec![(block(s, 0, 10), Some(to.to_string()))];
        let mut learn = |text: &str, to: &str| {
            e.learn(chat(0, &[line], 10), said(text, to));
            e.known[0].to.clone().unwrap()
        };
        assert_eq!(learn(line, "guess"), "guess");
        // Тот же текст, но теперь ясно, что это за язык.
        assert_eq!(learn(line, "good"), "good");
        assert_eq!(learn("Perfecto, nos vemos en la риегtа", "bad"), "good");
    }

    /// Имена над головами бегут вместе с игрой: читать их без остановки незачем.
    #[test]
    fn running_labels_do_not_cause_endless_reading() {
        let mut e = Eye::default();
        let mut reads = 0;
        for n in 0..200 {
            // Прочитать надпись можно, только пока она хоть немного стоит.
            let top = 10 + (n / 4 * 23) % 150;
            let label = chat(n, &["Lunaria the Brave"], top);
            if let Some(s) = e.step(label).read {
                reads += 1;
                let b = block("Lunaria the Brave", 0, top);
                e.learn(s, vec![(b, Some("Перевод".into()))]);
            }
        }
        assert!(reads < 12, "{reads}");
    }

    #[test]
    fn one_vanished_line_does_not_look_like_scrolling() {
        let mut e = Eye::default();
        let (s, _) = until_read(&mut e, 0, &CHAT, 10);
        e.learn(s, texts(&CHAT, 10));
        e.step(chat(9, &CHAT, 10));
        e.step(chat(10, &[CHAT[0], "", CHAT[2], CHAT[3]], 10));
        let left: Vec<&str> = e.known.iter().map(|k| k.block.text.as_str()).collect();
        assert_eq!(left, [CHAT[0], CHAT[2], CHAT[3]]);
        assert!((e.known[0].block.lines[0].top - 16.0).abs() < 0.1);
    }

    /// Загрузочный экран того же цвета, что и буквы: точки совпадают, но текста уже нет.
    #[test]
    fn text_drowned_in_its_own_colour_is_gone() {
        let mut e = Eye::default();
        let (s, _) = until_read(&mut e, 0, &CHAT, 10);
        e.learn(s, texts(&CHAT, 10));
        e.step(chat(9, &CHAT, 10));
        let flat = [0xb8, 0xc8, 0xf0, 255].repeat((W * H) as usize);
        e.step(Shot::new(W, H, flat));
        assert!(e.known.is_empty() && e.empty());
    }

    #[test]
    fn layer_covers_the_translation_and_fades_at_the_edges() {
        let m = soft(&[rect(20, 10, 30, 12)], 80, 40);
        let at = |x: i32, y: i32| m[(y * 80 + x) as usize];
        assert_eq!((at(20, 10), at(49, 21), at(35, 15)), (255, 255, 255));
        assert!(at(18, 15) > at(17, 15) && at(17, 15) > 0);
        assert_eq!((at(14, 15), at(35, 30), at(0, 0)), (0, 0, 0));
        assert!(
            soft(&[rect(-9, -9, 200, 200)], 80, 40)
                .iter()
                .all(|v| *v == 255)
        );
        assert_eq!(rh(&rect(0, 0, 1, 2)), 2);
    }

    /// Живой перевод готовых кадров из папки `SUPERSNIPPING_TEST_PLACE\frames`: по десять в
    /// секунду, чтение занимает три кадра. Модели лежат в `SUPERSNIPPING_TEST_LIVE`.
    #[test]
    #[ignore]
    fn recorded_frames_are_translated() {
        let dir = std::path::PathBuf::from(std::env::var("SUPERSNIPPING_TEST_PLACE").unwrap());
        let _ = std::fs::create_dir_all(dir.join("live"));
        let cfg = Config {
            target: "en".into(),
            ..Default::default()
        };
        let (mut eye, mut mind) = (Eye::default(), Mind::new(cfg));
        let stop = AtomicBool::new(false);
        let mut coming: Option<(usize, Shot, Texts)> = None;
        let (mut look, mut most, mut reads) = (Duration::ZERO, Duration::ZERO, 0);
        let mut n = 0;
        while let Ok(f) = std::fs::File::open(dir.join("frames").join(format!("f{n:03}.png"))) {
            let shot = crate::tests::png(f);
            if coming.as_ref().is_some_and(|c| c.0 <= n) {
                let (_, s, t) = coming.take().unwrap();
                eye.learn(s, t);
            }
            let a = Instant::now();
            let step = eye.step(shot);
            look += a.elapsed();
            most = most.max(a.elapsed());
            if let Some(s) = step.read {
                let a = Instant::now();
                let (t, need) = mind.read(&s, &stop).unwrap();
                reads += 1;
                println!("frame {n}: read in {:?}, need {need:?}", a.elapsed());
                for (b, to) in &t {
                    println!("    {:?} -> {to:?}", b.text);
                }
                coming = Some((n + 3, s, t));
            }
            if n % 6 == 0
                && let Some(v) = step.view
            {
                let name = format!("v{n:03}.png");
                v.0.save(&dir.join("live").join(name), 100).unwrap();
            }
            n += 1;
        }
        println!(
            "{n} frames, {reads} reads, mean {:?}, longest {most:?}",
            look / n as u32
        );
    }

    #[test]
    fn mind_remembers_and_does_not_guess() {
        let cfg = Config {
            target: "en".into(),
            ..Default::default()
        };
        let mut m = Mind::new(cfg);
        let stop = AtomicBool::new(false);
        // Английское переводить не нужно, а «gg» само по себе ни о каком языке не говорит.
        for s in ["Hello, how are you today?", "gg", "12:45", "안녕하세요"] {
            assert!(matches!(m.say(s, &stop), Said::Ready(None)), "{s}");
        }
        let sold = Some("Selling a sword for 25 gold".to_string());
        m.known
            .push(("Продам хороший меч за 25 золота".into(), sold.clone()));
        let said = |m: &mut Mind, s: &str| match m.say(s, &stop) {
            Said::Ready(s) => s,
            Said::Need(l) => Some(format!("need {l}")),
        };
        assert_eq!(said(&mut m, "Продам хороший меч за 25 зoлота"), sold);
        // Другое число это уже другое сообщение.
        assert_ne!(said(&mut m, "Продам хороший меч за 26 золота"), sold);
    }
}
