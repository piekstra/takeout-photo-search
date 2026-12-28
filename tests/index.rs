//! `index`, `status` and `show` on an invented export.

mod support;

use std::fs;

use support::{fixture, Env, ALBUM, YEAR};

const PHOTO: &[u8] = b"an invented photo";
const VIDEO: &[u8] = b"an invented video, a little longer";

fn id(bytes: &[u8]) -> String {
    let mut crc = flate2::Crc::new();
    crc.update(bytes);
    format!("{:08x}-{:x}", crc.sum(), bytes.len())
}

/// The photo is in its year folder in one zip and in an album in the other,
/// which also has the year folder's sidecar for it.
fn two_zips(e: &Env) {
    e.zip(
        "takeout-001.zip",
        &[
            (format!("{YEAR}/IMG_20210203_120000.jpg"), PHOTO.to_vec()),
            (format!("{YEAR}/VID_20210710_173000.mp4"), VIDEO.to_vec()),
            (
                format!("{YEAR}/VID_20210710_173000.mp4.supplemental-metadata.json"),
                fixture("video-without-position.json"),
            ),
            ("Takeout/Mail/picture.jpg".into(), b"not a photo".to_vec()),
        ],
    );
    second_zip(e);
}

fn second_zip(e: &Env) {
    e.zip(
        "takeout-002.zip",
        &[
            (
                format!("{YEAR}/IMG_20210203_120000.jpg.supplemental-metadata.json"),
                fixture("photo-with-position.json"),
            ),
            (format!("{ALBUM}/IMG_20210203_120000.jpg"), PHOTO.to_vec()),
            (
                format!("{ALBUM}/metadata.json"),
                fixture("album-metadata.json"),
            ),
            (
                "Takeout/Google Photos/print-order.json".into(),
                fixture("print-order.json"),
            ),
        ],
    );
}

#[test]
fn a_photo_gets_what_its_sidecar_in_another_zip_says() {
    let e = Env::new();
    two_zips(&e);
    let report = e.index();
    assert_eq!(report["schema"], "index-report/v1");
    assert_eq!((&report["read"], &report["items"]), (&2.into(), &2.into()));

    let v = e.tps(&["--json", "show", &id(PHOTO)]).json();
    assert_eq!(v["schema"], "item/v1");
    assert_eq!(v["kind"], "photo");
    assert_eq!(v["taken"], "2021-02-03T12:00:00+00:00");
    assert_eq!(v["zone_source"], "place");
    assert_eq!(v["place"], "Reykjavík");
    assert_eq!(v["country"], "Iceland");
    assert_eq!(v["people"], serde_json::json!(["Person One", "Person Two"]));
    assert_eq!(v["albums"], serde_json::json!(["Harbour: a day out"]));
    assert_eq!(v["caption"], "Boats in the harbour");
    assert_eq!(v["favorite"], true);
    assert_eq!(v["files"].as_array().unwrap().len(), 2);
}

#[test]
fn a_video_without_a_position_takes_its_zone_from_its_name() {
    let e = Env::new();
    two_zips(&e);
    e.index();
    let v = e.tps(&["--json", "show", &id(VIDEO)[..6]]).json();
    assert_eq!(v["kind"], "video");
    assert_eq!(v["taken"], "2021-07-10T17:30:00+02:00");
    assert_eq!(v["zone_source"], "name");
    assert!(v.get("place").is_none() && v.get("lat").is_none(), "{v}");
}

#[test]
fn a_second_run_reads_only_what_is_new() {
    let e = Env::new();
    two_zips(&e);
    fs::remove_file(e.export().join("takeout-002.zip")).unwrap();
    e.index();
    let v = e.tps(&["--json", "show", &id(PHOTO)]).json();
    assert_eq!(v["time_source"], "name");
    assert!(v.get("people").is_none());

    second_zip(&e);
    let report = e.index();
    assert_eq!(
        (&report["read"], &report["unchanged"]),
        (&1.into(), &1.into())
    );
    let v = e.tps(&["--json", "show", &id(PHOTO)]).json();
    assert_eq!(v["time_source"], "google");
    assert_eq!(v["place"], "Reykjavík");
    assert_eq!(e.index()["items"], 2);
}

