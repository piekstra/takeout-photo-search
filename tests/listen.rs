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

#[test]
fn kept_sound_is_listened_to_without_the_video() {
    let e = env();
    let v = e.tps(&["--json", "scan", "--keep-sound"]).json();
    assert_eq!((&v["scanned"], &v["failed"]), (&2.into(), &0.into()));
    let tone = id(&e, "tone");
    let kept = e.root.path().join("library/sound").join(&tone[..2]);
    assert!((length(&kept.join(format!("{tone}.m4a"))) - 6.0).abs() < 0.2);
    assert_eq!(fs::read_dir(&kept).unwrap().count(), 1);
    // The zip is there but its bytes are not the video's any more.
    let zip = e.export().join("takeout-001.zip");
    let (times, size) = (fs::metadata(&zip).unwrap(), fs::read(&zip).unwrap().len());
    fs::write(&zip, vec![0; size]).unwrap();
    let file = fs::File::options().write(true).open(&zip).unwrap();
    file.set_modified(times.modified().unwrap()).unwrap();
    // So only the one without kept sound fails.
    let v = e.tps(&["--json", "listen"]).partial();
    assert_eq!(
        (&v["with_sound"], &v["failed"]),
        (&1.into(), &1.into()),
        "{v}"
    );
}

#[test]
fn damaged_kept_sound_is_read_from_the_video() {
    let e = env();
    e.tps(&["--json", "scan", "--keep-sound"]).json();
    let tone = id(&e, "tone");
    let kept = e.root.path().join("library/sound").join(&tone[..2]);
    fs::write(kept.join(format!("{tone}.m4a")), "").unwrap();
    let v = e.tps(&["--json", "listen"]).json();
    assert_eq!(
        (&v["listened"], &v["with_sound"], &v["left"]),
        (&2.into(), &1.into(), &0.into()),
        "{v}"
    );
}

