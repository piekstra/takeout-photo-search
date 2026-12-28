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
}

#[test]
fn a_damaged_zip_is_named_and_the_others_are_read() {
    let e = Env::new();
    two_zips(&e);
    let whole = fs::read(e.export().join("takeout-001.zip")).unwrap();
    fs::write(e.export().join("cut.zip"), &whole[..whole.len() / 2]).unwrap();
    let report = e.index();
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
    let mode = fs::metadata(e.root.path().join("library"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o077, 0);
}
