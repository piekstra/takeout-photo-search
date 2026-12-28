//! The sound of a video: taking it out, and where there is any.

use std::ffi::{OsStr, OsString};
use std::io::{BufReader, Read};
use std::path::Path;

use crate::video::run;

/// The bytes of a wav file before its samples, as `wav` writes it.
pub const HEADER: u64 = 44;
/// How finely loudness is looked at, in seconds.
const STEP_S: f64 = 0.25;
/// Quieter gaps shorter than this do not end a stretch of sound.
const JOIN_S: f64 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Loud {
    pub start_s: f64,
    pub end_s: f64,
    pub peak_db: f64,
}

/// Write a video's sound to `to`, whose extension says the format.
pub fn extract(
    video: &Path,
    to: &Path,
    range: (Option<f64>, Option<f64>),
    codec: Option<&str>,
) -> Result<(), String> {
    let mut args: Vec<OsString> = ["-nostdin", "-v", "error", "-y"].map(Into::into).to_vec();
    let mut add = |more: &[&dyn AsRef<OsStr>]| {
        args.extend(more.iter().map(|a| a.as_ref().to_os_string()));
    };
    let start = range.0.unwrap_or(0.0);
    if range.0.is_some() {
        add(&[&"-ss", &start.to_string()]);
    }
    add(&[&"-i", &video.as_os_str()]);
    if let Some(end) = range.1 {
        add(&[&"-t", &(end - start).to_string()]);
    }
    add(&[&"-map", &"0:a:0", &"-vn", &"-map_metadata", &"-1"]);
    let whole = range == (None, None);
    match to.extension().and_then(OsStr::to_str) {
        // As it is in the video, when it fits; else made new.
        Some("m4a") if whole && codec == Some("aac") => add(&[&"-c:a", &"copy"]),
        Some("m4a") => add(&[&"-c:a", &"aac", &"-b:a", &"192k"]),
        Some("flac") => add(&[&"-c:a", &"flac"]),
        _ => add(&[&"-c:a", &"pcm_s16le"]),
    }
    add(&[&to.as_os_str()]);
    run("ffmpeg", &args).map(|_| ())
}

/// Write a video's sound to a wav file of one channel at `rate`. It goes to
/// disk, since the sound of a long video takes hundreds of megabytes.
pub fn wav(from: &Path, to: &Path, rate: u32) -> Result<(), String> {
    let mut args: Vec<OsString> = ["-nostdin", "-v", "error", "-y", "-i"]
        .map(Into::into)
        .to_vec();
    args.push(from.into());
    args.extend(["-map", "0:a:0", "-ac", "1", "-ar"].map(OsString::from));
    args.push(rate.to_string().into());
    // Exact: without a block of its own before the samples.
    args.extend(["-map_metadata", "-1", "-fflags", "+bitexact"].map(OsString::from));
    args.extend(["-c:a", "pcm_s16le", "-f", "wav"].map(OsString::from));
    args.push(to.into());
    run("ffmpeg", &args).map(|_| ())
}

/// A file as `wav` writes it, of some seconds without any sound.
pub fn silence(rate: u32, seconds: u32) -> Vec<u8> {
    let data = rate * seconds * 2;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    // Plain samples, one channel.
    out.extend([1u16, 1].iter().flat_map(|n| n.to_le_bytes()));
    out.extend([rate, rate * 2].iter().flat_map(|n| n.to_le_bytes()));
    out.extend([2u16, 16].iter().flat_map(|n| n.to_le_bytes()));
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    out.resize(out.len() + data as usize, 0);
    out
}

/// The samples of a file that `wav` wrote.
pub fn samples(wav: impl Read) -> Result<impl Iterator<Item = f32>, String> {
    let mut wav = BufReader::with_capacity(1 << 16, wav);
    let mut header = [0; HEADER as usize];
    wav.read_exact(&mut header)
        .map_err(|e| format!("its sound is cut short: {e}"))?;
    if &header[36..40] != b"data" {
        return Err("its sound is not as ffmpeg was asked to write it".into());
    }
    let mut two = [0; 2];
    Ok(std::iter::from_fn(move || {
        wav.read_exact(&mut two).ok()?;
        Some(f32::from(i16::from_le_bytes(two)) / 32768.0)
    }))
}

/// The stretches louder than `floor_db`.
pub fn loud(samples: impl Iterator<Item = f32>, rate: u32, floor_db: f64) -> Vec<Loud> {
    let step = ((f64::from(rate) * STEP_S) as usize).max(1);
    let mut out: Vec<Loud> = Vec::new();
    let mut samples = samples.peekable();
    let mut i = 0;
    while samples.peek().is_some() {
        let (mut power, mut n) = (0.0, 0);
        for s in samples.by_ref().take(step) {
            power += f64::from(s).powi(2);
            n += 1;
        }
        let start_s = i as f64 * STEP_S;
        let end_s = start_s + f64::from(n) / f64::from(rate);
        i += 1;
        let db = 10.0 * (power / f64::from(n)).max(1e-12).log10();
        if db < floor_db {
            continue;
        }
        match out.last_mut() {
            Some(l) if start_s - l.end_s <= JOIN_S => {
                l.end_s = end_s;
                l.peak_db = l.peak_db.max(db);
            }
            _ => out.push(Loud {
                start_s,
                end_s,
                peak_db: db,
            }),
        }
    }
    for l in &mut out {
        l.peak_db = (l.peak_db * 10.0).round() / 10.0;
    }
    out
}

/// `1:20`, `1:02:03.5` or `80.5` as seconds.
pub fn seconds(typed: &str) -> Option<f64> {
    let parts: Vec<&str> = typed.split(':').collect();
    let mut total = 0.0;
    for (i, p) in parts.iter().enumerate() {
        let n: f64 = p.parse().ok()?;
        let plain = p.bytes().all(|b| b.is_ascii_digit() || b == b'.');
        if !plain || (i > 0 && n >= 60.0) {
            return None;
        }
        total = total * 60.0 + n;
    }
    (parts.len() <= 3).then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stretches_of_sound() {
        let rate = 1000;
        let part = |s: f64, level: f32| {
            let n = (s * f64::from(rate)) as usize;
            (0..n).map(move |i| if i % 2 == 0 { level } else { -level })
        };
        let all: Vec<f32> = part(1.0, 0.0)
            .chain(part(1.0, 0.1))
            .chain(part(0.5, 0.0))
            .chain(part(0.5, 0.5))
            .chain(part(3.0, 0.0001))
            .chain(part(1.0, 0.1))
            .collect();
        let found = loud(all.into_iter(), rate, -50.0);
        let spans: Vec<_> = found.iter().map(|l| (l.start_s, l.end_s)).collect();
        assert_eq!(spans, [(1.0, 3.0), (6.0, 7.0)]);
        assert_eq!((found[0].peak_db, found[1].peak_db), (-6.0, -20.0));
        assert!(loud([].into_iter(), rate, -50.0).is_empty());
    }

    #[test]
    fn silence_is_a_wav_without_a_sound() {
        let bytes = silence(1000, 2);
        let all: Vec<f32> = samples(&bytes[..]).unwrap().collect();
        assert_eq!((bytes.len(), all.len()), (4_044, 2_000));
        assert!(all.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn times_as_a_player_shows_them() {
        assert_eq!(seconds("80.5"), Some(80.5));
        assert_eq!(seconds("1:20"), Some(80.0));
        assert_eq!(seconds("1:02:03.5"), Some(3723.5));
        for bad in ["", "1:75", "-3", "1:2:3:4", "1e3", "x"] {
            assert_eq!(seconds(bad), None, "{bad}");
        }
    }
}
