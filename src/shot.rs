//! Снимок в памяти: пиксели BGRA сверху вниз, альфа всегда 255.

use std::path::Path;
use windows::Foundation::{PropertyType, PropertyValue};
use windows::Graphics::Imaging::{
    BitmapAlphaMode, BitmapEncoder, BitmapPixelFormat, BitmapPropertySet, BitmapTypedValue,
};
use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
use windows::Win32::Foundation::RECT;
use windows::core::{HSTRING, IInspectable};

#[derive(Clone)]
pub struct Shot {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Webp,
    Png,
    Jpeg,
}

impl Format {
    pub const ALL: [Format; 3] = [Format::Webp, Format::Png, Format::Jpeg];

    pub fn ext(self) -> &'static str {
        match self {
            Format::Webp => "webp",
            Format::Png => "png",
            Format::Jpeg => "jpg",
        }
    }

    /// Формат, который обещает имя файла.
    pub fn of(path: &Path) -> Option<Format> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        if ext == "jpeg" {
            return Some(Format::Jpeg);
        }
        Format::ALL.into_iter().find(|f| f.ext() == ext)
    }
}

/// Больше WebP не умеет.
const WEBP_MAX: i32 = 16383;

impl Shot {
    pub fn new(w: i32, h: i32, px: Vec<u8>) -> Shot {
        assert_eq!(px.len(), (w * h * 4) as usize);
        Shot { w, h, px }
    }

