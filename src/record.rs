//! Запись области экрана: MP4 через кодировщик Windows или GIF.

use crate::capture::grab_frame;
use crate::clip::{Clip, StoreWriter};
use crate::draw::Canvas;
use crate::i18n::{T, t};
use crate::live::Slot;
use crate::shot::Shot;
use crate::util::{NewFile, rect, rh, rw};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{HALFTONE, SRCCOPY, SetStretchBltMode, StretchBlt};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::LoadLibraryW;
use windows::core::{HSTRING, Interface, Result, w as wide};

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Mp4,
    Gif,
}

impl Kind {
    pub fn ext(self) -> &'static str {
        match self {
            Kind::Mp4 => "mp4",
            Kind::Gif => "gif",
        }
    }
}

const FPS: u32 = 30;
const GIF_FPS: u32 = 12;

pub const GIF_SIDE: i32 = 1280;

pub struct Recorder {
    stop: Arc<AtomicBool>,
    /// Когда снят первый кадр. Пусто, пока поток ждёт диск и кодировщик.
    pub started: Arc<OnceLock<Instant>>,
}

pub struct Finished {
    pub clip: Clip,
    /// Запись остановилась сама, потому что достигла предела длины.
    pub limit: bool,
}

impl Recorder {
    /// Начинает запись в фоновом потоке. `done` вызывается из него же, когда всё готово.
    /// Пока запись не сохранили, она лежит во временной папке `dir`.
    pub fn start(
        area: RECT,
        kind: Kind,
        dir: PathBuf,
        longest: Option<Duration>,
        live: Slot,
        done: impl FnOnce(std::result::Result<Finished, String>) + Send + 'static,
    ) -> Recorder {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let started = Arc::new(OnceLock::new());
        let first = started.clone();
        let job = crate::app::Job::start();
        std::thread::spawn(move || {
            let name = NewFile {
                dir,
                base: "record".into(),
                ext: "tmp",
            };
            let res = name.create().map_err(|e| e.to_string()).and_then(|path| {
                let r = match kind {
                    Kind::Mp4 => record_movie(&area, &path, &flag, &first, live),
                    Kind::Gif => record_frames(&area, &path, &flag, &first, longest, live),
                };
                if r.is_err() {
                    let _ = std::fs::remove_file(&path);
                }
                r
            });
            done(res);
            drop(job);
        });
        Recorder { stop, started }
    }

    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
    }

    /// Запись ещё идёт, её не просили остановиться.
    pub fn active(&self) -> bool {
        !self.stop.load(Relaxed)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Медиакомпоненты Windows, включённые для одного потока.
pub struct Media(std::marker::PhantomData<*const ()>);

impl Media {
    pub fn start() -> std::result::Result<Media, String> {
        // В редакциях Windows N видеокомпонентов нет. Проверяем заранее, потому что первое же
        // обращение к отсутствующей библиотеке закрыло бы программу.
        let load = |name| unsafe { LoadLibraryW(name) }.is_ok();
        if !load(wide!("mfplat.dll")) || !load(wide!("mfreadwrite.dll")) {
            return Err(t(T::ErrNoMedia).into());
        }
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
                CoUninitialize();
                return Err(e.message());
            }
        }
        Ok(Media(std::marker::PhantomData))
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

/// Размер видео: чётный и в пределах того, что понимает кодировщик H.264.
pub fn video_size(w: i32, h: i32) -> (i32, i32) {
    let k = (4096.0 / w as f64).min(2304.0 / h as f64).min(1.0);
    let fit = |v: i32| (((v as f64 * k) as i32) & !1).max(64);
    (fit(w), fit(h))
}

type First = OnceLock<Instant>;

/// Снимает кадр. Живой перевод в снимок экрана не попадает, поэтому кладём его сами.
fn shoot(screen: &mut Canvas, area: &RECT, live: &Slot) {
    let _ = grab_frame(screen, area);
    if let Some(v) = crate::live::last(live) {
        crate::layer::cover(screen.pixels_mut(), area, &v);
    }
}

fn record_movie(
    area: &RECT,
    path: &Path,
    stop: &AtomicBool,
    first: &First,
    live: Slot,
) -> std::result::Result<Finished, String> {
    let _media = Media::start()?;
    let size = video_size(rw(area), rh(area));
    let r = mp4_session(area, path, size, stop, first, &live);
    let (length, poster) = r.map_err(|e| e.message())?;
    Ok(Finished {
        clip: Clip::movie(path.to_path_buf(), length, poster),
        limit: false,
    })
}

fn mp4_session(
    area: &RECT,
    path: &Path,
    size: (i32, i32),
    stop: &AtomicBool,
    first: &First,
    live: &Slot,
) -> Result<(Duration, Shot)> {
    let (sw, sh) = (rw(area), rh(area));
    let (w, h) = size;
    let mut out = Mp4Out::new(path, w, h)?;
    let mut screen = Canvas::new(sw, sh)?;
    let scaled = if (w, h) == (sw, sh) {
        None
    } else {
        Some(Canvas::new(w, h)?)
    };
    let shrink = w < sw - 1 || h < sh - 1;
    let step = Duration::from_secs(1) / FPS;
    let start = *first.get_or_init(Instant::now);
    let mut next = Duration::ZERO;
    let mut poster = None;
    let result = loop {
        let now = start.elapsed();
        if now < next {
            std::thread::sleep(next - now);
        }
        let at = start.elapsed();
        // Если компьютер не успевает, пропускаем кадры, а не копим отставание.
        next = (next + step).max(at);
        // Кадр мог не сняться из-за блокировки экрана: повторяем предыдущий.
        shoot(&mut screen, area, live);
        let frame = match &scaled {
            None => &screen,
            Some(c) if shrink => {
                unsafe {
                    SetStretchBltMode(c.dc, HALFTONE);
                    let _ = StretchBlt(c.dc, 0, 0, w, h, Some(screen.dc), 0, 0, sw, sh, SRCCOPY);
                }
                c
            }
            Some(c) => {
                screen.blit(c.dc, 0, 0, &rect(0, 0, sw, sh));
                c
            }
        };
        if poster.is_none() {
            poster = frame.crop(&rect(0, 0, w, h));
        }
        if let Err(e) = out.add(frame.pixels(), at) {
            break Err(e);
        }
        if stop.load(Relaxed) {
            break Ok(at + step);
        }
    };
    out.finish()?;
    Ok((result?, poster.expect("at least one frame was taken")))
}

/// Пишет MP4. Компоненты `Media` должны быть включены.
pub struct Mp4Out {
    writer: IMFSinkWriter,
    stream: u32,
    row: usize,
    size: usize,
}

unsafe fn video_type(format: &windows::core::GUID, w: i32, h: i32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, format)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, (w as u64) << 32 | h as u64)?;
        t.SetUINT64(&MF_MT_FRAME_RATE, (FPS as u64) << 32 | 1)?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
        Ok(t)
    }
}

