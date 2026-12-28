//! Reading a photo: what the camera wrote in it, how it looks, a small copy.

use std::ffi::OsStr;
use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

use exif::{In, Tag, Value};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, ImageReader, Limits};
use jiff::civil::DateTime;

use crate::tool;

const JPEG_QUALITY: u8 = 82;
/// For converting one picture.
const MOST_TIME: Duration = Duration::from_secs(120);
/// Enough for a 200-megapixel photo.
const MOST_MEMORY: u64 = 1 << 30;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Camera {
    pub make: Option<String>,
    pub model: Option<String>,
    pub time: Option<DateTime>,
    pub offset_minutes: Option<i32>,
    pub position: Option<(f64, f64)>,
    pub orientation: Option<u8>,
}

/// The EXIF data of a photo's bytes; empty when there is none.
pub fn camera(bytes: &[u8]) -> Camera {
    let mut reader = exif::Reader::new();
    reader.continue_on_error(true);
    let data = match reader.read_from_container(&mut Cursor::new(bytes)) {
        Ok(e) => e,
        Err(e) => match e.distill_partial_result(|_| {}) {
            Ok(e) => e,
            Err(_) => return Camera::default(),
        },
    };
    let field = |tag| data.get_field(tag, In::PRIMARY).map(|f| &f.value);
    let text = |tag| match field(tag)? {
        Value::Ascii(parts) => {
            let s = String::from_utf8_lossy(parts.first()?).into_owned();
            let s = s.trim_matches(|c: char| c == '\0' || c.is_whitespace());
            (!s.is_empty()).then(|| s.to_string())
        }
        _ => None,
    };
    let degrees = |tag, reference, negative: &str| {
        let Value::Rational(v) = field(tag)? else {
            return None;
        };
        let [d, m, s] = v.get(..3)?.try_into().ok()?;
        let [d, m, s]: [exif::Rational; 3] = [d, m, s];
        let v = d.to_f64() + m.to_f64() / 60.0 + s.to_f64() / 3600.0;
        let sign = if text(reference)?.eq_ignore_ascii_case(negative) {
            -1.0
        } else {
            1.0
        };
        v.is_finite().then_some(sign * v)
    };
    let position = degrees(Tag::GPSLatitude, Tag::GPSLatitudeRef, "S")
        .zip(degrees(Tag::GPSLongitude, Tag::GPSLongitudeRef, "W"))
        .filter(|(lat, lon)| {
            (*lat != 0.0 || *lon != 0.0) && lat.abs() <= 90.0 && lon.abs() <= 180.0
        });
    Camera {
        make: text(Tag::Make),
        model: text(Tag::Model),
        time: text(Tag::DateTimeOriginal)
            .or_else(|| text(Tag::DateTime))
            .and_then(|t| time(&t)),
        offset_minutes: text(Tag::OffsetTimeOriginal).and_then(|o| offset(&o)),
        position,
        orientation: field(Tag::Orientation)
            .and_then(|v| v.get_uint(0))
            .and_then(|n| u8::try_from(n).ok()),
    }
}

/// `2021:02:03 12:00:00`. Cameras without a set clock write zeros.
fn time(s: &str) -> Option<DateTime> {
    let (date, clock) = s.split_once(' ')?;
    let t = format!("{}T{}", date.replace(':', "-"), clock.trim())
        .parse::<DateTime>()
        .ok()?;
    (t.year() >= 1900).then_some(t)
}

/// `+05:30` as 330.
pub fn offset(s: &str) -> Option<i32> {
    let (sign, rest) = match s.strip_prefix('-') {
        Some(r) => (-1, r),
        None => (1, s.strip_prefix('+')?),
    };
    let (h, m) = rest.split_once(':')?;
    let (h, m): (i32, i32) = (h.parse().ok()?, m.parse().ok()?);
    (h <= 14 && m < 60).then_some(sign * (h * 60 + m))
}

/// The picture, the right way up.
pub fn open(path: &Path, bytes: &[u8], camera: &Camera) -> Result<DynamicImage, String> {
    match decode(bytes) {
        Ok(image) => Ok(upright(image, camera.orientation)),
        // HEIC, AVIF and camera raw formats, by a program that knows them.
        Err(own) => convert(path).map_err(|e| format!("{own}; {e}")),
    }
}

fn decode(bytes: &[u8]) -> Result<DynamicImage, String> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(MOST_MEMORY);
    reader.limits(limits);
    reader.decode().map_err(|e| e.to_string())
}

fn upright(mut image: DynamicImage, orientation: Option<u8>) -> DynamicImage {
    if let Some(o) = orientation.and_then(Orientation::from_exif) {
        image.apply_orientation(o);
    }
    image
}