#[test]
fn a_damaged_zip_is_named_and_the_others_are_read() {
    let e = Env::new();
    two_zips(&e);
    let whole = fs::read(e.export().join("takeout-001.zip")).unwrap();
    fs::write(e.export().join("cut.zip"), &whole[..whole.len() / 2]).unwrap();
    let export = e.export();
    let ran = e.tps(&["--json", "index", export.to_str().unwrap()]);
    assert_eq!(ran.code, 1);
    let report: serde_json::Value = serde_json::from_str(&ran.stdout).unwrap();
    assert_eq!((&report["read"], &report["failed"]), (&2.into(), &1.into()));
    assert_eq!(report["warnings"][0]["archive"], "cut.zip");
}

#[test]
fn indexing_changes_nothing_in_the_export() {
    let e = Env::new();
    two_zips(&e);
    let read = || {
        let mut all: Vec<_> = fs::read_dir(e.export())
            .unwrap()
            .map(|f| f.unwrap().path())
            .map(|p| (p.clone(), fs::read(p).unwrap()))
            .collect();
        all.sort();
        all
    };
    let before = read();
    e.index();
    assert!(before == read());
}

#[test]
fn status_counts_and_a_missing_index_is_exit_4() {
    let e = Env::new();
    assert_eq!(e.tps(&["status"]).code, 4);
    assert_eq!(e.tps(&["index", "/no/such/folder"]).code, 4);
    two_zips(&e);
    e.index();
    let v = e.tps(&["--json", "status"]).json();
    assert_eq!((&v["photos"], &v["videos"]), (&1.into(), &1.into()));
    assert_eq!(
        (&v["first"], &v["last"]),
        (&"2021-02-03".into(), &"2021-07-10".into())
    );
    assert_eq!(e.tps(&["show", "ffff"]).code, 4);
    assert_eq!(e.tps(&["show", "not an id"]).code, 2);
    let bad_zone = e.tps(&["index", ".", "--home-zone", "Nowhere"]);
    assert_eq!(bad_zone.code, 2);
}

#[cfg(unix)]
#[test]
fn the_library_is_for_its_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let e = Env::new();
    two_zips(&e);
    e.index();
    let library = e.root.path().join("library");
    let mode = |p: &std::path::Path| fs::metadata(p).unwrap().permissions().mode();
    assert_eq!(mode(&library) & 0o077, 0);

    // A folder that was there keeps its mode; the index in it is private.
    let open = e.root.path().join("open");
    fs::create_dir(&open).unwrap();
    fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
    let (export, folder) = (e.export(), open.to_str().unwrap());
    e.tps(&["--library", folder, "index", export.to_str().unwrap()]);
    assert_eq!(mode(&open) & 0o777, 0o755);
    assert_eq!(mode(&open.join("index.sqlite")) & 0o777, 0o600);
}

#[test]
fn moved_zips_are_not_read_again_and_missing_ones_can_be_forgotten() {
    let e = Env::new();
    two_zips(&e);
    e.index();
    let elsewhere = e.root.path().join("elsewhere");
    fs::rename(e.export(), &elsewhere).unwrap();
    let missing = || e.tps(&["--json", "status"]).json()["archives_missing"].clone();
    assert_eq!(missing(), 2);
    let run = |more: &[&str]| {
        let mut args = vec!["--json", "index", elsewhere.to_str().unwrap()];
        args.extend(more);
        e.tps(&args).json()
    };
    let report = run(&[]);
    assert_eq!(
        (&report["read"], &report["unchanged"]),
        (&0.into(), &2.into())
    );
    assert_eq!(missing(), 0);

    fs::remove_file(elsewhere.join("takeout-001.zip")).unwrap();
    assert_eq!(run(&[])["items"], 2);
    let ran = e.tps(&["index", elsewhere.to_str().unwrap(), "--forget-missing"]);
    assert!(ran.stderr.contains("takeout-001.zip"), "{}", ran.stderr);
    let report = e.tps(&["--json", "status"]).json();
    let left = [
        &report["photos"],
        &report["videos"],
        &report["archives_missing"],
    ];
    assert_eq!(left, [1, 0, 0]);
}

#[test]
fn another_home_zone_changes_what_is_read_already() {
    let e = Env::new();
    e.zip(
        "takeout-001.zip",
        &[(format!("{YEAR}/IMG_20210203_120000.jpg"), PHOTO.to_vec())],
    );
    let export = e.export();
    for (zone, taken) in [
        ("Europe/Paris", "2021-02-03T12:00:00+01:00"),
        ("Asia/Tokyo", "2021-02-03T12:00:00+09:00"),
    ] {
        let source = export.to_str().unwrap();
        e.tps(&["--json", "index", source, "--home-zone", zone])
            .json();
        let v = e.tps(&["--json", "show", &id(PHOTO)]).json();
        assert_eq!(v["taken"], taken);
        assert_eq!(e.tps(&["--json", "status"]).json()["home_zone"], zone);
    }
}

