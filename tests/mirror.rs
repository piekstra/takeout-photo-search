//! `mirror` to a folder on disk and to the stand-in for Drive.

mod support;

use std::fs;
use std::path::Path;

use serde_json::Value;
use support::{Env, YEAR};

fn picture(shade: u8) -> Vec<u8> {
    let image = image::RgbImage::from_fn(64, 48, |x, y| {
        image::Rgb([shade, (x * 4) as u8, (y * 5) as u8])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
    out.into_inner()
}

fn scanned() -> Env {
    let e = Env::new();
    e.zip(
        "takeout-001.zip",
        &[
            (format!("{YEAR}/a.jpg"), picture(10)),
            (format!("{YEAR}/b.jpg"), picture(200)),
        ],
    );
    e.index();
    assert_eq!(e.tps(&["--json", "scan"]).json()["scanned"], 2);
    e
}

fn names(folder: &Path) -> Vec<String> {
    let mut all: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|f| f.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    all.sort();
    all
}

fn unpack(zip: &Path, to: &Path) {
    let file = fs::File::open(zip).unwrap();
    zip::ZipArchive::new(file).unwrap().extract(to).unwrap();
}

#[test]
fn a_mirror_is_a_library_again_and_grows_by_what_is_new() {
    let e = scanned();
    let to = e.root.path().join("mirror");
    let mirror = || -> Value { e.tps(&["--json", "mirror", to.to_str().unwrap()]).json() };
    assert_eq!(mirror()["files"], 2);
    let first = names(&to);
    assert_eq!(first.len(), 2, "{first:?}");

    let library = e.root.path().join("again");
    fs::create_dir(&library).unwrap();
    for name in &first {
        unpack(&to.join(name), &library);
    }
    let again = [("TPS_LIBRARY", library.to_str().unwrap())];
    let v = e.tps_with(&again, &["--json", "search"]).json();
    assert_eq!(v["total"], 2);
    let id = v["items"][0]["id"].as_str().unwrap();
    assert!(library
        .join(format!("small/{}/{id}.jpg", &id[..2]))
        .is_file());

    // It goes on where the first one was, though its files have other times.
    let args = ["--json", "mirror", to.to_str().unwrap()];
    assert_eq!(e.tps_with(&again, &args).json()["files"], 0);
    let changed = library.join(format!("small/{}/{id}.jpg", &id[..2]));
    fs::write(changed, "other").unwrap();
    assert_eq!(e.tps_with(&again, &args).json()["files"], 1);
    for name in names(&to).iter().filter(|n| !first.contains(n)) {
        fs::remove_file(to.join(name)).unwrap();
    }

    assert_eq!(mirror()["files"], 0);
    assert_eq!(names(&to), first, "only the index is written again");
    // Someone took a zip away.
    let files = first.iter().find(|n| n.starts_with("tps-files")).unwrap();
    fs::remove_file(to.join(files)).unwrap();
    assert_eq!(mirror()["files"], 2);
}

#[test]
fn what_changed_goes_again_in_zips_of_the_size_asked_for() {
    let e = Env::new();
    let noise = |seed: u32| {
        let image = image::RgbImage::from_fn(1_024, 1_024, |x, y| {
            let n = (x * 31 + y * 1_009 + seed).wrapping_mul(2_654_435_761) >> 8;
            image::Rgb([n as u8, (n >> 8) as u8, (n >> 16) as u8])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        image.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
        out.into_inner()
    };
    let two = [("a.jpg", noise(1)), ("b.jpg", noise(2))].map(|(n, b)| (format!("{YEAR}/{n}"), b));
    e.zip("takeout-001.zip", &two);
    e.index();
    e.tps(&["--json", "scan"]).json();
    let to = e.root.path().join("mirror");
    let mirror = |more: &[&str]| {
        let mut args = vec!["--json", "mirror", to.to_str().unwrap()];
        args.extend(more);
        e.tps(&args)
    };

    let full = mirror(&["--keep-free", "1000000000"]).partial();
    assert_eq!((&full["files"], &full["left"]), (&0.into(), &2.into()));
    assert_eq!(full["index"], false);
    assert!(full["stopped"].as_str().unwrap().contains("--keep-free"));
    assert_eq!(names(&to).len(), 0);
    assert_eq!(mirror(&["--bundle-size", "0"]).code, 2);

    assert_eq!(mirror(&["--bundle-size", "1"]).json()["files"], 2);
    let files = |all: Vec<String>| all.iter().filter(|n| n.contains("files")).count();
    // Together the two are more than 1 MB.
    assert_eq!(files(names(&to)), 2);

    // Room for the index is asked for too.
    let full = mirror(&["--keep-free", "1000000000"]).partial();
    assert_eq!(
        (&full["files"], &full["left"], &full["index"]),
        (&0.into(), &0.into(), &false.into())
    );

    let id = e.tps(&["search", "--ids", "a.jpg"]).stdout;
    let id = id.trim();
    let small = format!("library/small/{}/{id}.jpg", &id[..2]);
    fs::write(e.root.path().join(small), picture(3)).unwrap();
    assert_eq!(mirror(&[]).json()["files"], 1);
}

#[test]
fn the_export_and_the_library_are_no_place_for_it() {
    let e = scanned();
    let export = e.export();
    let library = e.root.path().join("library/copy");
    for bad in [&export, &library] {
        let ran = e.tps(&["mirror", bad.to_str().unwrap()]);
        assert_eq!(ran.code, 2, "{}", ran.stderr);
    }
    assert_eq!(names(&export), ["takeout-001.zip"]);
    assert!(!library.exists(), "made before it was refused");
    for wrong in ["-1", "nan", "inf"] {
        let flag = format!("--keep-free={wrong}");
        assert_eq!(e.tps(&["mirror", "elsewhere", &flag]).code, 2, "{wrong}");
    }
}

#[test]
fn a_mirror_is_not_indexed() {
    let e = scanned();
    let to = e.root.path().join("mirror");
    e.tps(&["--json", "mirror", to.to_str().unwrap()]).json();
    let zip = to.join("tps-files-000001.zip");
    for source in [&to, &zip] {
        let ran = e.tps(&["index", source.to_str().unwrap()]);
        assert_eq!(ran.code, 2, "{}", ran.stderr);
        assert!(ran.stderr.contains("tps mirror"), "{}", ran.stderr);
    }
    assert_eq!(e.tps(&["--json", "status"]).json()["archives"], 1);
}

#[test]
fn a_run_that_stops_on_the_way_goes_on_later() {
    let e = scanned();
    let to = e.root.path().join("mirror");
    let mirror = || e.tps(&["--json", "mirror", to.to_str().unwrap()]);
    // Takes no room itself, and has more bytes than this disk has free.
    let folder = e.root.path().join("library/sound/zz");
    fs::create_dir_all(&folder).unwrap();
    let huge = fs::File::create(folder.join("huge.m4a")).unwrap();
    huge.set_len(8 << 40).unwrap();
    let v = mirror().partial();
    assert_eq!(
        (&v["files"], &v["left"], &v["index"]),
        (&2.into(), &1.into(), &false.into()),
        "{v}"
    );
    assert_eq!(names(&to), ["tps-files-000001.zip"]);
    huge.set_len(10).unwrap();
    assert_eq!(mirror().json()["files"], 1);
    let all = [
        "tps-files-000001.zip",
        "tps-files-000002.zip",
        "tps-index.zip",
    ];
    assert_eq!(names(&to), all);
}

#[test]
fn it_goes_to_drive_too() {
    let e = scanned();
    let drive = e.root.path().join("drive");
    fs::create_dir(&drive).unwrap();
    let fake = format!("{}/tests/fixtures/bin", env!("CARGO_MANIFEST_DIR"));
    let path = format!("{fake}:{}", std::env::var("PATH").unwrap());
    let env = [
        ("PATH", path.as_str()),
        ("FAKE_DRIVE", drive.to_str().unwrap()),
    ];
    for files in [2, 0] {
        let v = e
            .tps_with(&env, &["--json", "mirror", "gdrive:me/FOLDER"])
            .json();
        assert_eq!(v["files"], files);
    }
    let there = names(&drive);
    assert_eq!(there.len(), 3, "the files, the index, the calls: {there:?}");

    // The upload arrives, but the run hears nothing of it.
    let id = e.tps(&["search", "--ids", "a.jpg"]).stdout;
    let small = format!("library/small/{}/{}.jpg", &id[..2], id.trim());
    fs::write(e.root.path().join(small), picture(3)).unwrap();
    let args = ["--json", "mirror", "gdrive:me/FOLDER"];
    let cut = [&env[..], &[("FAKE_GDRV", "cp-cut")]].concat();
    assert_eq!(e.tps_with(&cut, &args).code, 5);
    let left = names(&drive);
    assert_eq!(left.len(), 4, "{left:?}");
    assert_eq!(e.tps_with(&env, &args).json()["files"], 1);
    assert_eq!(names(&drive), left, "the zip that was left is replaced");
}
