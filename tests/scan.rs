//! `scan` on an invented export with pictures drawn by the test.

mod support;

use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

use image::{ImageFormat, Rgb, RgbImage};
use serde_json::Value;
use support::{Env, YEAR};

/// A JPEG 600 by 300 pixels, red on the left and blue on the right.
fn jpeg() -> Vec<u8> {
    sized(600)
}

fn sized(width: u32) -> Vec<u8> {
    let im = RgbImage::from_fn(width, width / 2, |x, _| {
        if x < width / 2 {
            Rgb([200, 30, 30])
        } else {
            Rgb([30, 30, 200])
        }
    });
    let mut out = Cursor::new(Vec::new());
    im.write_to(&mut out, ImageFormat::Jpeg).unwrap();
    out.into_inner()
}

/// The same with EXIF: an invented camera, held on its side, and its clock.
fn with_exif() -> Vec<u8> {
    let plain = jpeg();
    let texts: [(u16, &[u8]); 3] = [
        (0x010f, b"Invented\0"),
        (0x0110, b"Model 1\0"),
        (0x0132, b"2021:06:01 09:30:00\0"),
    ];
    let mut tiff = b"II*\0\x08\0\0\0".to_vec();
    let entries = texts.len() as u16 + 1;
    tiff.extend(entries.to_le_bytes());
    let mut data_at = 8 + 2 + u32::from(entries) * 12 + 4;
    let mut data: Vec<u8> = Vec::new();
    for (i, (tag, text)) in texts.iter().enumerate() {
        if i == 2 {
            // Orientation 6: turn a quarter to the right to see it upright.
            tiff.extend([0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0]);
        }
        tiff.extend(tag.to_le_bytes());
        tiff.extend(2u16.to_le_bytes());
        tiff.extend((text.len() as u32).to_le_bytes());
        tiff.extend(data_at.to_le_bytes());
        data.extend(*text);
        data_at += text.len() as u32;
    }
    tiff.extend([0; 4]);
    tiff.extend(data);
    let mut out = plain[..2].to_vec();
    out.extend([0xff, 0xe1]);
    out.extend((tiff.len() as u16 + 8).to_be_bytes());
    out.extend(b"Exif\0\0");
    out.extend(tiff);
    out.extend(&plain[2..]);
    out
}

/// A video of 8 seconds: a red scene, then a moving test picture, with a tone.
fn video() -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("made.mp4");
    let made = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=red:s=320x180:d=4:r=10",
        ])
        .args(["-f", "lavfi", "-i", "testsrc=s=320x180:d=4:r=10"])
        .args(["-f", "lavfi", "-i", "sine=440:d=8"])
        .args(["-filter_complex", "[0][1]concat=n=2:v=1[v]", "-map", "[v]"])
        .args(["-map", "2:a", "-g", "10"])
        .args(["-metadata", "location=+64.1300-021.8900/"])
        .arg(&path)
        .status()
        .expect("these tests need ffmpeg");
    assert!(made.success());
    fs::read(path).unwrap()
}

fn env() -> Env {
    let e = Env::new();
    e.zip(
        "takeout-001.zip",
        &[
            (format!("{YEAR}/plain.jpg"), jpeg()),
            (format!("{YEAR}/camera.jpg"), with_exif()),
            (format!("{YEAR}/broken.jpg"), b"not a picture".to_vec()),
        ],
    );
    let export = e.export();
    e.tps(&[
        "--json",
        "index",
        export.to_str().unwrap(),
        "--home-zone",
        "Europe/Paris",
    ])
    .json();
    e
}

fn item(e: &Env, name: &str) -> Value {
    let v = e.tps(&["--json", "search", name]).json();
    let id = v["items"][0]["id"].as_str().unwrap().to_string();
    e.tps(&["--json", "show", &id]).json()
}

#[test]
fn the_photo_says_its_camera_time_and_size() {
    let e = env();
    assert!(item(&e, "camera").get("taken").is_none());
    let report = e.tps(&["--json", "scan"]).partial();
    assert_eq!(report["schema"], "scan-report/v1");
    assert_eq!(
        (&report["scanned"], &report["failed"]),
        (&2.into(), &1.into())
    );

    let v = item(&e, "camera");
    assert_eq!(
        (&v["make"], &v["model"]),
        (&"Invented".into(), &"Model 1".into())
    );
    assert_eq!(v["taken"], "2021-06-01T09:30:00+02:00");
    assert_eq!(v["time_source"], "camera");
    assert_eq!((&v["width"], &v["height"]), (&300.into(), &600.into()));

    // The small copy is upright too: red, once on the left, is now on top.
    let small = image::open(v["small_copy"].as_str().unwrap())
        .unwrap()
        .to_rgb8();
    let (top, bottom) = (small.get_pixel(150, 100), small.get_pixel(150, 500));
    assert!(top[0] > 150 && bottom[2] > 150, "{top:?} {bottom:?}");
    assert!(item(&e, "broken")["scan_error"].is_string());
}

