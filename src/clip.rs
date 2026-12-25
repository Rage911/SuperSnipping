//! Записанный фрагмент: кадры для показа в окне и сборка готового файла вместе с рисунком.

use crate::animate::Scene;
use crate::draw::Pix;
use crate::record::{GIF_SIDE, GifOut, Kind, Media, MovieReader, Mp4Out, video_size};
use crate::shot::Shot;
use crate::util::{rect, rh, rw};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;
use windows::Win32::Foundation::RECT;

type Res<T> = Result<T, String>;

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub struct Clip {
    pub w: i32,
    pub h: i32,
    pub length: Duration,
    pub kind: Kind,
    /// Первый кадр: его видно, пока запись открывается.
    pub poster: Shot,
    source: Source,
}

enum Source {
    /// Кадры без потерь во временном файле: из них потом собирается GIF.
    Frames(Store),
    /// Временный файл MP4.
    Movie(PathBuf),
}

impl Clip {
    pub fn frames(store: Store, length: Duration, poster: Shot) -> Clip {
        Clip {
            w: store.w,
            h: store.h,
            poster,
            length,
            kind: Kind::Gif,
            source: Source::Frames(store),
        }
    }

    pub fn movie(path: PathBuf, length: Duration, poster: Shot) -> Clip {
        Clip {
            w: poster.w,
            h: poster.h,
            poster,
            length,
            kind: Kind::Mp4,
            source: Source::Movie(path),
        }
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        if let Source::Movie(p) = &self.source {
            let _ = std::fs::remove_file(p);
        }
    }
}

// ---- Кадры во временном файле ----

/// Через столько кадров хранится полный, чтобы можно было быстро перейти к любому месту.
const KEY_EVERY: usize = 40;

struct Item {
    at: Duration,
    part: RECT,
    offset: u64,
    len: usize,
    full: bool,
}

pub struct Store {
    path: PathBuf,
    items: Vec<Item>,
    w: i32,
    h: i32,
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Пишет кадры: каждый хранит только то, что изменилось.
pub struct StoreWriter {
    store: Store,
    file: std::io::BufWriter<File>,
    offset: u64,
    last: Option<Shot>,
}

impl StoreWriter {
    pub fn new(path: PathBuf, w: i32, h: i32) -> Res<StoreWriter> {
        let file = File::create(&path).map_err(text)?;
        Ok(StoreWriter {
            store: Store {
                path,
                items: Vec::new(),
                w,
                h,
            },
            file: std::io::BufWriter::new(file),
            offset: 0,
            last: None,
        })
    }

    pub fn add(&mut self, shot: Shot, at: Duration) -> Res<()> {
        let all = rect(0, 0, shot.w, shot.h);
        let changed = match &self.last {
            None => Some(all),
            Some(l) => crate::record::changed(l, &shot),
        };
        let Some(part) = changed else {
            return Ok(());
        };
        let full = self.store.items.len().is_multiple_of(KEY_EVERY);
        let part = if full { all } else { part };
        let data = shot.part(&part).png()?;
        self.file.write_all(&data).map_err(text)?;
        self.store.items.push(Item {
            at,
            part,
            offset: self.offset,
            len: data.len(),
            full,
        });
        self.offset += data.len() as u64;
        self.last = Some(shot);
        Ok(())
    }

    pub fn finish(mut self) -> Res<Store> {
        self.file.flush().map_err(text)?;
        Ok(self.store)
    }
}

// ---- Чтение ----

/// Читает фрагмент кадр за кадром. Живёт в том потоке, где создан.
pub struct Reader {
    frame: Shot,
    from: From,
    /// Начало кадра, прочитанного последним.
    last: Option<Duration>,
    // Последним: вместе с ним может исчезнуть файл, а его нужно сначала закрыть.
    clip: Arc<Clip>,
}

enum From {
    Frames { file: File, next: usize },
    // Порядок полей важен: сначала закрывается файл, потом сами медиакомпоненты.
    Movie { movie: MovieReader, _media: Media },
}

impl Reader {
    pub fn open(clip: Arc<Clip>) -> Res<Reader> {
        let from = match &clip.source {
            Source::Frames(s) => From::Frames {
                file: File::open(&s.path).map_err(text)?,
                next: 0,
            },
            Source::Movie(p) => {
                let media = Media::start()?;
                let movie = MovieReader::open(p, clip.w, clip.h).map_err(|e| e.message())?;
                From::Movie {
                    movie,
                    _media: media,
                }
            }
        };
        let blank = vec![0; (clip.w * clip.h * 4) as usize];
        Ok(Reader {
            frame: Shot::new(clip.w, clip.h, blank),
            clip,
            from,
            last: None,
        })
    }

