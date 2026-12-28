//! `get` on an invented export.

mod support;

use std::fs;
use std::path::PathBuf;

use support::{fixture, Env, YEAR};

const ONE: &[u8] = b"an invented photo";
const OTHER: &[u8] = b"another photo of the same name";

fn env() -> Env {
    let e = Env::new();
    let name = "IMG_20210203_120000.jpg";
    e.zip(
        "takeout-001.zip",
        &[
            (format!("{YEAR}/{name}"), ONE.to_vec()),
            (
                format!("{YEAR}/{name}.supplemental-metadata.json"),
                fixture("photo-with-position.json"),
            ),
            (format!("{YEAR} b/{name}"), OTHER.to_vec()),
            (format!("{YEAR}/clip.mp4"), vec![7; 300_000]),
        ],
    );
    e.index();
    e
}

fn ids(e: &Env, words: &[&str]) -> Vec<String> {
    let mut args = vec!["search", "--ids"];
    args.extend(words);
    let out = e.tps(&args).stdout;
    out.lines().map(str::to_string).collect()
}

fn out(e: &Env) -> PathBuf {
    e.root.path().join("out")
}

#[test]
fn originals_come_out_whole_under_their_names() {
    let e = env();
    let folder = out(&e);
    let folder = folder.to_str().unwrap();
    let all = ids(&e, &[]);
    assert_eq!(all.len(), 3);
    let mut args = vec!["--json", "get", "-o", folder];
    args.extend(all.iter().map(String::as_str));
    let v = e.tps(&args).json();
    assert_eq!(v["schema"], "fetched-list/v1");
    assert_eq!(v["items"].as_array().unwrap().len(), 3);
    assert_eq!(
        fs::read(out(&e).join("clip.mp4")).unwrap(),
        vec![7; 300_000]
    );

    // Two photos of one name: both are there, one with its id in the name.
    let mut contents: Vec<Vec<u8>> = fs::read_dir(out(&e))
        .unwrap()
        .map(|f| f.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "jpg"))
        .map(|p| fs::read(p).unwrap())
        .collect();
    contents.sort();
    assert_eq!(contents, [ONE.to_vec(), OTHER.to_vec()]);

    let again = e.tps(&args).json();
    assert!(again["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["new"] == false));
    assert_eq!(
        fs::read_dir(out(&e)).unwrap().count(),
        3,
        "nothing left behind"
    );
}

#[test]
fn the_files_time_is_when_it_was_taken() {
    let e = env();
    let id = ids(&e, &["harbour"]).remove(0);
    let folder = out(&e);
    e.tps(&["--json", "get", &id, "-o", folder.to_str().unwrap()])
        .json();
    let at = fs::metadata(folder.join("IMG_20210203_120000.jpg"))
        .unwrap()
        .modified()
        .unwrap();
    let since = at.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    assert_eq!(since, 1_612_353_600);
}

#[test]
fn a_file_already_there_is_never_replaced() {
    let e = env();
    fs::create_dir(out(&e)).unwrap();
    let mine = out(&e).join("clip.mp4");
    fs::write(&mine, "mine").unwrap();
    let id = ids(&e, &["--kind", "video"]).remove(0);
    let v = e
        .tps(&["--json", "get", &id, "-o", out(&e).to_str().unwrap()])
        .json();
    assert_eq!(fs::read(&mine).unwrap(), b"mine");
    let path = v["items"][0]["path"].as_str().unwrap();
    assert!(path.contains(&id), "{path}");
}

#[test]
fn a_zip_that_is_gone_or_changed_is_said() {
    let e = env();
    let id = ids(&e, &["harbour"]).remove(0);
    let zip = e.export().join("takeout-001.zip");
    let bytes = fs::read(&zip).unwrap();
    fs::write(&zip, [&bytes[..], b"x"].concat()).unwrap();
    let folder = out(&e);
    let args = ["get", &id, "-o", folder.to_str().unwrap()];
    assert_eq!(e.tps(&args).code, 1);
    fs::remove_file(&zip).unwrap();
    let ran = e.tps(&args);
    assert_eq!(ran.code, 1);
    assert!(ran.stderr.contains("not there any more"), "{}", ran.stderr);
    assert_eq!(e.tps(&["get", "ffffffff"]).code, 4);
}