#[test]
fn a_run_goes_on_where_the_last_one_stopped() {
    let e = env();
    let run = |args: &[&str]| {
        let mut all = vec!["--json", "scan", "--jobs", "1", "--small", "100"];
        all.extend(args);
        let ran = e.tps(&all);
        let v = ran.document();
        let n = |key: &str| v[key].as_u64().unwrap();
        assert_eq!(ran.code, i32::from(n("failed") > 0));
        (n("scanned"), n("failed"), n("left"))
    };
    let (a, b, left) = run(&["--limit", "1"]);
    assert_eq!((a + b, left), (1, 2), "what --limit leaves out is left");
    // So small a limit makes each photo a batch of its own.
    let (c, d, left) = run(&["--scratch-limit", "0.0000001"]);
    assert_eq!((a + c, b + d, left), (2, 1, 0));
    assert_eq!(run(&[]), (0, 0, 0));
    assert_eq!(run(&["--retry-failed"]), (0, 1, 0));
    assert_eq!(run(&["--again"]), (2, 1, 0));
    let library = e.root.path().join("library");
    assert!(!library.join("scratch").exists(), "scratch files are left");
    let v = item(&e, "plain");
    let small = image::open(v["small_copy"].as_str().unwrap()).unwrap();
    assert_eq!((small.width(), small.height()), (100, 50));
}

#[test]
fn a_small_copy_wanted_later_is_made_later() {
    let e = env();
    e.tps(&["--json", "scan", "--small", "0"]).partial();
    assert!(item(&e, "plain")["small_copy"].is_null());
    assert_eq!(e.tps(&["--json", "scan"]).json()["scanned"], 2);
    assert!(item(&e, "plain")["small_copy"].is_string());
    assert_eq!(e.tps(&["--json", "scan"]).json()["scanned"], 0);
}

#[test]
fn a_fault_of_the_disk_is_not_held_against_the_photos() {
    let e = env();
    // Where the small copies go there is a file in the way.
    let way = e.root.path().join("library/small");
    fs::write(&way, "").unwrap();
    let v = e.tps(&["--json", "scan"]).partial();
    assert_eq!(v["scanned"], 0);
    assert!(v["stopped"].as_str().unwrap().contains("small"), "{v}");
    fs::remove_file(&way).unwrap();
    let v = e.tps(&["--json", "scan"]).document();
    assert_eq!((&v["scanned"], &v["left"]), (&2.into(), &0.into()));
}