    pub fn frame(&self) -> &Shot {
        &self.frame
    }

    /// Когда наступит следующий кадр. `None`, если этот последний.
    pub fn next_at(&self) -> Option<Duration> {
        match (&self.from, &self.clip.source) {
            (From::Frames { next, .. }, Source::Frames(s)) => s.items.get(*next).map(|i| i.at),
            // Время следующего кадра видео заранее не узнать, но они идут ровно.
            _ => self.last.map(|t| t + Duration::from_secs(1) / MP4_FPS),
        }
    }

    /// Читает следующий кадр и возвращает время, с которого он виден. `None` в конце.
    pub fn next(&mut self) -> Res<Option<Duration>> {
        match (&mut self.from, &self.clip.source) {
            (From::Frames { file, next }, Source::Frames(s)) => {
                let Some(i) = s.items.get(*next) else {
                    return Ok(None);
                };
                *next += 1;
                let mut data = vec![0; i.len];
                file.seek(SeekFrom::Start(i.offset)).map_err(text)?;
                file.read_exact(&mut data).map_err(text)?;
                self.frame.put_part(&Shot::from_png(&data)?, &i.part);
                Ok(Some(i.at))
            }
            (From::Movie { movie, .. }, _) => {
                self.last = movie.next(&mut self.frame).map_err(|e| e.message())?;
                Ok(self.last)
            }
            _ => unreachable!("reader matches its clip"),
        }
    }

