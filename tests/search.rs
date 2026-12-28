//! `search`, `events`, `people` and `albums` on an invented export.

mod support;

use serde_json::{json, Value};
use support::{fixture, sidecar, Env, ALBUM, YEAR};

struct Photo {
    name: &'static str,
    title: &'static str,
    /// Seconds since 1970.
    at: i64,
    lat: f64,
    lon: f64,
    person: &'static str,
}

/// Two on one afternoon in Reykjavík, one the next day in Akureyri 250 km
/// away, one five months later in St. Louis.
const PHOTOS: &[Photo] = &[
    Photo {
        name: "a.jpg",
        title: "Boats in the harbour",
        at: 1_612_353_600,
        lat: 64.13,
        lon: -21.89,
        person: "Person One",
    },
    Photo {
        name: "b.mp4",
        title: "A dog on the quay",
        at: 1_612_357_200,
        lat: 64.13,
        lon: -21.89,
        person: "Person Two",
    },
    Photo {
        name: "c.jpg",
        title: "A boat, seen from the hill",
        at: 1_612_368_000,
        lat: 65.68,
        lon: -18.1,
        person: "Person One",
    },
    Photo {
        name: "d.jpg",
        title: "Fireworks",
        at: 1_625_450_400,
        lat: 38.63,
        lon: -90.2,
        person: "Another Name",
    },
];

fn env() -> Env {
    let e = Env::new();
    let mut files = Vec::new();
    for p in PHOTOS {
        files.push((format!("{YEAR}/{}", p.name), p.title.as_bytes().to_vec()));
        let position = |lat, lon| json!({"latitude": lat, "longitude": lon, "altitude": 0.0});
        files.push((
            format!("{YEAR}/{}.supplemental-metadata.json", p.name),
            sidecar(&[
                ("/title", json!(p.name)),
                ("/description", json!(p.title)),
                ("/photoTakenTime/timestamp", json!(p.at.to_string())),
                ("/geoData", position(p.lat, p.lon)),
                ("/geoDataExif", position(p.lat, p.lon)),
                ("/people", json!([{ "name": p.person }])),
                ("/favorited", json!(p.name == "c.jpg")),
            ]),
        ));
    }
    // Two of them are also in an album.
    for p in &PHOTOS[..2] {
        files.push((format!("{ALBUM}/{}", p.name), p.title.as_bytes().to_vec()));
    }
    files.push((
        format!("{ALBUM}/metadata.json"),
        fixture("album-metadata.json"),
    ));
    e.zip("takeout-001.zip", &files);
    e.index();
    e
}