#[test]
fn what_a_stopped_run_read_is_found() {
    let e = env();
    e.tps(&["--json", "scan"]).partial();
    let db = rusqlite::Connection::open(e.root.path().join("library/index.sqlite")).unwrap();
    // As a run leaves it that was killed before its end.
    db.execute_batch(
        "UPDATE facts SET make = 'Invented' WHERE error IS NULL;
         UPDATE settings SET value = '1' WHERE key = 'stale'",
    )
    .unwrap();
    assert_eq!(item(&e, "plain")["make"], "Invented");
    let stale: String = db
        .query_row("SELECT value FROM settings WHERE key = 'stale'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(stale, "0");
}

#[test]
fn it_stops_before_the_disk_is_full() {
    let e = env();
    let v = e
        .tps(&["--json", "scan", "--keep-free", "1000000000"])
        .partial();
    assert_eq!((&v["scanned"], &v["left"]), (&0.into(), &3.into()));
    assert!(v["stopped"].is_string());
}

#[test]
fn photos_whose_zip_is_gone_are_counted_and_stay_to_be_scanned() {
    let e = env();
    let (zip, away) = (
        e.export().join("takeout-001.zip"),
        e.root.path().join("away"),
    );
    fs::rename(&zip, &away).unwrap();
    let v = e.tps(&["--json", "scan"]).json();
    assert_eq!((&v["scanned"], &v["zips_gone"]), (&0.into(), &3.into()));
    fs::rename(&away, &zip).unwrap();
    let v = e.tps(&["--json", "scan"]).partial();
    assert_eq!((&v["scanned"], &v["failed"]), (&2.into(), &1.into()));
}

#[test]
fn a_damaged_photo_keeps_no_other_out() {
    let e = env();
    e.zip(
        "takeout-002.zip",
        &[(
            format!("{YEAR}/other.jpg"),
            [jpeg(), b"more".to_vec()].concat(),
        )],
    );
    e.index();
    let zip = e.export().join("takeout-001.zip");
    let time = fs::metadata(&zip).unwrap().modified().unwrap();
    let mut bytes = fs::read(&zip).unwrap();
    // In the first photo's bytes, so that its checksum is wrong.
    bytes[200] ^= 0xff;
    fs::write(&zip, bytes).unwrap();
    let file = fs::File::options().write(true).open(&zip).unwrap();
    file.set_modified(time).unwrap();
    let v = e.tps(&["--json", "scan"]).partial();
    assert_eq!(
        (&v["scanned"], &v["failed"], &v["left"]),
        (&2.into(), &2.into(), &0.into())
    );
    let why = item(&e, "plain")["scan_error"].clone();
    assert!(why.as_str().unwrap().contains("checksum"), "{why}");
}

#[cfg(unix)]
#[test]
fn what_it_keeps_is_for_its_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    let library = e.root.path().join("library");
    fs::set_permissions(&library, fs::Permissions::from_mode(0o755)).unwrap();
    e.tps(&["--json", "scan"]).partial();
    let small = item(&e, "plain")["small_copy"].clone();
    for path in [
        small.as_str().unwrap().into(),
        library.join("small"),
        library.join("index.sqlite"),
        library.join("pass.lock"),
    ] {
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{}", path.display());
    }
}

#[test]
fn photos_of_one_moment_are_grouped() {
    let e = Env::new();
    let name = |s: u32| format!("{YEAR}/IMG_20210601_0930{s:02}.jpg");
    e.zip(
        "takeout-001.zip",
        &[
            (name(0), jpeg()),
            (name(4), sized(500)),
            (name(50), sized(400)),
        ],
    );
    e.index();
    e.tps(&["--json", "scan"]).json();
    let early = e.tps(&["search", "--one-per-moment"]);
    assert!(early.stderr.contains("tps moments"), "{}", early.stderr);
    let v = e.tps(&["--json", "moments"]).json();
    assert_eq!((&v["moments"], &v["photos"]), (&1.into(), &2.into()));

    let ids = |args: &[&str]| {
        let mut all = vec!["search", "--ids"];
        all.extend(args);
        e.tps(&all).stdout.lines().count()
    };
    assert_eq!(ids(&[]), 3);
    assert_eq!(ids(&["--one-per-moment"]), 2);
    // The group's first is not found, so its second stands for it.
    assert_eq!(ids(&["--one-per-moment", "20210601_093004"]), 1);

    // A photo that comes later joins without another `moments`.
    e.zip("takeout-002.zip", &[(name(7), sized(300))]);
    e.index();
    assert_eq!(ids(&["--one-per-moment"]), 3, "not scanned yet");
    e.tps(&["--json", "scan"]).json();
    assert_eq!(ids(&[]), 4);
    assert_eq!(ids(&["--one-per-moment"]), 2);
    assert_eq!(e.tps(&["moments", "--look-distance", "65"]).code, 2);
}