#[test]
fn an_error_of_the_index_is_not_called_a_damaged_zip() {
    let e = Env::new();
    two_zips(&e);
    e.index();
    let db = rusqlite::Connection::open(e.root.path().join("library/index.sqlite")).unwrap();
    db.execute_batch("DELETE FROM archives; DROP TABLE album_folders")
        .unwrap();
    drop(db);
    let export = e.export();
    let ran = e.tps(&["index", export.to_str().unwrap()]);
    assert_eq!(ran.code, 1);
    assert!(ran.stderr.contains("the index:"), "{}", ran.stderr);
    assert!(!ran.stderr.contains("warning"), "{}", ran.stderr);
}

#[test]
fn zips_on_a_disk_that_is_not_connected_are_not_forgotten() {
    let e = Env::new();
    two_zips(&e);
    e.index();
    let away = e.root.path().join("away");
    fs::rename(e.export(), &away).unwrap();
    // The empty folder a disk leaves behind.
    fs::create_dir(e.export()).unwrap();
    let other = e.root.path().join("other");
    fs::create_dir(&other).unwrap();
    fs::copy(away.join("takeout-002.zip"), other.join("new.zip")).unwrap();
    let args = ["--json", "index", other.to_str().unwrap()];
    let report = e.tps(&[&args[..], &["--forget-missing"]].concat()).json();
    assert_eq!(
        (&report["forgotten"], &report["items"]),
        (&0.into(), &2.into())
    );
}

#[test]
fn a_zip_that_became_unreadable_is_not_a_missing_one() {
    let e = Env::new();
    two_zips(&e);
    e.index();
    fs::write(e.export().join("takeout-002.zip"), b"half of a download").unwrap();
    let export = e.export();
    let ran = e.tps(&[
        "--json",
        "index",
        export.to_str().unwrap(),
        "--forget-missing",
    ]);
    assert_eq!(ran.code, 1);
    let report: serde_json::Value = serde_json::from_str(&ran.stdout).unwrap();
    assert_eq!(
        (&report["failed"], &report["forgotten"], &report["items"]),
        (&1.into(), &0.into(), &2.into())
    );
}

#[test]
fn items_another_tps_derived_are_derived_again() {
    let e = Env::new();
    two_zips(&e);
    e.index();
    let by_another = || {
        let db = rusqlite::Connection::open(e.root.path().join("library/index.sqlite")).unwrap();
        db.execute_batch(
            "UPDATE items SET place = 'Elsewhere';
             UPDATE settings SET value = '0' WHERE key = 'derived_with'",
        )
        .unwrap();
    };
    by_another();
    let quiet = e.tps(&["--quiet", "--json", "show", &id(PHOTO)]);
    assert_eq!(quiet.json()["place"], "Reykjavík");
    assert_eq!(quiet.stderr, "");
    by_another();
    let ran = e.tps(&["--json", "show", &id(PHOTO)]);
    assert_eq!(ran.json()["place"], "Reykjavík");
    assert!(ran.stderr.contains("up to date"), "{}", ran.stderr);
    let again = e.tps(&["show", &id(PHOTO)]);
    assert!(!again.stderr.contains("up to date"), "{}", again.stderr);
}

#[test]
fn a_search_beside_a_running_index_leaves_the_bringing_up_to_date_to_it() {
    let e = Env::new();
    e.zip(
        "takeout-001.zip",
        &[(format!("{YEAR}/a.jpg"), b"a".to_vec())],
    );
    e.index();
    let library = e.root.path().join("library");
    let db = rusqlite::Connection::open(library.join("index.sqlite")).unwrap();
    db.execute("UPDATE settings SET value = '1' WHERE key = 'stale'", [])
        .unwrap();
    let lock = std::fs::File::create(library.join("index.lock")).unwrap();
    lock.lock().unwrap();
    let said = |args: &[&str]| e.tps(args).stderr;
    assert!(!said(&["search"]).contains("up to date"));
    let export = e.export();
    let second = e.tps(&["index", export.to_str().unwrap()]);
    assert_eq!(second.code, 1);
    assert!(
        second.stderr.contains("another tps index"),
        "{}",
        second.stderr
    );
    drop(lock);
    assert!(said(&["search"]).contains("up to date"));
    assert!(!said(&["search"]).contains("up to date"));
}