fn convert(path: &Path) -> Result<DynamicImage, String> {
    let out = path.with_extension("converted.jpg");
    let (from, to) = (path.as_os_str(), out.as_os_str());
    let run = |program: &str, before: &[&str], between: &[&str]| {
        let mut args: Vec<&OsStr> = before.iter().map(OsStr::new).collect();
        args.push(from);
        args.extend(between.iter().map(OsStr::new));
        args.push(to);
        tool::run(program, &args, MOST_TIME)?;
        match out.is_file() {
            true => Ok(()),
            false => Err(format!("{program} made no picture")),
        }
    };
    let ffmpeg = || {
        run(
            "ffmpeg",
            &[
                "-nostdin",
                "-v",
                "error",
                "-y",
                // A "photo" can be a playlist that names other places.
                "-protocol_whitelist",
                "file",
                "-i",
            ],
            &["-frames:v", "1", "-q:v", "2"],
        )
    };
    if cfg!(target_os = "macos") {
        run("sips", &["-s", "format", "jpeg"], &["--out"])
            .or_else(|sips| ffmpeg().map_err(|e| format!("{sips}; {e}")))?;
    } else {
        ffmpeg()?;
    }
    let bytes = fs::read(&out).map_err(|e| e.to_string());
    let _ = fs::remove_file(&out);
    let bytes = bytes?;
    // The converter keeps or applies the orientation; its own output says.
    Ok(upright(decode(&bytes)?, camera(&bytes).orientation))
}

/// A JPEG that fits in a square of `side`, never enlarged.
pub fn small(image: &DynamicImage, side: u32) -> Result<Vec<u8>, String> {
    let small = if image.width() > side || image.height() > side {
        image.resize(side, side, FilterType::Triangle)
    } else {
        image.clone()
    };
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
        .encode_image(&small.to_rgb8())
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// A 64-bit hash of how a picture looks: which of its 64 slowest waves are
/// above their median. Size, format and small edits change few bits.
pub fn look(image: &DynamicImage) -> u64 {
    const N: usize = 32;
    const K: usize = 8;
    let grey = image
        .resize_exact(N as u32, N as u32, FilterType::Triangle)
        .to_luma32f();
    let wave =
        |k: usize, x: usize| (std::f32::consts::PI * (x as f32 + 0.5) * k as f32 / N as f32).cos();
    let mut slow = [0f32; K * K];
    for (i, v) in slow.iter_mut().enumerate() {
        // From wave 1: wave 0 is only the brightness.
        let (ky, kx) = (i / K + 1, i % K + 1);
        for (x, y, p) in grey.enumerate_pixels() {
            *v += p.0[0] * wave(kx, x as usize) * wave(ky, y as usize);
        }
    }
    let mut sorted = slow;
    sorted.sort_by(f32::total_cmp);
    let median = (sorted[K * K / 2 - 1] + sorted[K * K / 2]) / 2.0;
    // Waves a picture does not have are noise around zero; without a margin a
    // plain sky would hash to random bits.
    let margin = slow.iter().fold(0f32, |m, v| m.max(v.abs())) / 100.0;
    slow.iter().enumerate().fold(0, |bits, (i, v)| {
        bits | (u64::from(*v > median + margin) << i)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn drawn(seed: u32) -> DynamicImage {
        let mut im = RgbImage::from_pixel(400, 300, Rgb([40, 60, 90]));
        for i in 0..6u32 {
            let (cx, cy) = ((seed * 97 + i * 131) % 400, (seed * 53 + i * 71) % 300);
            for (x, y, p) in im.enumerate_pixels_mut() {
                if x.abs_diff(cx).pow(2) + y.abs_diff(cy).pow(2) < 45 * 45 {
                    *p = Rgb([(i * 40) as u8 + 50, 200, (seed * 60) as u8]);
                }
            }
        }
        DynamicImage::ImageRgb8(im)
    }

    #[test]
    fn a_smaller_copy_looks_the_same_and_another_picture_does_not() {
        let a = drawn(1);
        let copy = decode(&small(&a, 128).unwrap()).unwrap();
        assert_eq!((copy.width(), copy.height()), (128, 96));
        assert!((look(&a) ^ look(&copy)).count_ones() <= 4);
        assert!((look(&a) ^ look(&drawn(2))).count_ones() >= 16);
    }

    #[test]
    fn camera_times_and_offsets() {
        assert_eq!(
            time("2021:02:03 12:00:00")
                .map(|t| t.to_string())
                .as_deref(),
            Some("2021-02-03T12:00:00")
        );
        assert_eq!(time("0000:00:00 00:00:00"), None);
        assert_eq!(offset("-03:30"), Some(-210));
        assert_eq!(offset("+14:00"), Some(840));
        assert_eq!(offset("Z"), None);
    }
}