    /// Переходит к кадру, который виден в момент `at`, и возвращает его начало.
    pub fn seek(&mut self, at: Duration) -> Res<Duration> {
        let mut shown = Duration::ZERO;
        match (&mut self.from, &self.clip.source) {
            (From::Frames { next, .. }, Source::Frames(s)) => {
                let last = s.items.partition_point(|i| i.at <= at).max(1);
                let key = s.items[..last].iter().rposition(|i| i.full).unwrap_or(0);
                *next = key;
                for _ in key..last {
                    shown = self.next()?.unwrap_or(shown);
                }
            }
            (From::Movie { movie, .. }, _) => {
                movie.rewind(at).map_err(|e| e.message())?;
                // Кадры видео идут чаще, чем 1/20 секунды, поэтому такой точности хватает.
                let near = at.saturating_sub(Duration::from_millis(20));
                while let Some(t) = self.next()? {
                    shown = t;
                    if t >= near {
                        break;
                    }
                }
            }
            _ => unreachable!("reader matches its clip"),
        }
        Ok(shown)
    }
}

// ---- Готовый файл ----

const GIF_FPS: u32 = 12;
const EFFECT_FPS: u32 = 20;
const MP4_FPS: u32 = 30;

/// Чем закончилась сборка.
pub enum Made {
    /// Готово. Число это новый размер длинной стороны, если GIF пришлось уменьшить.
    Done(Option<i32>),
    Cancelled,
}

/// Собирает файл: кадры и поверх них рисунок. `limit` это предел размера GIF в байтах.
pub fn export(
    clip: &Arc<Clip>,
    scene: &Scene,
    limit: Option<usize>,
    to: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(u32),
) -> Res<Made> {
    match &clip.source {
        Source::Movie(p) if scene.is_empty() => {
            std::fs::copy(p, to).map_err(text)?;
            Ok(Made::Done(None))
        }
        Source::Movie(_) => export_mp4(clip, scene, to, cancel, progress),
        Source::Frames(_) => {
            let encode = |side: i32, limit| gif_at(clip, scene, side, limit, cancel, progress);
            let long = clip.w.max(clip.h);
            match fit_gif(long, limit, encode)? {
                Some((data, side)) => {
                    std::fs::write(to, data).map_err(text)?;
                    Ok(Made::Done(side))
                }
                None => Ok(Made::Cancelled),
            }
        }
    }
}

/// Что получилось из одной попытки собрать GIF.
pub enum Attempt {
    Fits(Vec<u8>),
    /// Не влезает; число это ожидаемый полный размер.
    TooBig(usize),
    Cancelled,
}

/// Готовый GIF и новая длинная сторона, если картинку пришлось уменьшить.
pub type Fitted = Option<(Vec<u8>, Option<i32>)>;

/// Подбирает размер картинки, при котором GIF укладывается в предел.
pub fn fit_gif(
    long: i32,
    limit: Option<usize>,
    encode: impl Fn(i32, Option<usize>) -> Res<Attempt>,
) -> Res<Fitted> {
    const SMALLEST: i32 = 160;
    let first = long.min(GIF_SIDE);
    let mut side = first;
    loop {
        // Мельче уже ничего не разобрать, поэтому дальше предел не соблюдаем.
        let limit = limit.filter(|_| side > SMALLEST);
        match encode(side, limit)? {
            Attempt::Fits(data) => return Ok(Some((data, (side < first).then_some(side)))),
            Attempt::Cancelled => return Ok(None),
            Attempt::TooBig(size) => {
                let k = (limit.unwrap_or(size) as f64 / size as f64).sqrt() * 0.93;
                side = ((side as f64 * k.clamp(0.3, 0.9)) as i32).max(SMALLEST);
            }
        }
    }
}

/// Буфер в памяти, размер которого видно снаружи, пока в него пишут.
#[derive(Clone, Default)]
pub struct Shared(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);

impl Shared {
    pub fn len(&self) -> usize {
        self.0.borrow().len()
    }
    pub fn take(&self) -> Vec<u8> {
        std::mem::take(&mut self.0.borrow_mut())
    }
}

impl Write for Shared {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Ожидаемый полный размер, если уже ясно, что предел будет превышен.
pub fn too_big(size: usize, done: f64, limit: Option<usize>) -> Option<usize> {
    let limit = limit?;
    // По самому началу судить рано: первый кадр всегда больше остальных.
    let guess = if done >= 0.3 {
        (size as f64 / done) as usize
    } else {
        size
    };
    (size > limit || guess > limit * 11 / 10).then_some(guess.max(size))
}

/// Размер, при котором длинная сторона равна `side`.
fn sized(w: i32, h: i32, side: i32) -> (i32, i32) {
    let k = (side as f64 / w.max(h) as f64).min(1.0);
    let f = |v: i32| ((v as f64 * k).round() as i32).max(1);
    (f(w), f(h))
}

fn gif_at(
    clip: &Arc<Clip>,
    scene: &Scene,
    side: i32,
    limit: Option<usize>,
    cancel: &AtomicBool,
    progress: &dyn Fn(u32),
) -> Res<Attempt> {
    let (w, h) = sized(clip.w, clip.h, side);
    let buf = Shared::default();
    let mut out = GifOut::new(buf.clone(), w, h)?;
    let fps = if scene.changes() { EFFECT_FPS } else { GIF_FPS };
    let mut stop = None;
    walk(clip, scene, (w, h), fps, cancel, |frame, at, done| {
        out.add(frame.clone(), at)?;
        progress((done * 100.0) as u32);
        stop = too_big(buf.len(), done, limit);
        Ok(stop.is_none())
    })?;
    if cancel.load(Relaxed) {
        return Ok(Attempt::Cancelled);
    }
    if stop.is_none() {
        out.flush(clip.length)?;
        drop(out);
        stop = limit.filter(|l| buf.len() > *l).map(|_| buf.len());
    }
    Ok(match stop {
        Some(size) => Attempt::TooBig(size),
        None => Attempt::Fits(buf.take()),
    })
}

fn export_mp4(
    clip: &Arc<Clip>,
    scene: &Scene,
    to: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(u32),
) -> Res<Made> {
    let _media = Media::start()?;
    let (w, h) = video_size(clip.w, clip.h);
    let mut out = Mp4Out::new(to, w, h).map_err(|e| e.message())?;
    walk(clip, scene, (w, h), MP4_FPS, cancel, |frame, at, done| {
        out.add(&frame.px, at).map_err(|e| e.message())?;
        progress((done * 100.0) as u32);
        Ok(true)
    })?;
    out.finish().map_err(|e| e.message())?;
    Ok(if cancel.load(Relaxed) {
        Made::Cancelled
    } else {
        Made::Done(None)
    })
}

/// Проходит по фрагменту с равным шагом и отдаёт кадры нужного размера с рисунком.
/// Останавливается, если `each` вернёт `false` или работу отменят.
fn walk(
    clip: &Arc<Clip>,
    scene: &Scene,
    size: (i32, i32),
    fps: u32,
    cancel: &AtomicBool,
    mut each: impl FnMut(&Shot, Duration, f64) -> Res<bool>,
) -> Res<()> {
    let (w, h) = size;
    let scene = scene.scaled(w as f32 / clip.w as f32, h as f32 / clip.h as f32);
    let mut reader = Reader::open(clip.clone())?;
    if reader.next()?.is_none() {
        return Err("empty clip".into());
    }
    let mut clean = reader.frame().resized(w, h);
    // Кадр, прочитанный заранее: его время ещё не наступило.
    let mut ahead = reader.next()?;
    let mut frame = clean.clone();
    let steps = (clip.length.as_secs_f64() * fps as f64).ceil().max(1.0) as u32;
    for i in 0..steps {
        if cancel.load(Relaxed) {
            return Ok(());
        }
        let at = Duration::from_secs(1) * i / fps;
        let mut new = false;
        while let Some(t) = ahead.filter(|t| *t <= at) {
            // Между чтением и показом кадра рисовать его ещё рано, поэтому берём по одному.
            let _ = t;
            clean = reader.frame().resized(w, h);
            new = true;
            ahead = reader.next()?;
        }
        if new || scene.changes() || i == 0 {
            frame.px.copy_from_slice(&clean.px);
            scene.draw(
                at,
                &mut Pix {
                    px: &mut frame.px,
                    w,
                    h,
                },
            );
        }
        if !each(&frame, at, (i + 1) as f64 / steps as f64)? {
            return Ok(());
        }
    }
    Ok(())
}

impl Shot {
    /// Копия прямоугольника.
    pub fn part(&self, r: &RECT) -> Shot {
        let mut px = Vec::with_capacity((rw(r) * rh(r) * 4) as usize);
        for y in r.top..r.bottom {
            let a = ((y * self.w + r.left) * 4) as usize;
            px.extend_from_slice(&self.px[a..a + (rw(r) * 4) as usize]);
        }
        Shot::new(rw(r), rh(r), px)
    }