    /// Быстрый отпечаток картинки (FNV-1a по 8 байт).
    pub fn hash(&self) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64 ^ ((self.w as u64) << 32 | self.h as u64);
        for c in self.px.chunks(8) {
            let mut b = [0u8; 8];
            b[..c.len()].copy_from_slice(c);
            h = (h ^ u64::from_le_bytes(b)).wrapping_mul(0x0000_0100_0000_01b3);
            h ^= h >> 29;
        }
        h
    }

    /// PNG для буфера обмена и отправки: важнее скорость.
    pub fn png(&self) -> Result<Vec<u8>, String> {
        self.png_with(png::Compression::Fast)
    }

    fn png_with(&self, compression: png::Compression) -> Result<Vec<u8>, String> {
        let rgb: Vec<u8> = self
            .px
            .chunks_exact(4)
            .flat_map(|p| [p[2], p[1], p[0]])
            .collect();
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, self.w as u32, self.h as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(compression);
        let mut wr = enc.write_header().map_err(|e| e.to_string())?;
        wr.write_image_data(&rgb).map_err(|e| e.to_string())?;
        wr.finish().map_err(|e| e.to_string())?;
        Ok(out)
    }

    pub fn webp(&self) -> Result<Vec<u8>, String> {
        if self.w > WEBP_MAX || self.h > WEBP_MAX {
            return Err(format!("WebP: {}x{} > {WEBP_MAX}", self.w, self.h));
        }
        unsafe {
            let mut out: *mut u8 = std::ptr::null_mut();
            let n = libwebp_sys::WebPEncodeLosslessBGRA(
                self.px.as_ptr(),
                self.w,
                self.h,
                self.w * 4,
                &mut out,
            );
            if n == 0 || out.is_null() {
                return Err("WebP: encoder failed".into());
            }
            let v = std::slice::from_raw_parts(out, n).to_vec();
            libwebp_sys::WebPFree(out as *mut _);
            Ok(v)
        }
    }

    /// JPEG силами Windows. Цвет не прореживаем: иначе цветной текст на снимке расплылся бы.
    /// `quality` в процентах.
    pub fn jpeg(&self, quality: u8) -> Result<Vec<u8>, String> {
        const FULL_COLOR: u8 = 3;
        let encode = || -> windows::core::Result<Vec<u8>> {
            let options = BitmapPropertySet::new()?;
            let set = |name: &str, value: IInspectable, kind| {
                let v = BitmapTypedValue::Create(&value, kind)?;
                options.Insert(&HSTRING::from(name), &v).map(drop)
            };
            let part = PropertyValue::CreateSingle(quality as f32 / 100.0)?;
            set("ImageQuality", part, PropertyType::Single)?;
            let color = PropertyValue::CreateUInt8(FULL_COLOR)?;
            set("JpegYCrCbSubsampling", color, PropertyType::UInt8)?;
            let out = InMemoryRandomAccessStream::new()?;
            let id = BitmapEncoder::JpegEncoderId()?;
            let e = BitmapEncoder::CreateWithEncodingOptionsAsync(id, &out, &options)?.join()?;
            let (bgra, solid) = (BitmapPixelFormat::Bgra8, BitmapAlphaMode::Ignore);
            let (w, h) = (self.w as u32, self.h as u32);
            e.SetPixelData(bgra, solid, w, h, 96.0, 96.0, &self.px)?;
            e.FlushAsync()?.join()?;
            let size = out.Size()? as u32;
            let r = DataReader::CreateDataReader(&out.GetInputStreamAt(0)?)?;
            r.LoadAsync(size)?.join()?;
            let mut data = vec![0; size as usize];
            r.ReadBytes(&mut data)?;
            Ok(data)
        };
        encode().map_err(|e| format!("JPEG: {}", e.message()))
    }

    /// `quality` важно только для JPEG.
    pub fn save(&self, path: &Path, quality: u8) -> Result<(), String> {
        let data = match Format::of(path) {
            Some(Format::Webp) => self.webp()?,
            Some(Format::Jpeg) => self.jpeg(quality)?,
            _ => self.png_with(png::Compression::Balanced)?,
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, data).map_err(|e| e.to_string())
    }

    /// Уменьшает снимок усреднением так, чтобы длинная сторона была не больше `max`.
    pub fn fit(&self, max: i32) -> Shot {
        let long = self.w.max(self.h);
        if long <= max {
            return self.clone();
        }
        let nw = ((self.w as i64 * max as i64) / long as i64).max(1) as i32;
        let nh = ((self.h as i64 * max as i64) / long as i64).max(1) as i32;
        let mut px = vec![0; (nw * nh * 4) as usize];
        self.scale_into(&mut px, nw, nh, &crate::util::rect(0, 0, nw, nh));
        Shot::new(nw, nh, px)
    }

    /// Копирует прямоугольник из снимка такого же размера.
    pub fn copy_part(&mut self, from: &Shot, r: &RECT) {
        for y in r.top..r.bottom {
            let a = ((y * self.w + r.left) * 4) as usize;
            let b = ((y * self.w + r.right) * 4) as usize;
            self.px[a..b].copy_from_slice(&from.px[a..b]);
        }
    }

    pub fn resized(&self, w: i32, h: i32) -> Shot {
        let mut px = vec![0; (w * h * 4) as usize];
        self.scale_into(&mut px, w, h, &crate::util::rect(0, 0, w, h));
        Shot::new(w, h, px)
    }

    /// Рисует в `dst` уменьшенную до `nw` × `nh` копию, но только внутри прямоугольника `part`.
    /// Каждый пиксель считается одинаково при любом `part`, поэтому швов не бывает.
    pub fn scale_into(&self, dst: &mut [u8], nw: i32, nh: i32, part: &RECT) {
        let Some(part) = crate::util::intersect(part, &crate::util::rect(0, 0, nw, nh)) else {
            return;
        };
        if (nw, nh) == (self.w, self.h) {
            for y in part.top..part.bottom {
                let a = ((y * nw + part.left) * 4) as usize;
                let b = ((y * nw + part.right) * 4) as usize;
                dst[a..b].copy_from_slice(&self.px[a..b]);
            }
            return;
        }
        for y in part.top..part.bottom {
            let y0 = (y as i64 * self.h as i64 / nh as i64) as i32;
            let y1 = (((y + 1) as i64 * self.h as i64 / nh as i64) as i32).max(y0 + 1);
            for x in part.left..part.right {
                let x0 = (x as i64 * self.w as i64 / nw as i64) as i32;
                let x1 = (((x + 1) as i64 * self.w as i64 / nw as i64) as i32).max(x0 + 1);
                let mut s = [0u32; 3];
                for sy in y0..y1 {
                    for sx in x0..x1 {
                        let i = ((sy * self.w + sx) * 4) as usize;
                        s[0] += self.px[i] as u32;
                        s[1] += self.px[i + 1] as u32;
                        s[2] += self.px[i + 2] as u32;
                    }
                }
                let n = ((y1 - y0) * (x1 - x0)) as u32;
                let d = ((y * nw + x) * 4) as usize;
                dst[d] = ((s[0] + n / 2) / n) as u8;
                dst[d + 1] = ((s[1] + n / 2) / n) as u8;
                dst[d + 2] = ((s[2] + n / 2) / n) as u8;
                dst[d + 3] = 255;
            }
        }
    }

    /// Увеличивает вдвое с билинейным сглаживанием: мелкий текст так читается лучше.
    pub fn double(&self) -> Shot {
        let (nw, nh) = (self.w * 2, self.h * 2);
        let mut px = Vec::with_capacity((nw * nh * 4) as usize);
        let at = |x: i32, y: i32, c: usize| {
            let x = x.clamp(0, self.w - 1);
            let y = y.clamp(0, self.h - 1);
            self.px[((y * self.w + x) * 4) as usize + c] as u32
        };
        for y in 0..nh {
            // Центр нового пикселя лежит на четверть шага от центра старого.
            let (sy, dy) = (y / 2, if y % 2 == 0 { -1 } else { 1 });
            for x in 0..nw {
                let (sx, dx) = (x / 2, if x % 2 == 0 { -1 } else { 1 });
                for c in 0..3 {
                    let v = at(sx, sy, c) * 9
                        + at(sx + dx, sy, c) * 3
                        + at(sx, sy + dy, c) * 3
                        + at(sx + dx, sy + dy, c);
                    px.push(((v + 8) / 16) as u8);
                }
                px.push(255);
            }
        }
        Shot::new(nw, nh, px)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(w: i32, h: i32) -> Shot {
        let mut px = Vec::new();
        for y in 0..h {
            for x in 0..w {
                px.extend([(x * 7) as u8, (y * 11) as u8, ((x ^ y) * 5) as u8, 255]);
            }
        }
        Shot::new(w, h, px)
    }

    #[test]
    fn png_round_trip_is_lossless() {
        let s = sample(33, 17);
        let data = s.png().unwrap();
        let mut r = png::Decoder::new(std::io::Cursor::new(data))
            .read_info()
            .unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        let info = r.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (33, 17));
        for (a, b) in buf.chunks_exact(3).zip(s.px.chunks_exact(4)) {
            assert_eq!([a[0], a[1], a[2]], [b[2], b[1], b[0]]);
        }
    }

    #[test]
    fn webp_round_trip_is_lossless() {
        let s = sample(40, 21);
        let data = s.webp().unwrap();
        assert_eq!(&data[..4], b"RIFF");
        unsafe {
            let (mut w, mut h) = (0, 0);
            let p = libwebp_sys::WebPDecodeBGRA(data.as_ptr(), data.len(), &mut w, &mut h);
            assert!(!p.is_null());
            assert_eq!((w, h), (40, 21));
            assert_eq!(std::slice::from_raw_parts(p, s.px.len()), &s.px[..]);
            libwebp_sys::WebPFree(p as *mut _);
        }
    }

    /// Красные линии в одну точку на белом: на них потеря цвета видна сильнее всего.
    #[test]
    fn jpeg_keeps_thin_coloured_lines() {
        use windows::Graphics::Imaging::BitmapTransform;
        use windows::Graphics::Imaging::{BitmapDecoder, ColorManagementMode, ExifOrientationMode};
        use windows::Storage::Streams::DataWriter;
        let (w, h) = (64, 48);
        let mut px = [255u8, 255, 255, 255].repeat((w * h) as usize);
        for y in 0..h {
            for x in (0..w).step_by(5) {
                let i = ((y * w + x) * 4) as usize;
                px[i..i + 3].copy_from_slice(&[30, 20, 220]);
            }
        }
        let s = Shot::new(w, h, px);
        let data = s.jpeg(92).unwrap();
        assert_eq!(&data[..3], [0xff, 0xd8, 0xff]);
        // Ползунок действительно меняет размер.
        let size = |q| s.jpeg(q).unwrap().len();
        assert!(size(30) < size(60) && size(60) < data.len() && data.len() < size(100));
        let file = InMemoryRandomAccessStream::new().unwrap();
        let wr = DataWriter::CreateDataWriter(&file.GetOutputStreamAt(0).unwrap()).unwrap();
        wr.WriteBytes(&data).unwrap();
        wr.StoreAsync().unwrap().join().unwrap();
        let d = BitmapDecoder::CreateAsync(&file).unwrap().join().unwrap();
        let back = d
            .GetPixelDataTransformedAsync(
                BitmapPixelFormat::Bgra8,
                BitmapAlphaMode::Ignore,
                &BitmapTransform::new().unwrap(),
                ExifOrientationMode::IgnoreExifOrientation,
                ColorManagementMode::DoNotColorManage,
            )
            .unwrap()
            .join()
            .unwrap()
            .DetachPixelData()
            .unwrap();
        assert_eq!(back.len(), s.px.len());
        let worst = back
            .chunks_exact(4)
            .zip(s.px.chunks_exact(4))
            .flat_map(|(a, b)| (0..3).map(move |c| a[c].abs_diff(b[c])))
            .max();
        // С прореженным цветом здесь было бы больше сотни.
        assert!(worst.unwrap() < 40, "{worst:?}");
    }

    #[test]
    fn format_is_taken_from_the_file_name() {
        let of = |s: &str| Format::of(Path::new(s));
        assert_eq!(of("a.JPG"), Some(Format::Jpeg));
        assert_eq!(of("a.b.jpeg"), Some(Format::Jpeg));
        assert_eq!(of("a.webp"), Some(Format::Webp));
        assert_eq!((of("a.bmp"), of("a")), (None, None));
    }

    #[test]
    fn scaling_keeps_proportions_and_colour() {
        let flat = Shot::new(100, 50, [10, 20, 30, 255].repeat(5000));
        let small = flat.fit(20);
        assert_eq!((small.w, small.h), (20, 10));
        assert!(small.px.chunks_exact(4).all(|p| p == [10, 20, 30, 255]));
        let big = flat.double();
        assert_eq!((big.w, big.h), (200, 100));
        assert!(big.px.chunks_exact(4).all(|p| p == [10, 20, 30, 255]));
    }

    #[test]
    fn scaling_by_parts_gives_the_same_picture() {
        use crate::util::rect;
        let s = sample(101, 67);
        for (w, h) in [(40, 27), (101, 67)] {
            let mut whole = vec![0; (w * h * 4) as usize];
            s.scale_into(&mut whole, w, h, &rect(0, 0, w, h));
            let mut parts = vec![0; (w * h * 4) as usize];
            for r in [
                rect(-5, -5, 18, 90),
                rect(13, 0, 500, 9),
                rect(13, 9, 90, 90),
            ] {
                s.scale_into(&mut parts, w, h, &r);
            }
            assert!(whole == parts, "{w}x{h}");
        }
    }

    #[test]
    fn hash_sees_one_pixel() {
        let a = sample(50, 50);
        let mut b = a.clone();
        assert_eq!(a.hash(), b.hash());
        b.px[4001] ^= 1;
        assert_ne!(a.hash(), b.hash());
    }
}