impl Mp4Out {
    pub fn new(path: &Path, w: i32, h: i32) -> Result<Mp4Out> {
        unsafe {
            // Временный файл носит чужое расширение, поэтому формат называем явно.
            let mut attr = None;
            MFCreateAttributes(&mut attr, 1)?;
            if let Some(a) = &attr {
                a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
            }
            let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path), None, attr.as_ref())?;
            let out = video_type(&MFVideoFormat_H264, w, h)?;
            let rate = (w as u64 * h as u64 * FPS as u64 / 8).clamp(1_500_000, 24_000_000);
            out.SetUINT32(&MF_MT_AVG_BITRATE, rate as u32)?;
            let stream = writer.AddStream(&out)?;
            writer.SetInputMediaType(stream, &video_type(&MFVideoFormat_RGB32, w, h)?, None)?;
            writer.BeginWriting()?;
            Ok(Mp4Out {
                writer,
                stream,
                row: (w * 4) as usize,
                size: (w * h * 4) as usize,
            })
        }
    }

    /// Добавляет кадр BGRA, строки сверху вниз.
    pub fn add(&mut self, px: &[u8], at: Duration) -> Result<()> {
        unsafe {
            let buf = MFCreateMemoryBuffer(self.size as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            let dst = std::slice::from_raw_parts_mut(p, self.size);
            // RGB32 хранит строки снизу вверх.
            for (d, s) in dst
                .chunks_exact_mut(self.row)
                .zip(px.chunks_exact(self.row).rev())
            {
                d.copy_from_slice(s);
            }
            buf.Unlock()?;
            buf.SetCurrentLength(self.size as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buf)?;
            sample.SetSampleTime((at.as_nanos() / 100) as i64)?;
            sample.SetSampleDuration(10_000_000 / FPS as i64)?;
            self.writer.WriteSample(self.stream, &sample)
        }
    }

    pub fn finish(self) -> Result<()> {
        unsafe { self.writer.Finalize() }
    }
}