    /// Кладёт кусок на его место.
    fn put_part(&mut self, from: &Shot, r: &RECT) {
        let n = (from.w * 4) as usize;
        for (y, row) in (r.top..r.bottom).zip(from.px.chunks_exact(n)) {
            let a = ((y * self.w + r.left) * 4) as usize;
            self.px[a..a + n].copy_from_slice(row);
        }
    }

    fn from_png(data: &[u8]) -> Res<Shot> {
        let mut r = png::Decoder::new(std::io::Cursor::new(data))
            .read_info()
            .map_err(text)?;
        let mut rgb = vec![0; r.output_buffer_size().ok_or("png")?];
        let i = r.next_frame(&mut rgb).map_err(text)?;
        let px = rgb
            .chunks_exact(3)
            .flat_map(|c| [c[2], c[1], c[0], 255])
            .collect();
        Ok(Shot::new(i.width as i32, i.height as i32, px))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::edit::{Mark, Tool};

    pub fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("supersnipping-clip-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d.join(name)
    }

    /// Кадр с узором, по которому едет квадрат.
    pub fn picture(i: i32) -> Shot {
        let (w, h) = (240, 160);
        let mut px = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let (bx, by) = (20 + i * 4, 40 + i * 2);
                let inside = x >= bx && x < bx + 30 && y >= by && y < by + 30;
                let c = if inside {
                    let on = ((x - bx) / 5 + (y - by) / 7) % 2 == 0;
                    if on { [255, 255, 255] } else { [200, 30, 30] }
                } else {
                    [60, 62, (40 + y / 8) as u8]
                };
                px.extend([c[0], c[1], c[2], 255]);
            }
        }
        Shot::new(w, h, px)
    }

