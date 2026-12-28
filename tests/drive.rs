//! Zips in Google Drive, through the stand-in for `gdrv` in `fixtures/bin`.

mod support;

use std::fs;

use serde_json::json;
use support::{Env, Ran, YEAR};

const FOLDER: &str = "gdrive:me/FOLDER";

struct Drive(Env);

impl Drive {
    /// Two zips in Drive: photos `a.jpg` and `b.jpg` with 3 MB between them,
    /// and `c.jpg`.
    fn new() -> Self {
        let e = Env::new();
        let of = |name: &str, bytes: Vec<u8>| (format!("{YEAR}/{name}"), bytes);
        e.zip(
            "takeout-001.zip",
            &[
                of("a.jpg", b"the photo a".to_vec()),
                of("large.jpg", vec![7; 3_000_000]),
                of("b.jpg", b"the photo b".to_vec()),
            ],
        );
        e.zip("takeout-002.zip", &[of("c.jpg", b"the photo c".to_vec())]);
        Drive(e)
    }

    fn run(&self, mode: &str, args: &[&str]) -> Ran {
        let fake = format!("{}/tests/fixtures/bin", env!("CARGO_MANIFEST_DIR"));
        let path = format!("{fake}:{}", std::env::var("PATH").unwrap());
        let drive = self.0.export();
        let env = [
            ("PATH", path.as_str()),
            ("FAKE_DRIVE", drive.to_str().unwrap()),
            ("FAKE_GDRV", mode),
            (
                "TPS_GDRV_SILENCE",
                if mode == "hangs" { "1" } else { "300" },
            ),
        ];
        self.0.tps_with(&env, args)
    }

    /// What gdrv was asked since the last time.
    fn calls(&self) -> Vec<String> {
        let file = self.0.export().join("calls");
        let said = fs::read_to_string(&file).unwrap_or_default();
        let _ = fs::remove_file(file);
        said.lines().map(str::to_string).collect()
    }

    fn get(&self, mode: &str, names: &[&str]) -> Ran {
        let out = self.0.root.path().join("out");
        let mut args = vec!["--json", "get", "-o", out.to_str().unwrap()];
        let ids: Vec<String> = names
            .iter()
            .map(|n| self.run("", &["search", "--ids", n]).stdout.trim().into())
            .collect();
        args.extend(ids.iter().map(String::as_str));
        self.run(mode, &args)
    }
}

#[test]
fn only_the_wanted_bytes_are_read() {
    let d = Drive::new();
    let report = d.run("", &["--json", "index", FOLDER]).json();
    assert_eq!((&report["read"], &report["items"]), (&json!(2), &json!(4)));
    d.calls();

    let report = d.get("", &["a.jpg", "b.jpg", "c.jpg"]).json();
    assert_eq!(report["failed"], json!([]));
    for name in ["a", "b", "c"] {
        let bytes = fs::read(d.0.root.path().join("out").join(format!("{name}.jpg"))).unwrap();
        assert_eq!(bytes, format!("the photo {name}").as_bytes());
    }
    let calls = d.calls();
    // Two to list the folder, then one for each zip.
    assert_eq!(calls.len(), 4, "{calls:?}");
    let asked: Vec<u64> = calls[2]
        .split(' ')
        .skip(2)
        .map(|r| {
            let (from, to) = r.split_once('-').unwrap();
            to.parse::<u64>().unwrap() - from.parse::<u64>().unwrap()
        })
        .collect();
    assert!(
        asked.len() == 2 && asked.iter().sum::<u64>() < 1_000,
        "{asked:?}"
    );
}

#[test]
fn an_unchanged_zip_is_not_read_again_and_a_deleted_one_is_forgotten() {
    let d = Drive::new();
    d.run("", &["--json", "index", "gdrive:me/id-takeout-001.zip"])
        .json();
    let report = d.run("", &["--json", "index", FOLDER]).json();
    assert_eq!(
        (&report["read"], &report["unchanged"]),
        (&json!(1), &json!(1))
    );

    fs::remove_file(d.0.export().join("takeout-002.zip")).unwrap();
    let report = d
        .run("", &["--json", "index", FOLDER, "--forget-missing"])
        .json();
    assert_eq!(
        (&report["forgotten"], &report["items"]),
        (&json!(1), &json!(3))
    );
}

