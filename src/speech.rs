//! Speech to text on this machine, with whisper.cpp's `whisper-cli`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::sound;
use crate::texts::Piece;
use crate::tool;

pub const PROGRAM: &str = "whisper-cli";
/// It wants its sound at this rate.
pub const RATE: u32 = 16_000;
/// Loading the model takes longer than a short video's speech, so files are
/// given to it in groups.
pub const GROUP: usize = 32;
/// For one group.
const MOST_TIME: Duration = Duration::from_secs(6 * 3_600);

/// Whether the program is there.
pub fn can_run() -> bool {
    tool::run(PROGRAM, &["--help"], Duration::from_secs(60)).is_ok()
}

pub struct Speech<'a> {
    pub model: &'a Path,
    pub voice_model: Option<&'a Path>,
    pub language: &'a str,
    pub least: f64,
}

/// What is said in each wav file, all in one folder. An error of the whole is
/// the program's or the model's, and says nothing about the files.
pub fn transcribe(
    files: &[PathBuf],
    with: &Speech,
) -> Result<Vec<Result<Vec<Piece>, String>>, String> {
    let ran = hand_over(files, with);
    let first: Vec<_> = files.iter().map(|f| read(f, with, &ran)).collect();
    let mut works = first.iter().any(Result::is_ok);
    let mut out = Vec::new();
    for (f, mut said) in files.iter().zip(first) {
        // One bad file can take the ones after it along.
        if said.is_err() && files.len() > 1 {
            let ran = hand_over(std::slice::from_ref(f), with);
            said = read(f, with, &ran);
        }
        if let (Err(why), false) = (&said, works) {
            works = on_silence(f, with)?;
            if !works {
                return Err(why.clone());
            }
        }
        out.push(said);
    }
    Ok(out)
}

/// Whether the program and the model work at all. To write nothing about a
/// file without a voice in it is not to fail.
fn on_silence(beside: &Path, with: &Speech) -> Result<bool, String> {
    let silence = [beside.with_file_name("silence.wav")];
    std::fs::write(&silence[0], sound::silence(RATE, 2))
        .map_err(|e| format!("cannot write {}: {e}", silence[0].display()))?;
    // What an earlier try said.
    let _ = std::fs::remove_file(written_for(&silence[0]));
    let ran = hand_over(&silence, with);
    let nothing = !written_for(&silence[0]).exists();
    Ok(ran.is_ok() && (nothing || read(&silence[0], with, &ran).is_ok()))
}

fn written_for(wav: &Path) -> PathBuf {
    wav.with_extension("said.json")
}

fn hand_over(files: &[PathBuf], with: &Speech) -> Result<(), String> {
    let mut args: Vec<OsString> = vec!["-m".into(), with.model.into()];
    if let Some(m) = with.voice_model {
        args.extend(["--vad".into(), "-vm".into(), m.into()]);
    }
    args.extend(["-l".into(), with.language.into()]);
    // The full form has how sure it is of each word.
    args.extend(["-np", "-ojf"].map(OsString::from));
    for f in files {
        args.extend([
            "-f".into(),
            f.into(),
            "-of".into(),
            f.with_extension("said").into(),
        ]);
    }
    tool::run(PROGRAM, &args, MOST_TIME).map(|_| ())
}

fn read(wav: &Path, with: &Speech, ran: &Result<(), String>) -> Result<Vec<Piece>, String> {
    let bytes = std::fs::read(written_for(wav)).map_err(|_| {
        let why = ran.as_ref().err().cloned();
        why.unwrap_or_else(|| format!("{PROGRAM} wrote nothing for it"))
    })?;
    // A word can be cut in the middle of a character.
    let text = String::from_utf8_lossy(&bytes);
    let v = serde_json::from_str(&text).map_err(|e| format!("{PROGRAM}: {e}"))?;
    pieces(&v, with.least)
}

fn pieces(v: &Value, least: f64) -> Result<Vec<Piece>, String> {
    let said = v["transcription"]
        .as_array()
        .ok_or_else(|| format!("{PROGRAM} wrote something else than expected"))?;
    let mut out: Vec<Piece> = Vec::new();
    for s in said {
        let text = s["text"].as_str().unwrap_or_default().trim();
        // [MUSIC], (wind blowing): sounds, or that there is nothing.
        let aside = [('[', ']'), ('(', ')'), ('*', '*'), ('♪', '♪')]
            .iter()
            .any(|&(a, b)| text.starts_with(a) && text.ends_with(b));
        if text.is_empty() || aside || !text.chars().any(char::is_alphanumeric) {
            continue;
        }
        let sure: Vec<f64> = s["tokens"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| !t["text"].as_str().unwrap_or_default().starts_with("[_"))
            .filter_map(|t| t["p"].as_f64())
            .collect();
        let score = (!sure.is_empty())
            .then(|| (sure.iter().sum::<f64>() / sure.len() as f64 * 100.0).round() / 100.0);
        if score.is_some_and(|s| s < least) {
            continue;
        }
        let at = |key: &str| s["offsets"][key].as_f64().map(|ms| ms / 1000.0);
        // Without speech, whisper likes to say one line again and again.
        if let Some(last) = out.last_mut().filter(|l| l.text == text) {
            last.end_s = at("to");
            continue;
        }
        out.push(Piece {
            text: text.to_string(),
            start_s: at("from"),
            end_s: at("to"),
            score,
            model: None,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_said_is_kept() {
        let bytes = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/whisper-full.json"
        ))
        .unwrap();
        let v = serde_json::from_slice(&bytes).unwrap();
        let found = pieces(&v, 0.4).unwrap();
        assert_eq!(
            found,
            [Piece {
                text: "Mind the step.".into(),
                start_s: Some(1.0),
                end_s: Some(6.0),
                score: Some(0.9),
                model: None,
            }]
        );
        assert_eq!(pieces(&v, 0.0).unwrap().len(), 2);
        let other = serde_json::json!({"segments": []});
        assert!(pieces(&other, 0.4).is_err(), "not the same as silence");
    }
}
