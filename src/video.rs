//! Reading a video with `ffprobe` and `ffmpeg`: its facts, frames at scene
//! changes and intervals, and a sheet of them.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use image::imageops::{self, FilterType};
use image::{DynamicImage, RgbImage};
use jiff::civil::DateTime;
use serde_json::Value;

use crate::picture::Camera;
use crate::tool;

/// For one run over one video. A long one in 4K takes minutes.
const MOST_TIME: Duration = Duration::from_secs(3_600);

/// Scene changes looked at in one interval.
const MOST_SCENES: usize = 10;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Probe {
    pub duration_s: Option<f64>,
    pub width: u32,
    pub height: u32,
    pub fps: Option<f64>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub camera: Camera,
}

pub struct Frame {
    pub at_ms: i64,
    pub why: &'static str,
    /// How different it is from the one before, 0 to 1.
    score: f64,
    path: PathBuf,
}

/// How frames are chosen.
#[derive(Debug, Clone, Copy)]
pub struct Choice {
    pub every_s: f64,
    pub scene: f64,
    pub most: usize,
    /// The longest side of the pictures of them, in pixels.
    pub side: u32,
}

/// Whether the programs are there to read videos.
pub fn can_read() -> bool {
    ["ffmpeg", "ffprobe"].iter().all(|p| {
        Command::new(p)
            .arg("-version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// Run one of ffmpeg's programs on one file and return what it printed. A
/// "video" can be a playlist that names other places; those are not opened.
pub fn run<S: AsRef<OsStr>>(program: &str, args: &[S]) -> Result<Vec<u8>, String> {
    run_within(program, args, MOST_TIME)
}

fn run_within<S: AsRef<OsStr>>(
    program: &str,
    args: &[S],
    most: Duration,
) -> Result<Vec<u8>, String> {
    let mut all = ["-protocol_whitelist", "file"].map(OsStr::new).to_vec();
    all.extend(args.iter().map(AsRef::as_ref));
    tool::run(program, &all, most)
}

pub fn probe(path: &Path) -> Result<Probe, String> {
    let out = run(
        "ffprobe",
        &[
            OsStr::new("-v"),
            OsStr::new("error"),
            OsStr::new("-print_format"),
            OsStr::new("json"),
            OsStr::new("-show_format"),
            OsStr::new("-show_streams"),
            path.as_os_str(),
        ],
    )?;
    let v = serde_json::from_slice(&out).map_err(|e| format!("ffprobe: {e}"))?;
    read_probe(&v).ok_or_else(|| "it has no video stream".into())
}

fn read_probe(v: &Value) -> Option<Probe> {
    let streams = v["streams"].as_array()?;
    let of = |kind: &str| {
        streams
            .iter()
            .find(|s| s["codec_type"] == kind && s["disposition"]["attached_pic"] != 1)
    };
    let video = of("video")?;
    let text = |v: &Value| v.as_str().map(str::to_string);
    let number = |v: &Value| v.as_str()?.parse::<f64>().ok().filter(|n| *n > 0.0);
    let pixels = |key: &str| u32::try_from(video[key].as_u64()?).ok();
    let (mut width, mut height) = (pixels("width")?, pixels("height")?);
    let turned = video["side_data_list"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|d| d["rotation"].as_i64())
        .is_some_and(|r| r % 180 != 0);
    if turned {
        std::mem::swap(&mut width, &mut height);
    }
    let fps = video["avg_frame_rate"].as_str().and_then(|r| {
        let (n, d) = r.split_once('/')?;
        let (n, d): (f64, f64) = (n.parse().ok()?, d.parse().ok()?);
        (n > 0.0 && d > 0.0).then(|| (n / d * 100.0).round() / 100.0)
    });
    let tags = &v["format"]["tags"];
    let apple = |key: &str| &tags[format!("com.apple.quicktime.{key}")];
    // Other cameras write only an instant, which Google's own time covers.
    let clock = apple("creationdate").as_str().and_then(clock);
    let place = apple("location.ISO6709")
        .as_str()
        .or_else(|| tags["location"].as_str());
    Some(Probe {
        duration_s: number(&v["format"]["duration"]).or_else(|| number(&video["duration"])),
        width,
        height,
        fps,
        video_codec: text(&video["codec_name"]),
        audio_codec: of("audio").and_then(|a| text(&a["codec_name"])),
        camera: Camera {
            make: text(apple("make")).or_else(|| text(&tags["com.android.manufacturer"])),
            model: text(apple("model")).or_else(|| text(&tags["com.android.model"])),
            time: clock.map(|c| c.0),
            offset_minutes: clock.map(|c| c.1),
            position: place.and_then(position),
            orientation: None,
        },
    })
}

/// `2021-06-01T09:30:00+0200`: local time and its offset.
fn clock(s: &str) -> Option<(DateTime, i32)> {
    let z = jiff::fmt::strtime::parse("%Y-%m-%dT%H:%M:%S%z", s).ok()?;
    Some((z.to_datetime().ok()?, z.offset()?.seconds() / 60))
}

/// `+64.1300-021.8900+010.000/`.
fn position(s: &str) -> Option<(f64, f64)> {
    let s = s.trim_end_matches('/');
    let sign = |s: &str| s.get(1..)?.find(['+', '-']).map(|i| i + 1);
    let (lat, rest) = s.split_at_checked(sign(s)?)?;
    let lon = rest.get(..sign(rest).unwrap_or(rest.len()))?;
    let (lat, lon): (f64, f64) = (lat.parse().ok()?, lon.parse().ok()?);
    let real = (lat != 0.0 || lon != 0.0) && lat.abs() <= 90.0 && lon.abs() <= 180.0;
    real.then_some((lat, lon))
}

/// Frames of a video into `folder`, which this makes. Only key frames are
/// decoded, which phones write about once a second; a video with too few of
/// them is decoded whole.
pub fn frames(
    video: &Path,
    folder: &Path,
    duration_s: Option<f64>,
    choice: Choice,
) -> Result<Vec<Frame>, String> {
    // A long video gets longer intervals instead of thousands of frames.
    let duration = duration_s.unwrap_or(0.0);
    let every = choice.every_s.max(duration / choice.most.max(1) as f64);
    let choice = Choice {
        every_s: every,
        ..choice
    };
    let started = Instant::now();
    let found = chosen(video, folder, true, choice, MOST_TIME);
    let left = MOST_TIME.saturating_sub(started.elapsed());
    let enough = |f: &Vec<Frame>| f.len() as f64 + 1.0 >= duration / every / 2.0;
    let mut found = match found {
        Ok(f) if !f.is_empty() && enough(&f) => f,
        // Both share the time: one that hangs would only hang again.
        Err(e) if left.is_zero() => return Err(e),
        _ => chosen(video, folder, false, choice, left)?,
    };
    if found.is_empty() {
        return Err("no frame of it could be read".into());
    }
    thin(&mut found, choice.most.max(1));
    Ok(found)
}

fn chosen(
    video: &Path,
    folder: &Path,
    key_frames: bool,
    choice: Choice,
    most_time: Duration,
) -> Result<Vec<Frame>, String> {
    let Choice {
        every_s: every,
        scene,
        most,
        side,
    } = choice;
    let failed = |e: std::io::Error| format!("cannot write frames: {e}");
    if folder.exists() {
        fs::remove_dir_all(folder).map_err(failed)?;
    }
    fs::create_dir_all(folder).map_err(failed)?;
    let mut args: Vec<&OsStr> = ["-nostdin", "-v", "error", "-threads", "2"]
        .map(OsStr::new)
        .to_vec();
    if key_frames {
        args.extend(["-skip_frame", "nokey"].map(OsStr::new));
    }
    // A shaky video changes scene at every frame. Ten to an interval, and of a
    // small size, keep what is written here within bounds.
    let gap = every / MOST_SCENES as f64;
    let filter = format!(
        "select='isnan(prev_selected_t)\
         +gt(scene,{scene})*gte(t-prev_selected_t,{gap})\
         +gte(t-prev_selected_t,{every})',\
         metadata=print:file=-,\
         scale=w='min(iw,{side})':h='min(ih,{side})':force_original_aspect_ratio=decrease"
    );
    let at_most = most.max(1).saturating_mul(2 * MOST_SCENES).to_string();
    let to = folder.join("%06d.jpg");
    args.extend([OsStr::new("-i"), video.as_os_str()]);
    args.extend(["-map", "0:V:0", "-vf"].map(OsStr::new));
    args.extend([OsStr::new(&filter)]);
    args.extend(["-fps_mode", "vfr", "-q:v", "3", "-frames:v", &at_most].map(OsStr::new));
    args.push(to.as_os_str());
    let printed = run_within("ffmpeg", &args, most_time)?;
    let mut out = Vec::new();
    for (i, (at_s, score)) in read_choice(&String::from_utf8_lossy(&printed))
        .into_iter()
        .enumerate()
    {
        let Some(at_s) = at_s else { continue };
        let path = folder.join(format!("{:06}.jpg", i + 1));
        if path.is_file() {
            out.push(Frame {
                at_ms: (at_s * 1000.0).round() as i64,
                why: match i {
                    0 => "first",
                    _ if score > scene => "scene",
                    _ => "interval",
                },
                score,
                path,
            });
        }
    }
    Ok(out)
}

/// The time, unless it has none, and scene score of each frame, from what
/// `metadata=print` says.
fn read_choice(printed: &str) -> Vec<(Option<f64>, f64)> {
    let mut out: Vec<(Option<f64>, f64)> = Vec::new();
    for line in printed.lines() {
        if let Some((_, t)) = line.split_once("pts_time:") {
            let t = t.split_whitespace().next().and_then(|t| t.parse().ok());
            out.push((t.filter(|t: &f64| t.is_finite()), 0.0));
        } else if let Some(score) = line.strip_prefix("lavfi.scene_score=") {
            if let (Some(last), Ok(score)) = (out.last_mut(), score.trim().parse()) {
                last.1 = score;
            }
        }
    }
    out
}

/// Keep `most`: the first, and the ones most different from the one before.
fn thin(frames: &mut Vec<Frame>, most: usize) {
    if frames.len() <= most {
        return;
    }
    let mut scores: Vec<f64> = frames.iter().skip(1).map(|f| f.score).collect();
    scores.sort_by(|a, b| b.total_cmp(a));
    let least = scores.get(most.saturating_sub(2)).copied().unwrap_or(1.0);
    let mut left = most;
    let mut i = 0;
    frames.retain(|f| {
        i += 1;
        let keep = left > 0 && (i == 1 || (most > 1 && f.score >= least));
        left -= usize::from(keep);
        keep
    });
}

impl Frame {
    pub fn open(&self) -> Result<DynamicImage, String> {
        image::open(&self.path).map_err(|e| e.to_string())
    }
}

/// Up to nine pictures, evenly chosen, in a grid that fits in `side`.
pub fn sheet(pictures: &[DynamicImage], side: u32) -> Option<DynamicImage> {
    let first = pictures.first()?;
    let columns = match pictures.len() {
        1 => 1,
        2..=4 => 2,
        _ => 3,
    };
    let rows = (pictures.len() as u32).div_ceil(columns).min(3);
    let shown = pictures.len().min((columns * rows) as usize);
    let scale =
        f64::from(side) / f64::from((first.width() * columns).max(first.height() * rows)).max(1.0);
    let scale = scale.min(1.0);
    let size = |n: u32| ((f64::from(n) * scale) as u32).max(1);
    let (w, h) = (size(first.width()), size(first.height()));
    let mut out = RgbImage::new(w * columns, h * rows);
    for i in 0..shown {
        let p = &pictures[i * pictures.len() / shown];
        let p = p.resize(w, h, FilterType::Triangle).to_rgb8();
        let (column, row) = (i as u32 % columns, i as u32 / columns);
        let (x, y) = (
            column * w + (w - p.width()) / 2,
            row * h + (h - p.height()) / 2,
        );
        imageops::replace(&mut out, &p, x.into(), y.into());
    }
    Some(DynamicImage::ImageRgb8(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_and_clocks_as_cameras_write_them() {
        assert_eq!(position("+64.1300-021.8900/"), Some((64.13, -21.89)));
        assert_eq!(position("-33.5+151.25+012.5/"), Some((-33.5, 151.25)));
        for wrong in [
            "+00.0000+000.0000/",
            "",
            "/",
            "+",
            "+12.5",
            "é+1+2",
            "+1é",
            "+91+10",
        ] {
            assert_eq!(position(wrong), None, "{wrong}");
        }
        let (at, offset) = clock("2021-06-01T09:30:00+0530").unwrap();
        assert_eq!(
            (at.to_string().as_str(), offset),
            ("2021-06-01T09:30:00", 330)
        );
    }

    #[test]
    fn a_probe_of_a_turned_video_with_a_cover() {
        let v = serde_json::json!({
            "streams": [
                {"codec_type": "video", "codec_name": "mjpeg", "width": 9, "height": 9,
                 "disposition": {"attached_pic": 1}},
                {"codec_type": "video", "codec_name": "hevc", "width": 1920, "height": 1080,
                 "avg_frame_rate": "30000/1001", "duration": "12.5",
                 "side_data_list": [{"rotation": -90}]},
                {"codec_type": "audio", "codec_name": "aac"},
            ],
            "format": {"tags": {"location": "+64.1300-021.8900/"}},
        });
        let p = read_probe(&v).unwrap();
        assert_eq!((p.width, p.height), (1080, 1920));
        assert_eq!((p.duration_s, p.fps), (Some(12.5), Some(29.97)));
        assert_eq!(p.video_codec.as_deref(), Some("hevc"));
        assert_eq!(p.audio_codec.as_deref(), Some("aac"));
        assert_eq!(p.camera.position, Some((64.13, -21.89)));

        let of = |stream: Value| read_probe(&serde_json::json!({"streams": [stream]}));
        let still = serde_json::json!({"codec_type": "video", "width": 2, "height": 2,
            "avg_frame_rate": "0/0"});
        assert_eq!(of(still).unwrap().fps, None);
        let huge = serde_json::json!({"codec_type": "video", "width": 1u64 << 40, "height": 2});
        assert_eq!(of(huge), None);
        assert_eq!(of(serde_json::json!({"codec_type": "audio"})), None);
    }

    #[test]
    fn the_choice_is_read_from_what_ffmpeg_prints() {
        let printed = "frame:0    pts:0       pts_time:0\nlavfi.scene_score=0.000000\n\
                       frame:1    pts:51200   pts_time:4.5\nlavfi.scene_score=0.420000\n\
                       frame:2    pts:90000   pts_time:9\n";
        assert_eq!(
            read_choice(printed),
            [(Some(0.0), 0.0), (Some(4.5), 0.42), (Some(9.0), 0.0)]
        );
        // It keeps its place, since the files are numbered.
        let odd = "frame:0 pts:N pts_time:N\nframe:1 pts:1 pts_time:1\n";
        assert_eq!(read_choice(odd), [(None, 0.0), (Some(1.0), 0.0)]);
    }

    #[test]
    fn thinning_keeps_the_first_and_the_most_different() {
        let mut frames: Vec<Frame> = [0.0, 0.1, 0.9, 0.2, 0.8]
            .iter()
            .enumerate()
            .map(|(i, &score)| Frame {
                at_ms: i as i64,
                why: "scene",
                score,
                path: PathBuf::new(),
            })
            .collect();
        thin(&mut frames, 3);
        let kept: Vec<i64> = frames.iter().map(|f| f.at_ms).collect();
        assert_eq!(kept, [0, 2, 4]);
        thin(&mut frames, 1);
        assert_eq!(frames.len(), 1);
    }

    #[test]
    fn a_sheet_fits_in_its_square() {
        let one = DynamicImage::new_rgb8(400, 200);
        for (n, size) in [(1, (400, 200)), (4, (600, 300)), (20, (600, 300))] {
            let sheet = sheet(&vec![one.clone(); n], 600).unwrap();
            assert_eq!((sheet.width(), sheet.height()), size, "{n}");
        }
        assert!(sheet(&[], 600).is_none());
    }
}