#[test]
fn a_lapsed_sign_in_is_asked_about_once() {
    let d = Drive::new();
    d.run("", &["--json", "index", FOLDER]).json();
    d.calls();
    let ran = d.get("signed-out", &["a.jpg", "c.jpg"]);
    let report = ran.partial();
    for one in report["failed"].as_array().unwrap() {
        assert_eq!(one["code"], "sign_in");
        assert!(one["message"].as_str().unwrap().contains("lapsed"), "{one}");
    }
    assert_eq!(report["failed"].as_array().unwrap().len(), 2);
    assert_eq!(d.calls().len(), 1);

    let ran = d.run("signed-out", &["--json", "scan"]);
    assert_eq!(ran.code, 1);
    assert_eq!(d.calls().len(), 1);
    let report: serde_json::Value = serde_json::from_str(&ran.stdout).unwrap();
    assert_eq!((&report["failed"], &report["left"]), (&json!(0), &json!(4)));
}

#[test]
fn a_read_that_breaks_off_is_no_fault_of_the_photo() {
    let d = Drive::new();
    d.run("", &["--json", "index", FOLDER]).json();
    let ran = d.run("cut", &["--json", "scan"]);
    assert_eq!(ran.code, 1);
    let report: serde_json::Value = serde_json::from_str(&ran.stdout).unwrap();
    assert!(
        report["stopped"]
            .as_str()
            .unwrap()
            .contains("did not answer"),
        "{report}"
    );
    // Whatever was not reached is read by the next run.
    let left = report["left"].as_u64().unwrap();
    assert!(left >= 2, "{report}");
    d.calls();
    let report = d.run("", &["--json", "scan"]);
    let report: serde_json::Value = serde_json::from_str(&report.stdout).unwrap();
    assert_eq!(report["left"], 0);
    assert_eq!(d.calls().len(), 4);
}