#[test]
fn a_video_says_its_length_and_gives_frames_and_a_sheet() {
    let e = Env::new();
    e.zip(
        "takeout-001.zip",
        &[(format!("{YEAR}/VID_20210601_093000.mp4"), video())],
    );
    e.index();
    let report = e.tps(&["--json", "scan", "--frame-every", "3"]).json();
    assert_eq!(report["scanned"], 1);
    let v = item(&e, "VID_20210601_093000");
    assert_eq!(v["duration_s"], 8.0);
    assert_eq!(v["fps"], 10.0);
    assert_eq!((&v["width"], &v["height"]), (&320.into(), &180.into()));
    assert_eq!(v["audio_codec"], "aac");
    assert_eq!(v["place"], "Reykjavík");
    let frames: Vec<(f64, &str)> = v["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["at_s"].as_f64().unwrap(), f["why"].as_str().unwrap()))
        .collect();
    assert_eq!(
        frames,
        [
            (0.0, "first"),
            (3.0, "interval"),
            (4.0, "scene"),
            (7.0, "interval")
        ]
    );
    assert!(fs::metadata(v["frames"][3]["path"].as_str().unwrap()).is_ok());
    let sheet = image::open(v["small_copy"].as_str().unwrap()).unwrap();
    assert_eq!((sheet.width(), sheet.height()), (640, 360));

    let found = |args: &[&str]| {
        let mut all = vec!["search", "--ids"];
        all.extend(args);
        e.tps(&all).stdout.lines().count()
    };
    assert_eq!(found(&["--longer", "7", "--shorter", "9"]), 1);
    assert_eq!(found(&["--longer", "9"]), 0);
    assert_eq!(found(&["--longer", "8", "--shorter", "8"]), 1);
    assert_eq!(found(&["--shorter", "7"]), 0);
    for wrong in ["nan", "-1"] {
        assert_eq!(e.tps(&["search", &format!("--longer={wrong}")]).code, 2);
    }
    assert_eq!(e.tps(&["scan", "--longer", "7"]).code, 2);

    // A scan that cannot be stored leaves the frames of the one before.
    let small = PathBuf::from(v["small_copy"].as_str().unwrap());
    fs::remove_file(&small).unwrap();
    fs::create_dir(&small).unwrap();
    let again = [
        "--json",
        "scan",
        "--again",
        "--longer",
        "7",
        "--frame-every",
        "9",
    ];
    assert!(e.tps(&again).partial()["stopped"].is_string());
    let on_disk = || {
        let first = PathBuf::from(v["frames"][0]["path"].as_str().unwrap());
        let folder = first.parent().unwrap();
        let beside = fs::read_dir(folder.parent().unwrap()).unwrap().count();
        (fs::read_dir(folder).unwrap().count(), beside)
    };
    assert_eq!(item(&e, "VID_20210601_093000")["frames"], v["frames"]);
    assert_eq!(on_disk(), (4, 1));
    fs::remove_dir(&small).unwrap();
    assert_eq!(e.tps(&again).json()["scanned"], 1);
    let frames = item(&e, "VID_20210601_093000")["frames"].clone();
    assert_eq!(frames.as_array().unwrap().len(), 2, "{frames}");
    assert_eq!(on_disk(), (2, 1));
}

#[test]
fn a_motion_photos_video_is_left_out_unless_asked_for() {
    let e = Env::new();
    let name = "IMG_20210203_120000.jpg";
    e.zip(
        "takeout-001.zip",
        &[
            (format!("{YEAR}/{name}"), jpeg()),
            (format!("{YEAR}/IMG_20210203_120000.mp4"), video()),
            (
                format!("{YEAR}/{name}.supplemental-metadata.json"),
                support::fixture("photo-with-position.json"),
            ),
        ],
    );
    e.index();
    assert_eq!(e.tps(&["--json", "scan"]).json()["scanned"], 1);
    assert_eq!(e.tps(&["--json", "scan", "--motion"]).json()["scanned"], 1);
}

#[test]
fn a_damaged_video_fails_alone() {
    let e = Env::new();
    e.zip(
        "takeout-001.zip",
        &[
            (format!("{YEAR}/broken.mp4"), b"not a video".to_vec()),
            (format!("{YEAR}/whole.jpg"), jpeg()),
        ],
    );
    e.index();
    let v = e.tps(&["--json", "scan"]).partial();
    assert_eq!((&v["scanned"], &v["failed"]), (&1.into(), &1.into()));
    let why = item(&e, "broken")["scan_error"].clone();
    assert!(why.as_str().unwrap().contains("ffprobe"), "{why}");
    for wrong in [["--frame-every", "0"], ["--scene-score", "1.5"]] {
        assert_eq!(e.tps(&["scan", wrong[0], wrong[1]]).code, 2, "{wrong:?}");
    }
}

#[test]
fn without_ffmpeg_the_report_counts_the_videos_left_out() {
    let e = Env::new();
    e.zip(
        "takeout-001.zip",
        &[
            (format!("{YEAR}/a.mp4"), b"not read".to_vec()),
            (format!("{YEAR}/whole.jpg"), jpeg()),
        ],
    );
    e.index();
    let out = assert_cmd::Command::cargo_bin("tps")
        .unwrap()
        .env("TPS_LIBRARY", e.root.path().join("library"))
        .env("PATH", e.root.path())
        .args(["--json", "--quiet", "scan"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (&v["scanned"], &v["videos_left_out"]),
        (&1.into(), &1.into())
    );
}