/// Читает MP4 кадр за кадром. Компоненты `Media` должны быть включены.
pub struct MovieReader {
    reader: IMFSourceReader,
    w: i32,
    h: i32,
    layout: Layout,
}

/// Как кадр NV12 лежит в памяти. Декодер дополняет его до размеров, кратных 16.
#[derive(Clone, Copy)]
struct Layout {
    /// Байтов в строке.
    stride: usize,
    /// Сколько строк яркости вместе с дополненными. За ними идут цвета, вдвое мельче.
    rows: usize,
    /// Где начинается видимая часть; оба числа чётные.
    x: usize,
    y: usize,
    /// Цвета записаны по стандарту BT.709, а не BT.601.
    hd: bool,
}

impl Layout {
    fn of(kind: &IMFMediaType, w: i32, h: i32) -> Layout {
        let mut area = MFVideoArea::default();
        let place = unsafe {
            let bytes = std::slice::from_raw_parts_mut(
                (&raw mut area).cast::<u8>(),
                size_of::<MFVideoArea>(),
            );
            kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None)
        };
        let (x, y) = match place {
            Ok(()) => (area.OffsetX.value.max(0), area.OffsetY.value.max(0)),
            Err(_) => (0, 0),
        };
        let size = unsafe { kind.GetUINT64(&MF_MT_FRAME_SIZE) }.unwrap_or(0);
        let (fw, fh) = ((size >> 32) as i32, size as u32 as i32);
        let stride = unsafe { kind.GetUINT32(&MF_MT_DEFAULT_STRIDE) };
        let matrix = unsafe { kind.GetUINT32(&MF_MT_YUV_MATRIX) };
        Layout {
            stride: stride.map_or(fw.max(w), |v| v as i32).max(0) as usize,
            rows: fh.max(h) as usize,
            x: (x & !1) as usize,
            y: (y & !1) as usize,
            // Стандарт обычно не назван. Тогда Windows выбирает его по высоте кадра.
            hd: match matrix {
                Ok(m) if m != 0 => m == MFVideoTransferMatrix_BT709.0 as u32,
                _ => h > 576,
            },
        }
    }
}

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

impl MovieReader {
    pub fn open(path: &Path, w: i32, h: i32) -> Result<MovieReader> {
        unsafe {
            // По расширению .tmp Windows не узнала бы формат, поэтому открываем файл потоком.
            let stream = MFCreateFile(
                MF_ACCESSMODE_READ,
                MF_OPENMODE_FAIL_IF_NOT_EXIST,
                MF_FILEFLAGS_NONE,
                &HSTRING::from(path),
            )?;
            if let Ok(a) = stream.cast::<IMFAttributes>() {
                let _ = a.SetString(&MF_BYTESTREAM_CONTENT_TYPE, wide!("video/mp4"));
            }
            let reader = MFCreateSourceReaderFromByteStream(&stream, None)?;
            let want = MFCreateMediaType()?;
            want.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            // Это родной формат декодера. Просить RGB можно, но Windows переводит в него
            // впятеро дольше, чем мы.
            want.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            reader.SetCurrentMediaType(VIDEO, None, &want)?;
            let got = reader.GetCurrentMediaType(VIDEO)?;
            let layout = Layout::of(&got, w, h);
            Ok(MovieReader {
                reader,
                w,
                h,
                layout,
            })
        }
    }

