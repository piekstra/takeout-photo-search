//! `tps show` and `tps status`.

use pk_cli_core::{output, CliError};
use rusqlite::{Connection, Row};
use serde_json::{json, Map, Value};

use crate::index;
use crate::library::{db_error, Library};
use crate::listen;
use crate::scan::{frame_path, small_path};
use crate::source::Archive;
use crate::texts::Pass;

/// Set a field only when it has a value: the family omits unknown fields.
fn put(o: &mut Map<String, Value>, key: &str, v: Option<impl Into<Value>>) {
    if let Some(v) = v {
        o.insert(key.into(), v.into());
    }
}

/// `+05:30` for 330.
fn offset(minutes: i32) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let m = minutes.abs();
    format!("{sign}{:02}:{:02}", m / 60, m % 60)
}

/// One row of `items`, as every command prints it.
pub fn item(db: &Connection, r: &Row) -> rusqlite::Result<Value> {
    let id: String = r.get("id")?;
    let mut o = Map::new();
    o.insert("id".into(), json!(id));
    put(&mut o, "kind", r.get::<_, Option<String>>("kind")?);
    let local: Option<String> = r.get("taken_local")?;
    let minutes: Option<i32> = r.get("offset_minutes")?;
    let taken = local.map(|l| format!("{l}{}", minutes.map(offset).unwrap_or_default()));
    let utc: Option<i64> = r.get("taken_utc")?;
    let utc = utc
        .and_then(|s| jiff::Timestamp::from_second(s).ok())
        .map(|t| t.to_string());
    put(&mut o, "taken", taken.or_else(|| utc.clone()));
    put(&mut o, "taken_utc", utc);
    for key in [
        "zone",
        "time_source",
        "zone_source",
        "place",
        "region",
        "country",
    ] {
        put(&mut o, key, r.get::<_, Option<String>>(key)?);
    }
    for key in ["lat", "lon"] {
        put(&mut o, key, r.get::<_, Option<f64>>(key)?);
    }
    put(
        &mut o,
        "position_source",
        r.get::<_, Option<String>>("position_source")?,
    );
    for (key, sql) in [
        (
            "people",
            "SELECT person FROM item_people WHERE item = ?1 ORDER BY 1",
        ),
        (
            "albums",
            "SELECT album FROM item_albums WHERE item = ?1 ORDER BY 1",
        ),
    ] {
        let names: Vec<String> = db
            .prepare_cached(sql)?
            .query_map([&id], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        if !names.is_empty() {
            o.insert(key.into(), json!(names));
        }
    }
    for key in ["caption", "name", "url", "motion_of"] {
        put(&mut o, key, r.get::<_, Option<String>>(key)?);
    }
    put(&mut o, "bytes", r.get::<_, Option<i64>>("bytes")?);
    let facts = db
        .prepare_cached(
            "SELECT width, height, make, model, duration_s, fps, video_codec, audio_codec, error
             FROM facts WHERE item = ?1",
        )?
        .query_row([&id], |r| {
            for key in ["width", "height"] {
                put(&mut o, key, r.get::<_, Option<i64>>(key)?);
            }
            for key in ["duration_s", "fps"] {
                put(&mut o, key, r.get::<_, Option<f64>>(key)?);
            }
            for key in ["make", "model", "video_codec", "audio_codec"] {
                put(&mut o, key, r.get::<_, Option<String>>(key)?);
            }
            put(&mut o, "scan_error", r.get::<_, Option<String>>("error")?);
            Ok(())
        });
    let moment = db
        .prepare_cached("SELECT moment FROM moments WHERE item = ?1")?
        .query_row([&id], |r| r.get::<_, String>(0));
    match moment {
        Ok(m) => put(&mut o, "moment", Some(m)),
        Err(rusqlite::Error::QueryReturnedNoRows) => {}
        Err(e) => return Err(e),
    }
    match facts {
        Ok(()) | Err(rusqlite::Error::QueryReturnedNoRows) => {}
        Err(e) => return Err(e),
    }
    for key in ["favorite", "archived", "trashed"] {
        if r.get::<_, bool>(key)? {
            o.insert(key.into(), json!(true));
        }
    }
    Ok(Value::Object(o))
}

/// The one item an id, or the start of one, names.
pub fn find(db: &Connection, id: &str) -> Result<Value, CliError> {
    let id = id.to_ascii_lowercase();
    if id.len() < 4 || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return Err(CliError::Usage(format!(
            "`{}` is not an id; ids are printed by every command, and the first 4 characters or \
             more will do",
            id.escape_debug()
        )));
    }
    let mut q = db
        .prepare("SELECT * FROM items WHERE id = ?1 OR id GLOB ?1 || '*' ORDER BY id != ?1 LIMIT 2")
        .map_err(db_error)?;
    let found: Vec<Value> = q
        .query_map([&id], |r| item(db, r))
        .and_then(Iterator::collect)
        .map_err(db_error)?;
    match found.as_slice() {
        [] => Err(CliError::NotFound(format!("no item {id} in the index"))),
        [one] => Ok(one.clone()),
        [one, ..] if one["id"] == id.as_str() => Ok(one.clone()),
        _ => Err(CliError::Usage(format!(
            "more than one item's id starts with {id}; give more of it"
        ))),
    }
}