#[test]
fn what_a_broken_read_did_not_bring_is_named_once() {
    let d = Drive::new();
    d.run("", &["--json", "index", FOLDER]).json();
    let names = ["a.jpg", "large.jpg", "b.jpg"];
    let report = d.get("cut", &names).partial();
    let (files, failed) = (
        report["items"].as_array().unwrap(),
        report["failed"].as_array().unwrap(),
    );
    assert_eq!((files.len(), failed.len()), (1, 2), "{report}");
    let mut ids: Vec<&str> = files
        .iter()
        .chain(failed)
        .map(|f| f["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 3);
    assert!(failed.iter().all(|f| f["code"] == "zip_unreadable"));
    let out = fs::read_dir(d.0.root.path().join("out")).unwrap();
    assert_eq!(out.count(), 1, "a part is left");
}

#[test]
fn a_zip_that_changed_in_drive_is_not_held_against_its_photos() {
    let d = Drive::new();
    d.run("", &["--json", "index", FOLDER]).json();
    let zip = d.0.export().join("takeout-002.zip");
    let size = fs::metadata(&zip).unwrap().len();
    fs::write(&zip, vec![0; usize::try_from(size).unwrap()]).unwrap();
    // Also when it was moved as well.
    for mode in ["moved", ""] {
        let report = d.run(mode, &["--json", "scan", "c.jpg"]).document();
        assert_eq!(
            (&report["zips_gone"], &report["failed"], &report["scanned"]),
            (&json!(1), &json!(0), &json!(0)),
            "{report}"
        );
    }
    let failed = d.run("", &["--json", "status"]).json()["scan_failed"].clone();
    assert_eq!(failed, 0);
}

#[test]
fn a_zip_that_moved_in_drive_is_not_read_again() {
    let d = Drive::new();
    d.run("", &["--json", "index", FOLDER]).json();
    d.calls();
    // Found where it is now, and also without being told.
    let report = d.run("moved", &["--json", "scan", "c.jpg"]).document();
    assert_eq!(report["zips_gone"], 0, "{report}");
    d.calls();
    let args = ["--json", "index", "gdrive:me/FOLDER2"];
    let report = d.run("moved", &args).json();
    assert_eq!(
        (&report["read"], &report["unchanged"]),
        (&json!(0), &json!(2))
    );
    assert_eq!(report["items"], 4);
    let calls = d.calls();
    assert!(!calls.iter().any(|c| c.starts_with("cat")), "{calls:?}");
}

#[test]
fn a_zip_without_photos_is_read_like_any_other() {
    let d = Drive::new();
    let page = (
        "Takeout/archive_browser.html".to_string(),
        b"<html>".to_vec(),
    );
    d.0.zip("takeout-003.zip", &[page]);
    let report = d.run("", &["--json", "index", FOLDER]).json();
    assert_eq!(
        (&report["read"], &report["failed"]),
        (&json!(3), &json!(0)),
        "{report}"
    );
    let again = d.run("", &["--json", "index", FOLDER]).json();
    assert_eq!(again["unchanged"], 3, "{again}");
}

#[test]
fn zips_that_are_not_reached_are_no_failures() {
    let d = Drive::new();
    let one = d.0.export().join("takeout-001.zip");
    let ran = d.run("lapses", &["--json", "index", FOLDER]);
    assert_eq!(ran.code, 3, "{}", ran.stdout);
    let args = ["--json", "index", one.to_str().unwrap(), FOLDER];
    let report = d
        .run("lapses", &[&args[..], &["--forget-missing"]].concat())
        .partial();
    assert_eq!(
        (&report["read"], &report["failed"], &report["not_reached"]),
        (&json!(1), &json!(0), &json!(2)),
        "{report}"
    );
    assert_eq!(report["forget_skipped"], true);
}

#[test]
fn a_drive_that_is_down_is_not_asked_for_ever() {
    let d = Drive::new();
    let of = |name: &str| (format!("{YEAR}/{name}"), name.as_bytes().to_vec());
    d.0.zip("takeout-003.zip", &[of("d.jpg")]);
    d.0.zip("takeout-004.zip", &[of("e.jpg")]);
    let reads = || d.calls().iter().filter(|c| c.starts_with("cat")).count();
    assert_eq!(d.run("down", &["--json", "index", FOLDER]).code, 5);
    assert_eq!(reads(), 2);

    d.run("", &["--json", "index", FOLDER]).json();
    d.calls();
    let report = d.run("down", &["--json", "scan"]).document();
    assert_eq!(
        (&report["failed"], &report["left"]),
        (&json!(0), &json!(6)),
        "{report}"
    );
    assert_eq!(reads(), 2);
    // Drive answers, however badly: every zip is tried.
    d.run("cut", &["--json", "scan"]).document();
    assert_eq!(reads(), 4);
}

#[test]
fn status_does_not_ask_drive() {
    let d = Drive::new();
    d.run("", &["--json", "index", FOLDER]).json();
    d.calls();
    let v = d.run("", &["--json", "status"]).json();
    assert_eq!(
        (&v["archives_in_drive"], &v["archives_missing"]),
        (&json!(2), &json!(0))
    );
    assert!(d.calls().is_empty());
}

#[test]
fn a_silent_gdrv_is_stopped() {
    let d = Drive::new();
    d.run("", &["--json", "index", FOLDER]).json();
    let started = std::time::Instant::now();
    let report = d.run("hangs", &["--json", "scan"]).document();
    assert!(started.elapsed().as_secs() < 60);
    let why = report["stopped"].as_str().unwrap();
    assert!(why.contains("brought nothing for 1 s"), "{why}");
    let report = d.run("", &["--json", "scan"]).document();
    assert_eq!(report["left"], 0, "{report}");
}

#[test]
fn a_zip_that_drive_says_too_little_of_is_an_error() {
    let d = Drive::new();
    let ran = d.run("no-md5", &["--json", "index", FOLDER]);
    assert_eq!(ran.code, 5, "{}", ran.stdout);
}

#[test]
fn an_address_that_names_nothing_is_said() {
    let d = Drive::new();
    assert_eq!(d.run("", &["index", "gdrive:me"]).code, 2);
    assert_eq!(d.run("", &["index", "gdrive:me/GONE"]).code, 4);
    assert_eq!(d.run("", &["index", "gdrive:other/FOLDER"]).code, 2);
    let missing = d.0.tps_with(&[("PATH", "/nowhere")], &["index", FOLDER]);
    assert_eq!(missing.code, 1);
    assert!(
        missing.stderr.contains("not installed"),
        "{}",
        missing.stderr
    );
}