    pub fn next(&mut self, to: &mut Shot) -> Result<Option<Duration>> {
        unsafe {
            loop {
                let (mut flags, mut at, mut sample) = (0u32, 0i64, None);
                self.reader.ReadSample(
                    VIDEO,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut at),
                    Some(&mut sample),
                )?;
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    return Ok(None);
                }
                // Точные размеры декодер иногда узнаёт только по первым кадрам.
                if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                    let now = self.reader.GetCurrentMediaType(VIDEO)?;
                    self.layout = Layout::of(&now, self.w, self.h);
                }
                // Пустой ответ без конца файла бывает, например, при смене формата.
                let Some(sample) = sample else { continue };
                let buf = sample.ConvertToContiguousBuffer()?;
                let (mut p, mut len) = (std::ptr::null_mut(), 0);
                buf.Lock(&mut p, None, Some(&mut len))?;
                let src = std::slice::from_raw_parts(p, len as usize);
                let whole = copy_rows(src, self.layout, to, self.w, self.h);
                buf.Unlock()?;
                if !whole {
                    return Err(windows::core::Error::from(MF_E_INVALIDMEDIATYPE));
                }
                return Ok(Some(Duration::from_nanos(at.max(0) as u64 * 100)));
            }
        }
    }

    /// Переходит к опорному кадру перед `at`.
    pub fn rewind(&mut self, at: Duration) -> Result<()> {
        let at = PROPVARIANT::from((at.as_nanos() / 100) as i64);
        unsafe {
            self.reader
                .SetCurrentPosition(&windows::core::GUID::zeroed(), &at)
        }
    }
}

/// Переводит видимую часть кадра NV12 в BGRA. `false` значит, что кадр короче, чем обещано.
/// Кадр во весь экран одно ядро переводит до 15 мс, поэтому делим его на полосы.
fn copy_rows(src: &[u8], at: Layout, to: &mut Shot, w: i32, h: i32) -> bool {
    let (w, h) = (w as usize, h as usize);
    let bands = if w * h > 300_000 { 4 } else { 1 };
    // Высота полосы чётная: строка цвета общая для двух строк.
    let rows = h.div_ceil(bands).next_multiple_of(2);
    std::thread::scope(|s| {
        let work: Vec<_> = to
            .px
            .chunks_mut(rows * w * 4)
            .enumerate()
            .map(|(i, out)| s.spawn(move || copy_band(src, at, out, w, i * rows)))
            .collect();
        work.into_iter().all(|t| t.join().unwrap_or(false))
    })
}

fn copy_band(src: &[u8], at: Layout, to: &mut [u8], w: usize, top: usize) -> bool {
    // Доли цветов в 1/256: сколько V в красном, U и V в зелёном, U в синем.
    let (rv, gu, gv, bu) = if at.hd {
        (459, 55, 136, 541)
    } else {
        (409, 100, 208, 516)
    };
    // Вклад цвета в каждую точку строки. Он общий для двух строк, а простые циклы по точкам
    // процессор выполняет сразу по нескольку.
    let [mut tb, mut tg, mut tr] = [(); 3].map(|_| vec![0i32; w]);
    let mut line = vec![0u32; w];
    for (y, out) in (top..).zip(to.chunks_exact_mut(w * 4)) {
        let a = (at.y + y) * at.stride + at.x;
        let Some(light) = src.get(a..a + w) else {
            return false;
        };
        if y % 2 == 0 {
            let c = (at.rows + (at.y + y) / 2) * at.stride + at.x;
            // Цвет один на две точки, поэтому у нечётной ширины строка цвета длиннее.
            let Some(color) = src.get(c..c + w.next_multiple_of(2)) else {
                return false;
            };
            let tint = tb.chunks_mut(2).zip(tg.chunks_mut(2)).zip(tr.chunks_mut(2));
            for (((b, g), r), uv) in tint.zip(color.chunks_exact(2)) {
                let (u, v) = (uv[0] as i32 - 128, uv[1] as i32 - 128);
                b.fill(bu * u + 128);
                g.fill(128 - gu * u - gv * v);
                r.fill(rv * v + 128);
            }
        }
        let (b, g, r, line) = (&tb[..w], &tg[..w], &tr[..w], &mut line[..w]);
        for i in 0..w {
            let l = (light[i] as i32 - 16) * 298;
            let byte = |v: i32| (v >> 8).clamp(0, 255) as u32;
            line[i] = byte(l + b[i]) | byte(l + g[i]) << 8 | byte(l + r[i]) << 16 | 0xff00_0000;
        }
        for (p, v) in out.chunks_exact_mut(4).zip(&*line) {
            p.copy_from_slice(&v.to_le_bytes());
        }
    }
    true
}