/// The names a search finds, in order.
fn found(e: &Env, args: &[&str]) -> String {
    let mut all = vec!["--json", "search"];
    all.extend(args);
    let v = e.tps(&all).json();
    let items = v["items"].as_array().unwrap().iter();
    items
        .map(|i| i["name"].as_str().unwrap())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn words_match_by_stem_and_all_must_be_there() {
    let e = env();
    assert_eq!(found(&e, &["boat"]), "a.jpg c.jpg");
    assert_eq!(found(&e, &["boats", "hill"]), "c.jpg");
    assert_eq!(
        found(&e, &["boat", "reykjavik"]),
        "a.jpg",
        "words from two texts"
    );
    assert_eq!(found(&e, &["dog on the quay"]), "b.mp4");
    assert_eq!(found(&e, &["quay dog"]), "", "a phrase keeps its order");
    assert_eq!(found(&e, &["fire*"]), "d.jpg");
    assert_eq!(found(&e, &["\"boat\" OR dog"]), "", "no search syntax");
}

#[test]
fn filters_combine() {
    let e = env();
    assert_eq!(found(&e, &[]), "a.jpg b.mp4 c.jpg d.jpg");
    assert_eq!(found(&e, &["--newest", "--limit", "2"]), "d.jpg c.jpg");
    assert_eq!(found(&e, &["--from", "2021-03"]), "d.jpg");
    assert_eq!(
        found(&e, &["--to", "2021-02-03", "--kind", "video"]),
        "b.mp4"
    );
    assert_eq!(found(&e, &["--place", "Iceland"]), "a.jpg b.mp4 c.jpg");
    assert_eq!(found(&e, &["--place", "St. Louis, Missouri"]), "d.jpg");
    assert_eq!(
        found(&e, &["--place", "Akureyri", "--place", "missouri"]),
        "c.jpg d.jpg"
    );
    assert_eq!(found(&e, &["--near", "64.2,-21.8"]), "a.jpg b.mp4");
    assert_eq!(found(&e, &["--near", "64.2,-21.8", "--within", "1"]), "");
    assert_eq!(found(&e, &["--person", "person one"]), "a.jpg c.jpg");
    assert_eq!(found(&e, &["--person", "Two", "dog"]), "b.mp4");
    assert_eq!(found(&e, &["--person", "One", "--person", "Two"]), "");
    assert_eq!(found(&e, &["--favorite"]), "c.jpg");
    assert_eq!(found(&e, &["--favorite", "--person", "one"]), "c.jpg");
    assert_eq!(found(&e, &["--album", "day out"]), "a.jpg b.mp4");
    assert_eq!(
        found(&e, &["--album", "harbour", "--person", "Two"]),
        "b.mp4"
    );
    for source in ["--seen", "--said", "--heard"] {
        assert_eq!(
            found(&e, &[source, "boat"]),
            "",
            "a caption is none of them"
        );
    }
}

#[test]
fn a_result_says_where_the_words_are() {
    let e = env();
    let v = e.tps(&["--json", "search", "quay"]).json();
    assert_eq!(v["schema"], "item-list/v1");
    assert_eq!(v["total"], 1);
    let expected = json!([{"source": "caption", "text": "A dog on the quay"}]);
    assert_eq!(v["items"][0]["matches"], expected);
    let text = e.tps(&["search", "quay"]);
    assert!(
        text.stdout.contains("caption: A dog on the quay"),
        "{}",
        text.stdout
    );
    let ids = e.tps(&["search", "--ids", "quay"]).stdout;
    assert_eq!(ids.trim(), v["items"][0]["id"]);
}

#[test]
fn ids_are_all_of_them_unless_limited() {
    let e = Env::new();
    let photos: Vec<_> = (0..60)
        .map(|i| (format!("{YEAR}/{i}.jpg"), format!("photo {i}").into_bytes()))
        .collect();
    e.zip("takeout-001.zip", &photos);
    e.index();
    let count = |args: &[&str]| e.tps(args).stdout.lines().count();
    assert_eq!(count(&["search", "--ids"]), 60);
    assert_eq!(count(&["search", "--ids", "--limit", "2"]), 2);
    let v = e.tps(&["--json", "search"]).json();
    let shown = v["items"].as_array().unwrap().len();
    assert_eq!((shown, &v["total"]), (50, &json!(60)));
}

#[test]
fn what_cannot_be_read_is_said() {
    let e = env();
    for (bad, why) in [
        (&["search", "--from", "july"][..], "july"),
        (&["search", "--from", "2022", "--to", "2021"], "after --to"),
        (&["search", "--near", "somewhere"], "LAT,LON"),
        (&["search", "?!"], "?!"),
        (&["search", "--within", "0"], "--within"),
        (&["events", "--gap", "0"], "--gap"),
    ] {
        let ran = e.tps(bad);
        assert_eq!(ran.code, 2, "{bad:?}");
        assert!(ran.stderr.contains(why), "{bad:?}: {}", ran.stderr);
    }
    let unknown = e.tps(&["search", "--place", "Reykjav"]);
    assert_eq!(unknown.code, 4);
    assert!(unknown.stderr.contains("Reykjavík"), "{}", unknown.stderr);
    let several = e.tps(&["search", "--place", "Springfield"]);
    assert!(
        several.stderr.contains("towns are called"),
        "{}",
        several.stderr
    );
}

#[test]
fn events_split_on_time_and_distance() {
    let e = env();
    let events = |args: &[&str]| -> Vec<(Value, Value, Value)> {
        let mut all = vec!["--json", "events"];
        all.extend(args);
        let v = e.tps(&all).json();
        let items = v["items"].as_array().unwrap().clone();
        items
            .into_iter()
            .map(|i| {
                (
                    i["photos"].clone(),
                    i["videos"].clone(),
                    i["places"][0].clone(),
                )
            })
            .collect()
    };
    assert_eq!(events(&[]), [(json!(1), json!(1), json!("Reykjavík"))]);
    assert_eq!(events(&["--min", "1"]).len(), 3);
    assert_eq!(
        events(&["--distance", "1000"]),
        [(json!(2), json!(1), json!("Reykjavík"))]
    );
}

#[test]
fn labels_are_counted() {
    let e = env();
    let v = e.tps(&["--json", "people"]).json();
    assert_eq!(v["items"][0], json!({"name": "Person One", "items": 2}));
    let v = e.tps(&["--json", "albums"]).json();
    let album = json!({"name": "Harbour: a day out", "items": 2});
    assert_eq!(v["items"], json!([album]));
}