pub fn show(library: &Library, id: &str, json: bool) -> Result<(), CliError> {
    let db = &library.db;
    let mut v = find(db, id)?;
    let files: Vec<Value> = db
        .prepare(
            "SELECT a.name, m.folder, m.name FROM members m JOIN archives a ON a.id = m.archive
             WHERE m.item = ?1 ORDER BY 1, 2, 3",
        )
        .and_then(|mut q| {
            q.query_map([output::scalar(&v["id"])], |r| {
                Ok(json!({
                    "archive": r.get::<_, String>(0)?,
                    "folder": r.get::<_, String>(1)?,
                    "name": r.get::<_, String>(2)?,
                }))
            })?
            .collect()
        })
        .map_err(db_error)?;
    v["files"] = json!(files);
    let frames: Vec<Value> = db
        .prepare("SELECT at_ms, why FROM frames WHERE item = ?1 ORDER BY at_ms")
        .and_then(|mut q| {
            q.query_map([output::scalar(&v["id"])], |r| {
                let at: i64 = r.get(0)?;
                let path = frame_path(&library.folder, &output::scalar(&v["id"]), at);
                let mut frame = json!({
                    "at_s": at as f64 / 1000.0,
                    "why": r.get::<_, String>(1)?,
                });
                if path.is_file() {
                    frame["path"] = json!(path.display().to_string());
                }
                Ok(frame)
            })?
            .collect()
        })
        .map_err(db_error)?;
    if !frames.is_empty() {
        v["frames"] = json!(frames);
    }
    for pass in Pass::ALL {
        let said: Vec<Value> = db
            .prepare_cached(
                "SELECT text, start_s, end_s, score, model FROM texts
                 WHERE item = ?1 AND source = ?2 ORDER BY start_s, id",
            )
            .and_then(|mut q| {
                q.query_map([&output::scalar(&v["id"]), pass.source()], |r| {
                    let mut o = Map::new();
                    put(&mut o, "text", r.get::<_, Option<String>>(0)?);
                    put(&mut o, "start_s", r.get::<_, Option<f64>>(1)?);
                    put(&mut o, "end_s", r.get::<_, Option<f64>>(2)?);
                    put(&mut o, "score", r.get::<_, Option<f64>>(3)?);
                    put(&mut o, "model", r.get::<_, Option<String>>(4)?);
                    Ok(Value::Object(o))
                })?
                .collect()
            })
            .map_err(db_error)?;
        if !said.is_empty() {
            v[pass.source()] = json!(said);
        }
    }
    let loud = listen::loud_of(db, &output::scalar(&v["id"]))?;
    if !loud.is_empty() {
        v["sound"] = json!(loud);
    }
    let small = small_path(&library.folder, &output::scalar(&v["id"]));
    if small.is_file() {
        v["small_copy"] = json!(small.display().to_string());
    }
    output::emit_one(json, "item", v);
    Ok(())
}

pub fn status(library: &Library, json: bool) -> Result<(), CliError> {
    let count = |sql: &str| -> Result<i64, CliError> {
        library
            .db
            .query_row(sql, [], |r| r.get(0))
            .map_err(db_error)
    };
    let one = |sql: &str| -> Result<Option<String>, CliError> {
        library
            .db
            .query_row(sql, [], |r| r.get(0))
            .map_err(db_error)
    };
    let mut o = Map::new();
    o.insert(
        "library".into(),
        json!(library.folder.display().to_string()),
    );
    for (key, sql) in [
        ("archives", "SELECT count(*) FROM archives"),
        (
            "archive_bytes",
            "SELECT coalesce(sum(size), 0) FROM archives",
        ),
        ("photos", "SELECT count(*) FROM items WHERE kind = 'photo'"),
        ("videos", "SELECT count(*) FROM items WHERE kind = 'video'"),
        (
            "with_sidecar",
            "SELECT count(*) FROM items WHERE has_sidecar",
        ),
        (
            "with_time",
            "SELECT count(*) FROM items WHERE time_source IS NOT NULL",
        ),
        (
            "with_position",
            "SELECT count(*) FROM items WHERE lat IS NOT NULL",
        ),
        (
            "with_people",
            "SELECT count(DISTINCT item) FROM item_people",
        ),
        (
            "scanned",
            "SELECT count(*) FROM facts WHERE error IS NULL AND item IN (SELECT id FROM items)",
        ),
        (
            "scan_failed",
            "SELECT count(*) FROM facts WHERE error IS NOT NULL AND item IN (SELECT id FROM items)",
        ),
        ("albums", "SELECT count(DISTINCT album) FROM item_albums"),
    ] {
        o.insert(key.into(), json!(count(sql)?));
    }
    for pass in [Pass::Listen].into_iter().chain(Pass::ALL) {
        let sql = format!(
            "SELECT count(*) FROM done WHERE pass = '{}' AND error IS NULL
             AND item IN (SELECT id FROM items)",
            pass.name()
        );
        o.insert(format!("done_{}", pass.name()), json!(count(&sql)?));
    }
    // Those in Drive are not asked about: this must work without a network.
    let (drive, disk): (Vec<_>, Vec<_>) = index::known(&library.db)?
        .into_iter()
        .partition(Archive::is_in_drive);
    let missing = disk.iter().filter(|a| !a.is_there()).count();
    o.insert("archives_missing".into(), json!(missing));
    o.insert("archives_in_drive".into(), json!(drive.len()));
    put(
        &mut o,
        "home_zone",
        index::setting(&library.db, index::HOME_ZONE)?,
    );
    put(
        &mut o,
        "first",
        one("SELECT substr(min(taken_local), 1, 10) FROM items")?,
    );
    put(
        &mut o,
        "last",
        one("SELECT substr(max(taken_local), 1, 10) FROM items")?,
    );
    output::emit_one(json, "library-status", Value::Object(o));
    Ok(())
}