/// Прямоугольник, в котором два кадра отличаются.
pub fn changed(a: &Shot, b: &Shot) -> Option<RECT> {
    let row = (a.w * 4) as usize;
    let (mut top, mut bottom, mut left, mut right) = (a.h, -1, a.w, -1);
    for (y, (ra, rb)) in
        a.px.chunks_exact(row)
            .zip(b.px.chunks_exact(row))
            .enumerate()
    {
        if ra == rb {
            continue;
        }
        top = top.min(y as i32);
        bottom = y as i32;
        let differs = |x: &i32| {
            let i = (*x * 4) as usize;
            ra[i..i + 4] != rb[i..i + 4]
        };
        if let Some(x) = (0..left).find(differs) {
            left = x;
        }
        if let Some(x) = (right + 1..a.w).rev().find(differs) {
            right = x;
        }
    }
    (bottom >= 0).then(|| rect(left, top, right - left + 1, bottom - top + 1))
}

/// Кадр с палитрой. Подбираем её только по видимым точкам: прозрачных бывает 99 %, и они
/// заняли бы почти все цвета.
fn indexed(w: u16, h: u16, dots: &[Option<[u8; 3]>]) -> gif::Frame<'static> {
    const CLEAR: u8 = 255;
    let mut index: HashMap<[u8; 3], u8> = HashMap::new();
    let mut palette = Vec::with_capacity(768);
    for c in dots.iter().flatten() {
        if index.len() > 255 {
            break;
        }
        let n = index.len();
        index.entry(*c).or_insert_with(|| {
            palette.extend(c);
            n as u8
        });
    }
    let quant = (index.len() > 255).then(|| {
        let seen: Vec<u8> = dots
            .iter()
            .flatten()
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect();
        // Чем меньше точек, тем тщательнее можно выбирать.
        let step = (seen.len() / 4 / 60_000).clamp(1, 20) as i32;
        index.clear();
        color_quant::NeuQuant::new(step, 255, &seen)
    });
    if let Some(q) = &quant {
        palette = q.color_map_rgb();
    }
    palette.resize(768, 0);
    let pixels: Vec<u8> = dots
        .iter()
        .map(|d| match (d, &quant) {
            (None, _) => CLEAR,
            (Some(c), None) => index[c],
            (Some(c), Some(q)) => *index
                .entry(*c)
                .or_insert_with(|| q.index_of(&[c[0], c[1], c[2], 255]) as u8),
        })
        .collect();
    gif::Frame::from_palette_pixels(w, h, pixels, palette, Some(CLEAR))
}

/// Пишет GIF, сохраняя в каждом кадре только то, что изменилось.
pub struct GifOut<W: std::io::Write> {
    enc: gif::Encoder<W>,
    /// Кадр ждёт следующего: только тогда известно, сколько его показывать.
    waiting: Option<gif::Frame<'static>>,
    last: Option<Shot>,
    /// Сколько сотых долей секунды уже показано. Считаем от начала записи,
    /// чтобы округление не ускоряло анимацию.
    shown: u64,
}

impl<W: std::io::Write> GifOut<W> {
    pub fn new(to: W, w: i32, h: i32) -> std::result::Result<Self, String> {
        let mut enc = gif::Encoder::new(to, w as u16, h as u16, &[]).map_err(|e| e.to_string())?;
        enc.set_repeat(gif::Repeat::Infinite)
            .map_err(|e| e.to_string())?;
        Ok(GifOut {
            enc,
            waiting: None,
            last: None,
            shown: 0,
        })
    }