#[cfg(unix)]
#[test]
fn a_video_is_scanned_also_when_its_sound_cannot_be_kept() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    // An ffmpeg that makes no AAC.
    let bin = e.root.path().join("no-aac");
    fs::create_dir(&bin).unwrap();
    let path = std::env::var("PATH").unwrap();
    let real = std::env::split_paths(&path)
        .map(|p| p.join("ffmpeg"))
        .find(|p| p.is_file())
        .unwrap();
    let text = format!(
        "#!/bin/sh\ncase \"$*\" in *' aac '*) echo 'no aac' >&2; exit 1;; esac\nexec '{}' \"$@\"\n",
        real.display()
    );
    fs::write(bin.join("ffmpeg"), text).unwrap();
    fs::set_permissions(bin.join("ffmpeg"), fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{path}", bin.display());
    let v = e
        .tps_with(&[("PATH", &path)], &["--json", "scan", "--keep-sound"])
        .json();
    assert_eq!(
        (&v["scanned"], &v["failed"], &v["sounds_not_kept"]),
        (&2.into(), &0.into(), &1.into()),
        "{v}"
    );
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

/// Answers `--help`, notes how it was called, and does `what` for the name of
/// each output.
#[cfg(unix)]
fn answering(e: &Env, what: &str) -> String {
    let calls = e.root.path().join("calls");
    whisper(
        e,
        &format!(
            "[ \"$1\" = --help ] && exit
             echo \"$@\" >> '{}'
             while [ $# -gt 0 ]; do [ \"$1\" = -of ] && {{ {what}; }}; shift; done; true",
            calls.display()
        ),
    )
}

#[cfg(unix)]
fn model(e: &Env, name: &str) -> String {
    let model = e.root.path().join(name);
    fs::write(&model, "").unwrap();
    model.to_str().unwrap().to_string()
}

#[cfg(unix)]
fn copies_fixture() -> String {
    format!(
        "cp '{}/tests/fixtures/whisper-full.json' \"$2.json\"",
        env!("CARGO_MANIFEST_DIR")
    )
}

#[cfg(unix)]
#[test]
fn what_is_said_is_found_with_its_time() {
    let e = env();
    let model_file = model(&e, "ggml-invented.bin");
    let voice = model(&e, "voice.bin");
    let path = answering(&e, &copies_fixture());
    let listen = |more: &[&str]| {
        let args = ["--json", "listen", "--speech-model", &model_file];
        e.tps_with(&[("PATH", &path)], &[&args[..], more].concat())
    };
    let v = listen(&[]).json();
    assert_eq!((&v["with_speech"], &v["failed"]), (&1.into(), &0.into()));
    let v = e
        .tps(&["--json", "search", "--said", "mind the step"])
        .json();
    assert_eq!(v["total"], 1);
    let found = &v["items"][0]["matches"][0];
    assert_eq!(
        (&found["start_s"], &found["score"]),
        (&2.0.into(), &0.9.into())
    );
    let v = e.tps(&["--json", "show", &id(&e, "tone")]).json();
    assert_eq!(v["said"][0]["model"], "ggml-invented.bin");

    let sure = ["--again", "--speech-score", "0.95", "--language", "nl"];
    let v = listen(&[&sure[..], &["--voice-model", &voice]].concat()).json();
    assert_eq!(v["with_speech"], 0);
    let calls = fs::read_to_string(e.root.path().join("calls")).unwrap();
    let calls: Vec<&str> = calls.lines().collect();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let start = |more: &str| format!("-m {model_file}{more} -np -ojf -f ");
    assert!(calls[0].starts_with(&start(" -l auto")), "{}", calls[0]);
    let with_voice = start(&format!(" --vad -vm {voice} -l nl"));
    assert!(calls[1].starts_with(&with_voice), "{}", calls[1]);

    assert_eq!(e.tps(&["listen", "--speech-model", "/no/such"]).code, 2);
    for wrong in ["--speech-score=nan", "--floor=nan", "--with-sound"] {
        assert_eq!(e.tps(&["listen", wrong]).code, 2, "{wrong}");
    }
}

#[cfg(unix)]
#[test]
fn a_program_that_does_not_work_is_not_held_against_the_videos() {
    // One video with sound, which is the harder case to tell, and two.
    for two in [false, true] {
        let e = env();
        if two {
            let mut other = video(true);
            other.extend([0; 8]);
            e.zip("takeout-002.zip", &[(format!("{YEAR}/other.mp4"), other)]);
            e.index();
        }
        let videos = 1 + usize::from(two);
        let model = model(&e, "ggml-invented.bin");
        let listen = |path: &str| {
            let args = ["--json", "listen", "--speech-model", &model];
            e.tps_with(&[("PATH", path)], &args)
        };
        // One that ends at once, and one that writes something else.
        for broken in ["exit 3", "echo '{}' > \"$2.json\""] {
            let v = listen(&answering(&e, broken)).partial();
            assert!(v["stopped"].is_string(), "{v}");
            assert_eq!((&v["failed"], &v["left"]), (&0.into(), &videos.into()));
        }
        let v = listen(&answering(&e, &copies_fixture())).json();
        assert_eq!((&v["with_speech"], &v["left"]), (&videos.into(), &0.into()));
    }
}

#[cfg(unix)]
#[test]
fn speech_from_elsewhere_is_not_written_down_again() {
    let e = env();
    let tone = id(&e, "tone");
    let lines = e.root.path().join("lines");
    let line = format!(r#"{{"id": "{tone}", "source": "said", "text": "Two lanterns"}}"#);
    fs::write(&lines, line).unwrap();
    assert_eq!(e.tps(&["import", lines.to_str().unwrap()]).code, 0);
    let model = model(&e, "ggml-invented.bin");
    let path = answering(&e, &copies_fixture());
    let args = ["--json", "listen", "--speech-model", &model];
    let v = e.tps_with(&[("PATH", &path)], &args).json();
    assert_eq!(
        (&v["with_sound"], &v["with_speech"]),
        (&1.into(), &0.into())
    );
    let v = e.tps(&["--json", "show", &tone]).json();
    assert_eq!(v["said"][0]["text"], "Two lanterns");
}

#[cfg(unix)]
#[test]
fn a_video_that_breaks_the_program_fails_alone() {
    let e = env();
    let mut other = video(true);
    other.extend([0; 8]);
    let both = [
        (format!("{YEAR}/other.mp4"), other),
        (format!("{YEAR}/broken.mp4"), b"no video".to_vec()),
    ];
    e.zip("takeout-002.zip", &both);
    e.index();
    let bad = id(&e, "tone");
    let model = model(&e, "ggml-invented.bin");
    let what = format!(
        "case \"$2\" in *{bad}*) exit 3;; esac; {}",
        copies_fixture()
    );
    let path = answering(&e, &what);
    let listen = || {
        let args = ["--json", "listen", "--speech-model", &model];
        e.tps_with(&[("PATH", &path)], &args)
    };
    let v = listen().partial();
    assert_eq!((&v["failed"], &v["with_speech"]), (&2.into(), &1.into()));
    assert_eq!(v["left"], 0);
    // Neither is tried again unasked.
    assert_eq!(listen().json()["listened"], 0);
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

/// An ONNX model of the shape of the real ones: from one row of samples the
/// loudest of them, times a weight for each class.
fn onnx(weights: &[f32]) -> Vec<u8> {
    fn number(mut n: u64) -> Vec<u8> {
        let mut out = Vec::new();
        while n >= 0x80 {
            out.push(n as u8 | 0x80);
            n >>= 7;
        }
        out.push(n as u8);
        out
    }
    let int = |field: u64, n: u64| [number(field << 3), number(n)].concat();
    let part = |field: u64, bytes: &[u8]| {
        [
            &number(field << 3 | 2)[..],
            &number(bytes.len() as u64),
            bytes,
        ]
        .concat()
    };
    let text = |field: u64, s: &str| part(field, s.as_bytes());
    let classes = weights.len() as u64;
    let value = |name: &str, width: Vec<u8>| {
        let shape = [part(1, &int(1, 1)), part(1, &width)].concat();
        let tensor = [int(1, 1), part(2, &shape)].concat();
        [text(1, name), part(2, &part(1, &tensor))].concat()
    };
    let node = |inputs: &[&str], output: &str, op: &str, more: Vec<u8>| {
        let inputs: Vec<u8> = inputs.iter().flat_map(|i| text(1, i)).collect();
        [inputs, text(2, output), text(4, op), more].concat()
    };
    let axes = part(5, &[text(1, "axes"), int(8, 1), int(20, 7)].concat());
    let raw: Vec<u8> = weights.iter().flat_map(|w| w.to_le_bytes()).collect();
    let weights = [
        int(1, 1),
        int(1, classes),
        int(2, 1),
        text(8, "w"),
        part(9, &raw),
    ]
    .concat();
    let graph = [
        part(1, &node(&["x"], "loudest", "ReduceMax", axes)),
        part(1, &node(&["loudest", "w"], "y", "MatMul", Vec::new())),
        text(2, "made"),
        part(5, &weights),
        part(11, &value("x", text(2, "n"))),
        part(12, &value("y", int(1, classes))),
    ]
    .concat();
    [int(1, 8), part(7, &graph), part(8, &int(2, 13))].concat()
}

#[test]
fn what_is_heard_is_named() {
    let e = env();
    let listen = |more: &[&str]| e.tps(&[&["--json", "listen"], more].concat());
    let missing = listen(&["--kinds"]);
    assert_eq!(missing.code, 4);
    assert!(
        missing.stdout.contains("tps models get kinds"),
        "{}",
        missing.stdout
    );
    assert_eq!(listen(&["--species"]).code, 2);
    assert_eq!(listen(&["--kinds", "--kind-score", "30"]).code, 2);
    assert_eq!(e.tps(&["models", "get", "smells"]).code, 2);

    // The tone's loudest sample is about a half.
    let names = include_str!("../assets/sounds.txt");
    let kinds: Vec<f32> = names
        .lines()
        .map(|n| f32::from(u8::from(n == "Bird")) * 1.8)
        .collect();
    let mut species = vec![0.0; 14_795];
    species[100] = 100.0;
    let models = e.root.path().join("library/models");
    fs::create_dir_all(&models).unwrap();
    fs::write(models.join("ced-mini.onnx"), onnx(&kinds)).unwrap();
    fs::write(models.join("perch-v2.onnx"), onnx(&species)).unwrap();

    // Without the species first, and with something heard from elsewhere.
    let tone = id(&e, "tone");
    let heard = |e: &Env| {
        let v = e.tps(&["--json", "show", &tone]).json();
        let all = v["heard"].as_array().cloned().unwrap_or_default();
        let mut all: Vec<String> = all.iter().map(|h| h["model"].to_string()).collect();
        all.sort();
        all.join(" ")
    };
    assert_eq!(listen(&["--kinds"]).json()["with_named_sound"], 1);
    assert_eq!(heard(&e), "\"ced-mini\"");
    let v = listen(&["--kinds", "--species"]).json();
    assert_eq!((&v["listened"], &v["left"]), (&2.into(), &0.into()));
    assert_eq!(heard(&e), "\"ced-mini\" \"perch-v2\"");
    // The kinds alone leave the species.
    assert_eq!(listen(&["--kinds", "--again"]).json()["listened"], 2);
    assert_eq!(heard(&e), "\"ced-mini\" \"perch-v2\"");
    // Lines from elsewhere replace both, and no model is asked again.
    let lines = e.root.path().join("lines");
    let line = format!(r#"{{"id": "{tone}", "source": "heard", "text": "Rain", "model": "x"}}"#);
    fs::write(&lines, line).unwrap();
    let v = e.tps(&["--json", "import", lines.to_str().unwrap()]).json();
    assert_eq!(v["replaced"]["heard"], 2);
    assert_eq!(listen(&["--kinds", "--species"]).json()["listened"], 0);
    assert_eq!(heard(&e), "\"x\"");

    let v = listen(&["--kinds", "--species", "--again"]).json();
    assert_eq!(
        (&v["listened"], &v["with_named_sound"]),
        (&2.into(), &1.into()),
        "{v}"
    );
    // The one without sound is done as well.
    assert_eq!(listen(&["--kinds"]).json()["listened"], 0);
    let v = e.tps(&["--json", "show", &id(&e, "tone")]).json();
    let heard = v["heard"].as_array().unwrap();
    assert_eq!(heard.len(), 2, "{v}");
    let by = |model: &str| heard.iter().find(|h| h["model"] == model).unwrap();
    assert_eq!(by("ced-mini")["text"], "Bird");
    assert_eq!(by("ced-mini")["start_s"], 0.0);
    assert!(by("perch-v2")["score"].as_f64().unwrap() > 0.9);
    let found = e.tps(&["search", "--heard", "bird", "--ids"]).stdout;
    assert_eq!(found.trim(), id(&e, "tone"));
}
