//! `listen` and `audio` on videos made by the test.

mod support;

use std::fs;
use std::path::Path;
use std::process::Command;

use support::{Env, YEAR};

/// Six seconds of video: silent, but for a tone from 2 to 3 seconds; or
/// without a sound track.
fn video(sound: bool) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("made.mp4");
    let mut c = Command::new("ffmpeg");
    c.args([
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=blue:s=64x48:d=6:r=5",
    ]);
    if sound {
        let tone = "sine=440:d=6:r=16000,volume='4*between(t,2,3)':eval=frame";
        c.args(["-f", "lavfi", "-i", tone]);
    }
    c.args(["-t", "6"]);
    assert!(c.arg(&path).status().expect("needs ffmpeg").success());
    fs::read(path).unwrap()
}

fn env() -> Env {
    let e = Env::new();
    e.zip(
        "takeout-001.zip",
        &[
            (format!("{YEAR}/tone.mp4"), video(true)),
            (format!("{YEAR}/mute.mp4"), video(false)),
        ],
    );
    e.index();
    e
}

fn id(e: &Env, name: &str) -> String {
    let v = e.tps(&["--json", "search", name]).json();
    v["items"][0]["id"].as_str().unwrap().to_string()
}

fn length(path: &Path) -> f64 {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration"])
        .args(["-of", "csv=p=0"])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
}

#[test]
fn where_there_is_sound_is_found() {
    let e = env();
    let v = e.tps(&["--json", "listen"]).json();
    assert_eq!((&v["listened"], &v["with_sound"]), (&2.into(), &1.into()));
    let v = e.tps(&["--json", "show", &id(&e, "tone")]).json();
    let sound = v["sound"].as_array().unwrap();
    assert_eq!(sound.len(), 1, "{v}");
    let near = |key: &str, s: f64| (sound[0][key].as_f64().unwrap() - s).abs() <= 0.3;
    assert!(near("start_s", 2.0) && near("end_s", 3.0), "{v}");
    let found = e.tps(&["search", "--with-sound", "--ids"]).stdout;
    assert_eq!(found.trim(), id(&e, "tone"));
    assert_eq!(e.tps(&["--json", "listen"]).json()["listened"], 0);
}

/// A stand-in for whisper.cpp's program, so that the test needs no model; the
/// PATH that finds it.
#[cfg(unix)]
fn whisper(e: &Env, script: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let bin = e.root.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let program = bin.join("whisper-cli");
    fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    format!("{}:{}", bin.display(), std::env::var("PATH").unwrap())
}

#[cfg(unix)]
#[test]
fn what_is_said_is_found_with_its_time() {
    let e = env();
    let said = format!(
        "{}/tests/fixtures/whisper-full.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let writes = |what: &str| {
        whisper(
            &e,
            &format!("while [ $# -gt 0 ]; do [ \"$1\" = -of ] && {what} \"$2.json\"; shift; done"),
        )
    };
    let model = e.root.path().join("ggml-invented.bin");
    fs::write(&model, "").unwrap();
    let model = model.to_str().unwrap();
    let listen = |path: &str, more: &[&str]| {
        let args = ["--json", "listen", "--speech-model", model];
        e.tps_with(&[("PATH", path)], &[&args[..], more].concat())
    };
    // One that breaks, and one whose output is of another shape.
    let path = whisper(&e, "[ \"$1\" = --help ]");
    assert_eq!(listen(&path, &[]).partial()["failed"], 1);
    assert_eq!(listen(&path, &[]).json()["listened"], 0);
    let path = writes("echo '{}' >");
    assert_eq!(listen(&path, &["--retry-failed"]).partial()["failed"], 1);
    let path = writes(&format!("cp '{said}'"));
    let v = listen(&path, &["--retry-failed"]).json();
    assert_eq!((&v["with_speech"], &v["failed"]), (&1.into(), &0.into()));
    let v = e
        .tps(&["--json", "search", "--said", "mind the step"])
        .json();
    assert_eq!(v["total"], 1);
    let found = &v["items"][0]["matches"][0];
    assert_eq!(
        (&found["start_s"], &found["score"]),
        (&1.0.into(), &0.9.into())
    );
    let v = e.tps(&["--json", "show", &id(&e, "tone")]).json();
    assert_eq!(v["said"][0]["model"], "ggml-invented.bin");
    assert_eq!(e.tps(&["listen", "--speech-model", "/no/such"]).code, 2);
}

#[test]
fn the_sound_comes_out_whole_or_in_part() {
    let e = env();
    let (tone, mute) = (id(&e, "tone"), id(&e, "mute"));
    let out = e.root.path().join("out");
    let run = |id: &str, more: &[&str]| {
        let mut args = vec!["--json", "audio", id, "-o", out.to_str().unwrap()];
        args.extend(more);
        e.tps(&args)
    };
    let v = run(&tone, &[]).json();
    let path = v["path"].as_str().unwrap();
    assert!(path.ends_with("tone.m4a"), "{path}");
    assert!((length(Path::new(path)) - 6.0).abs() < 0.2);
    for format in ["wav", "flac", "m4a"] {
        let part = ["--from", "0:02", "--to", "3.5", "--format", format];
        let v = run(&tone, &part).json();
        let path = v["path"].as_str().unwrap();
        assert!(path.ends_with(&format!("tone 0.02-3.5.{format}")), "{path}");
        assert!((length(Path::new(path)) - 1.5).abs() < 0.1, "{path}");
    }
    let again = run(&tone, &[]).json();
    assert_eq!((&again["path"], &again["new"]), (&v["path"], &false.into()));
    fs::write(path, "mine").unwrap();
    let v = run(&tone, &[]).json();
    let beside = v["path"].as_str().unwrap();
    assert!(beside.ends_with(&format!("tone {tone}.m4a")), "{beside}");
    assert_eq!(fs::read(path).unwrap(), b"mine");
    assert_eq!(run(&mute, &[]).code, 4);
    assert_eq!(run(&tone, &["--from", "3", "--to", "2"]).code, 2);
    let library = fs::read_dir(e.root.path().join("library")).unwrap();
    let left: Vec<_> = library.map(|f| f.unwrap().file_name()).collect();
    assert!(
        left.iter()
            .all(|f| !f.to_string_lossy().starts_with("aside-")),
        "{left:?}"
    );
}