    pub fn flush(&mut self, now: Duration) -> std::result::Result<(), String> {
        if let Some(mut f) = self.waiting.take() {
            let until = (now.as_millis() as u64 + 5) / 10;
            f.delay = until.saturating_sub(self.shown).clamp(2, 6500) as u16;
            self.shown += f.delay as u64;
            self.enc.write_frame(&f).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn add(&mut self, shot: Shot, now: Duration) -> std::result::Result<(), String> {
        let part = match &self.last {
            None => rect(0, 0, shot.w, shot.h),
            Some(prev) => match changed(prev, &shot) {
                Some(r) => r,
                // Ничего не изменилось: прошлый кадр просто покажут дольше.
                None => return Ok(()),
            },
        };
        self.flush(now)?;
        let (w, h) = (rw(&part), rh(&part));
        // `None` это точка, которая не изменилась. Она прозрачна: иначе у куска были бы чуть
        // другие цвета, чем вокруг.
        let mut dots = Vec::with_capacity((w * h) as usize);
        for y in part.top..part.bottom {
            for x in part.left..part.right {
                let i = ((y * shot.w + x) * 4) as usize;
                let same = self
                    .last
                    .as_ref()
                    .is_some_and(|l| l.px[i..i + 3] == shot.px[i..i + 3]);
                dots.push((!same).then_some([shot.px[i + 2], shot.px[i + 1], shot.px[i]]));
            }
        }
        let mut f = indexed(w as u16, h as u16, &dots);
        f.left = part.left as u16;
        f.top = part.top as u16;
        f.dispose = gif::DisposalMethod::Keep;
        self.waiting = Some(f);
        self.last = Some(shot);
        Ok(())
    }
}

fn record_frames(
    area: &RECT,
    path: &Path,
    stop: &AtomicBool,
    started: &First,
    longest: Option<Duration>,
    live: Slot,
) -> std::result::Result<Finished, String> {
    let text = |e: windows::core::Error| e.message().to_string();
    let mut screen = Canvas::new(rw(area), rh(area)).map_err(text)?;
    let all = rect(0, 0, screen.w, screen.h);
    let mut shoot = || {
        shoot(&mut screen, area, &live);
        screen
            .crop(&all)
            .expect("canvas is never empty")
            .fit(GIF_SIDE)
    };
    let first = shoot();
    let mut out = StoreWriter::new(path.to_path_buf(), first.w, first.h)?;
    let poster = first.clone();
    let step = Duration::from_secs(1) / GIF_FPS;
    let start = *started.get_or_init(Instant::now);
    out.add(first, Duration::ZERO)?;
    let mut next = step;
    let limit = loop {
        let now = start.elapsed();
        if now < next {
            std::thread::sleep(next - now);
        }
        let at = start.elapsed();
        next = (next + step).max(at);
        if stop.load(Relaxed) {
            break false;
        }
        if longest.is_some_and(|l| at >= l) {
            break true;
        }
        out.add(shoot(), at)?;
    };
    let length = start.elapsed();
    Ok(Finished {
        clip: Clip::frames(out.finish()?, length, poster),
        limit,
    })
}

/// Размер и длительность готового видео.
#[cfg(test)]
pub fn probe(path: &Path) -> Result<(u32, u32, f64)> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
        let r = MFCreateSourceReaderFromURL(&HSTRING::from(path), None)?;
        let first = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let size = r
            .GetNativeMediaType(first, 0)?
            .GetUINT64(&MF_MT_FRAME_SIZE)?;
        let mut end = 0i64;
        loop {
            let (mut flags, mut at, mut sample) = (0u32, 0i64, None);
            r.ReadSample(
                first,
                0,
                None,
                Some(&mut flags),
                Some(&mut at),
                Some(&mut sample),
            )?;
            if sample.is_none() {
                break;
            }
            end = end.max(at);
        }
        Ok(((size >> 32) as u32, size as u32, end as f64 / 1e7))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(w: i32, h: i32, c: u8) -> Shot {
        Shot::new(w, h, [c, c, c, 255].repeat((w * h) as usize))
    }

    #[test]
    fn video_size_is_even_and_limited() {
        assert_eq!(video_size(801, 603), (800, 602));
        assert_eq!(video_size(10, 10), (64, 64));
        let (w, h) = video_size(7680, 4320);
        assert!(w <= 4096 && h <= 2304 && w % 2 == 0 && h % 2 == 0);
    }

    #[test]
    fn finds_the_changed_part() {
        let a = flat(20, 10, 0);
        let mut b = a.clone();
        assert!(changed(&a, &b).is_none());
        for (x, y) in [(3, 2), (15, 7)] {
            b.px[((y * 20 + x) * 4) as usize] = 9;
        }
        assert_eq!(changed(&a, &b), Some(rect(3, 2, 13, 6)));
    }

    /// Маленькое цветное пятно на большом неизменном фоне не должно терять оттенки.
    #[test]
    fn small_changes_keep_their_colours() {
        let (w, h) = (300u16, 200u16);
        let dots: Vec<Option<[u8; 3]>> = (0..w as usize * h as usize)
            .map(|i| {
                let (x, y) = (i % w as usize, i / w as usize);
                (x < 30 && y < 30).then_some([(x * 8) as u8, (y * 8) as u8, 200])
            })
            .collect();
        // Средняя ошибка цвета на видимых точках.
        let error = |f: &gif::Frame| {
            let map = f.palette.as_ref().unwrap();
            let (mut sum, mut n) = (0u32, 0u32);
            for (d, &i) in dots.iter().zip(f.buffer.iter()) {
                assert_eq!(d.is_none(), Some(i) == f.transparent);
                if let Some(c) = d {
                    let at = i as usize * 3;
                    sum += (0..3)
                        .map(|k| map[at + k].abs_diff(c[k]) as u32)
                        .sum::<u32>();
                    n += 3;
                }
            }
            sum as f32 / n as f32
        };
        let ours = error(&indexed(w, h, &dots));
        let mut rgba: Vec<u8> = dots
            .iter()
            .flat_map(|d| d.map_or([0; 4], |c| [c[0], c[1], c[2], 255]))
            .collect();
        let plain = error(&gif::Frame::from_rgba_speed(w, h, &mut rgba, 20));
        assert!(ours < 6.0 && ours < plain, "{ours} vs {plain}");
    }

    #[test]
    fn gif_keeps_real_time() {
        let mut buf = Vec::new();
        {
            let mut out = GifOut::new(&mut buf, 8, 8).unwrap();
            for i in 0..120u64 {
                let at = Duration::from_micros(i * 1_000_000 / 12);
                out.add(flat(8, 8, i as u8), at).unwrap();
            }
            out.flush(Duration::from_secs(10)).unwrap();
        }
        let mut d = gif::DecodeOptions::new().read_info(&buf[..]).unwrap();
        let mut total = 0u32;
        while let Some(f) = d.read_next_frame().unwrap() {
            total += f.delay as u32;
        }
        assert_eq!(total, 1000);
    }

    #[test]
    fn gif_replays_the_same_picture() {
        let mut buf = Vec::new();
        let mut last = flat(30, 20, 200);
        {
            let mut out = GifOut::new(&mut buf, 30, 20).unwrap();
            out.add(last.clone(), Duration::ZERO).unwrap();
            out.add(last.clone(), Duration::from_millis(80)).unwrap();
            for x in 5..12 {
                last.px[((4 * 30 + x) * 4) as usize] = 10;
            }
            out.add(last.clone(), Duration::from_millis(500)).unwrap();
            out.flush(Duration::from_millis(700)).unwrap();
        }
        let mut o = gif::DecodeOptions::new();
        o.set_color_output(gif::ColorOutput::RGBA);
        let mut d = o.read_info(&buf[..]).unwrap();
        let mut screen = vec![0u8; 30 * 20 * 4];
        let mut delays = vec![];
        while let Some(f) = d.read_next_frame().unwrap() {
            delays.push(f.delay);
            for y in 0..f.height as usize {
                for x in 0..f.width as usize {
                    let s = (y * f.width as usize + x) * 4;
                    let t = ((y + f.top as usize) * 30 + x + f.left as usize) * 4;
                    if f.buffer[s + 3] != 0 {
                        screen[t..t + 4].copy_from_slice(&f.buffer[s..s + 4]);
                    }
                }
            }
        }
        assert_eq!(delays, [50, 20]);
        for (a, b) in screen.chunks_exact(4).zip(last.px.chunks_exact(4)) {
            assert_eq!([a[0], a[1], a[2]], [b[2], b[1], b[0]]);
        }
    }
}
