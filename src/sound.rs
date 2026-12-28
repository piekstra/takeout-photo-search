//! The sound of a video: taking it out, and where there is any.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use crate::video::run;

/// The bytes of a wav file before its samples, as `wav` writes it.
const HEADER: u64 = 44;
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

/// The codec of a file's sound, or None without any.
pub fn codec(of: &Path) -> Result<Option<String>, String> {
    let mut args: Vec<OsString> = ["-v", "error", "-select_streams", "a:0"]
        .map(Into::into)
        .to_vec();
    args.extend(["-show_entries", "stream=codec_name", "-of", "csv=p=0"].map(OsString::from));
    args.push(of.into());
    let said = run("ffprobe", &args)?;
    let name = String::from_utf8_lossy(&said).trim().to_string();
    Ok(Some(name).filter(|n| !n.is_empty()))
}

/// Keep a video's sound for `listen`: small, and good enough for every model
/// it uses.
pub fn keep(video: &Path, to: &Path) -> Result<(), String> {
    let mut args: Vec<OsString> = ["-nostdin", "-v", "error", "-y", "-i"]
        .map(Into::into)
        .to_vec();
    args.push(video.into());
    args.extend(["-map", "0:a:0", "-vn", "-map_metadata", "-1"].map(OsString::from));
    args.extend(["-ac", "1", "-ar", "32000", "-c:a", "aac", "-b:a", "64k"].map(OsString::from));
    args.push(to.into());
    run("ffmpeg", &args).map(|_| ())
}

/// Write a video's sound, or a part of it with its start and length, to a wav
/// file of one channel at `rate`. It goes to disk, since the sound of a long
/// video takes hundreds of megabytes.
pub fn wav(from: &Path, to: &Path, rate: u32, part: Option<(f64, f64)>) -> Result<(), String> {
    let mut args: Vec<OsString> = ["-nostdin", "-v", "error", "-y"].map(Into::into).to_vec();
    if let Some((start, length)) = part {
        for (flag, s) in [("-ss", start), ("-t", length)] {
            args.extend([flag.into(), s.to_string().into()]);
        }
    }
    args.extend(["-i".into(), from.into()]);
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

/// A file that `wav` wrote.
pub struct Wav {
    file: File,
    rate: u32,
    samples: u64,
}

impl Wav {
    pub fn open(path: &Path, rate: u32) -> Result<Self, String> {
        let mut file = File::open(path).map_err(|e| e.to_string())?;
        let mut header = [0; HEADER as usize];
        file.read_exact(&mut header)
            .map_err(|e| format!("its sound is cut short: {e}"))?;
        if &header[36..40] != b"data" {
            return Err("its sound is not as ffmpeg was asked to write it".into());
        }
        let bytes = file.metadata().map_err(|e| e.to_string())?.len();
        Ok(Wav {
            file,
            rate,
            samples: (bytes - HEADER) / 2,
        })
    }

    pub fn length_s(&self) -> f64 {
        self.samples as f64 / f64::from(self.rate)
    }

    /// How many samples it has.
    pub fn count(&self) -> u64 {
        self.samples
    }

    /// All of it, one after the other.
    pub fn samples(&mut self) -> Result<impl Iterator<Item = f32> + '_, String> {
        self.file
            .seek(SeekFrom::Start(HEADER))
            .map_err(|e| e.to_string())?;
        let mut from = BufReader::with_capacity(1 << 16, &mut self.file);
        let mut two = [0; 2];
        Ok(std::iter::from_fn(move || {
            from.read_exact(&mut two).ok()?;
            Some(sample(two))
        }))
    }

    /// A part of it, shorter at the end.
    pub fn part(&mut self, start_s: f64, length_s: f64) -> Result<Vec<f32>, String> {
        let at = |s: f64| (s * f64::from(self.rate)) as u64;
        let from = at(start_s).min(self.samples);
        let count = at(length_s).min(self.samples - from);
        let mut bytes = Vec::new();
        self.file
            .seek(SeekFrom::Start(HEADER + from * 2))
            .and_then(|_| (&mut self.file).take(count * 2).read_to_end(&mut bytes))
            .map_err(|e| e.to_string())?;
        let (pairs, _) = bytes.as_chunks::<2>();
        Ok(pairs.iter().map(|b| sample(*b)).collect())
    }
}

fn sample(bytes: [u8; 2]) -> f32 {
    f32::from(i16::from_le_bytes(bytes)) / 32768.0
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

/// Where something that is said to start at `start_s` can be heard first: a
/// speech model counts the silence before a sentence to it.
pub fn heard_from(loud: &[Loud], start_s: f64, end_s: f64) -> f64 {
    let next = loud.iter().find(|l| l.end_s > start_s);
    next.map(|l| l.start_s)
        .filter(|s| *s > start_s && *s < end_s)
        .unwrap_or(start_s)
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
        assert_eq!(heard_from(&found, 0.0, 4.0), 1.0);
        assert_eq!(heard_from(&found, 2.0, 4.0), 2.0);
        // Nothing loud in it, or nothing loud at all: as it was said.
        assert_eq!(heard_from(&found, 3.5, 5.0), 3.5);
        assert_eq!(heard_from(&found, 9.0, 10.0), 9.0);
        assert_eq!(heard_from(&[], 1.0, 2.0), 1.0);
    }

    #[test]
    fn a_wav_is_read_whole_and_in_parts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wav");
        let mut bytes = vec![0; 36];
        bytes.extend(b"data\0\0\0\0");
        bytes.extend((0..30i16).flat_map(|i| (i * 1024).to_le_bytes()));
        std::fs::write(&path, &bytes).unwrap();
        let mut wav = Wav::open(&path, 10).unwrap();
        assert_eq!(wav.length_s(), 3.0);
        let last = wav.part(2.8, 5.0).unwrap();
        assert_eq!(last, [28.0 / 32.0, 29.0 / 32.0]);
        assert_eq!(wav.samples().unwrap().count(), 30);
        assert!(wav.part(9.0, 5.0).unwrap().is_empty());
        std::fs::write(&path, &bytes[..40]).unwrap();
        assert!(Wav::open(&path, 10).is_err());
    }

    #[test]
    fn silence_is_a_wav_without_a_sound() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wav");
        std::fs::write(&path, silence(1000, 2)).unwrap();
        let mut wav = Wav::open(&path, 1000).unwrap();
        assert_eq!((wav.count(), wav.length_s()), (2_000, 2.0));
        let all: Vec<f32> = wav.samples().unwrap().collect();
        assert_eq!(all.len(), 2_000);
        assert!(all.iter().all(|s| *s == 0.0));
        // Another reader takes it for the same.
        let of = "stream=codec_name,sample_rate,channels,duration";
        let args = ["-v", "error", "-show_entries", of, "-of", "csv=p=0"];
        let args = [&args.map(OsStr::new)[..], &[path.as_os_str()]].concat();
        let said = run("ffprobe", &args).unwrap();
        let said = String::from_utf8_lossy(&said);
        assert_eq!(said.trim(), "pcm_s16le,1000,1,2.000000");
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