    pub fn clip(name: &str, frames: i32) -> Arc<Clip> {
        let mut s = StoreWriter::new(temp(name), 240, 160).unwrap();
        for i in 0..frames {
            s.add(picture(i), Duration::from_millis(100) * i as u32)
                .unwrap();
        }
        let len = Duration::from_millis(100) * frames as u32;
        Arc::new(Clip::frames(s.finish().unwrap(), len, picture(0)))
    }

    #[test]
    fn stored_frames_come_back_exactly() {
        let c = clip("exact.tmp", 45);
        let mut r = Reader::open(c.clone()).unwrap();
        for i in 0..45 {
            assert_eq!(
                r.next().unwrap(),
                Some(Duration::from_millis(100) * i as u32)
            );
            assert!(r.frame().px == picture(i).px, "frame {i}");
        }
        assert_eq!(r.next().unwrap(), None);
        for i in [44, 3, 41, 39, 0, 20] {
            let at = Duration::from_millis(100 * i as u64 + 30);
            assert_eq!(r.seek(at).unwrap(), Duration::from_millis(100 * i as u64));
            assert!(r.frame().px == picture(i).px, "seek {i}");
        }
    }

    #[test]
    fn temporary_file_is_removed_with_the_clip() {
        let p = temp("gone.tmp");
        let c = clip("gone.tmp", 2);
        assert!(p.exists());
        drop(c);
        assert!(!p.exists());
    }

    fn arrow() -> Mark {
        let mut m = Mark::new(Tool::Arrow, 0x00e5ff, 1.0, true, (200.0, 20.0));
        m.extend((120.0, 90.0), false);
        m
    }

    #[test]
    fn gif_has_the_drawing_and_the_right_length() {
        let c = clip("export.tmp", 12);
        let to = temp("out.gif");
        let none = AtomicBool::new(false);
        let scene = Scene::steady(vec![arrow()]);
        let made = export(&c, &scene, None, &to, &none, &|_| {}).unwrap();
        assert!(matches!(made, Made::Done(None)));
        let data = std::fs::read(&to).unwrap();
        let mut d = gif::DecodeOptions::new().read_info(&data[..]).unwrap();
        assert_eq!((d.width(), d.height()), (240, 160));
        let mut total = 0;
        while let Some(f) = d.read_next_frame().unwrap() {
            total += f.delay as i32;
        }
        assert!((total - 120).abs() <= 5, "{total}");
        export(&c, &Scene::steady(vec![]), None, &to, &none, &|_| {}).unwrap();
        assert!(std::fs::read(&to).unwrap() != data);
        let stop = AtomicBool::new(true);
        let made = export(&c, &scene, None, &to, &stop, &|_| {}).unwrap();
        assert!(matches!(made, Made::Cancelled));
    }

    #[test]
    fn gif_is_shrunk_to_the_limit() {
        let c = clip("limit.tmp", 12);
        let (to, none) = (temp("small.gif"), AtomicBool::new(false));
        let scene = Scene::steady(vec![]);
        export(&c, &scene, None, &to, &none, &|_| {}).unwrap();
        let full = std::fs::metadata(&to).unwrap().len() as usize;
        let made = export(&c, &scene, Some(full * 7 / 10), &to, &none, &|_| {}).unwrap();
        let Made::Done(Some(side)) = made else {
            panic!("must shrink")
        };
        assert!((160..240).contains(&side), "{side}");
        let small = std::fs::metadata(&to).unwrap().len() as usize;
        assert!(small <= full * 7 / 10 || side == 160, "{small} of {full}");
    }
}
