//! `tps index`: each zip's directory and sidecars into the index, without
//! reading a photo or video.

use std::collections::{BTreeMap, HashMap, HashSet};

use jiff::Timestamp;
use pk_cli_core::{output, CliError};
use rusqlite::{params, Connection, Transaction};
use serde_json::{json, Value};

use crate::cli::IndexArgs;
use crate::library::{db_error, Library};
use crate::names::{self, Kind, Sidecars};
use crate::place::gazetteer;
use crate::source::{self, Archive, Span};
use crate::times::{self, Clues};
use crate::ziptoc::{self, Entry, Packed};

/// No sidecar is anywhere near this large.
const MAX_SIDECAR: u64 = 8 << 20;
/// Sidecars this close together are read in one go.
const GAP: u64 = 64 << 10;
const MAX_READ: u64 = 8 << 20;

/// An item's id: its CRC-32 and size, both known from the zip's directory.
pub fn item_id(crc: u32, size: u64) -> String {
    format!("{crc:08x}-{size:x}")
}

pub fn run(library: &Library, args: &IndexArgs, json: bool, quiet: bool) -> Result<(), CliError> {
    if let Some(zone) = &args.home_zone {
        jiff::tz::TimeZone::get(zone).map_err(|_| {
            CliError::Usage(format!(
                "`{zone}` is not a time zone; use a name such as Europe/Paris"
            ))
        })?;
        set(&library.db, "home_zone", zone)?;
    }
    let mut found: Vec<Archive> = Vec::new();
    for s in &args.sources {
        for a in source::archives(s)? {
            if !found.iter().any(|f| f.address == a.address) {
                found.push(a);
            }
        }
    }
    let known = known(&library.db)?;
    let total = found.len();
    let mut warnings: Vec<Value> = Vec::new();
    let (mut read, mut unchanged) = (0, 0);
    for (i, archive) in found.iter().enumerate() {
        if known.get(&archive.address) == Some(&archive.stamp) {
            unchanged += 1;
            continue;
        }
        match one(&library.db, archive) {
            Ok(counts) => {
                read += 1;
                for w in counts.warnings {
                    warnings.push(json!({"archive": archive.name, "message": w}));
                }
                if !quiet {
                    eprintln!(
                        "{} of {total}: {}: {} photos and videos, {} sidecars",
                        i + 1,
                        archive.name,
                        counts.media,
                        counts.sidecars
                    );
                }
            }
            // One damaged zip must not keep the others out.
            Err(e) => warnings.push(json!({"archive": archive.name, "message": e.message()})),
        }
    }
    let items = resolve(&library.db)?;
    if !quiet {
        for w in &warnings {
            eprintln!(
                "warning: {}: {}",
                output::scalar(&w["archive"]),
                output::scalar(&w["message"])
            );
        }
    }
    let failed = total - read - unchanged;
    let report = json!({
        "archives": total,
        "read": read,
        "unchanged": unchanged,
        "failed": failed,
        "items": items,
        "warnings": warnings,
    });
    if failed > 0 && read + unchanged == 0 {
        return Err(CliError::Other(format!(
            "none of the {total} zips could be read"
        )));
    }
    output::emit(json, "index-report", report, |v| {
        println!(
            "{} photos and videos in the index; {} zips read, {} unchanged, {} failed",
            v["items"], v["read"], v["unchanged"], v["failed"]
        );
    });
    Ok(())
}

pub fn set(db: &Connection, key: &str, value: &str) -> Result<(), CliError> {
    db.execute(
        "INSERT INTO settings(key, value) VALUES(?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, value],
    )
    .map(|_| ())
    .map_err(db_error)
}

fn setting(db: &Connection, key: &str) -> Result<Option<String>, CliError> {
    let mut q = db
        .prepare("SELECT value FROM settings WHERE key = ?1")
        .map_err(db_error)?;
    let mut rows = q.query([key]).map_err(db_error)?;
    match rows.next().map_err(db_error)? {
        Some(r) => r.get(0).map(Some).map_err(db_error),
        None => Ok(None),
    }
}

fn known(db: &Connection) -> Result<HashMap<String, String>, CliError> {
    let mut q = db
        .prepare("SELECT address, stamp FROM archives")
        .map_err(db_error)?;
    let rows = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .and_then(Iterator::collect)
        .map_err(db_error)?;
    Ok(rows)
}

#[derive(Default)]
struct Counts {
    media: usize,
    sidecars: usize,
    warnings: Vec<String>,
}

/// The folder and file name of a photo, video or sidecar in an export:
/// `Takeout/<product>/<folder>/<file>`. A zip that is no Takeout export is
/// taken as it is.
fn place_in_export(path: &str) -> Option<(&str, &str)> {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    if let Some(inside) = folder.strip_prefix("Takeout/") {
        let product = inside.split('/').next().unwrap_or(inside).to_lowercase();
        // Google translates the product's name, and exports other products
        // with pictures in them beside it.
        const PHOTOS: &[&str] = &["photo", "foto", "фото", "フォト", "포토", "相册", "相簿"];
        if !PHOTOS.iter().any(|p| product.contains(p)) {
            return None;
        }
    }
    Some((folder, name))
}

/// Read one zip's directory and sidecars, replacing what was known of it.
fn one(db: &Connection, archive: &Archive) -> Result<Counts, CliError> {
    let entries = ziptoc::entries(archive)?;
    let mut counts = Counts::default();
    let mut media = Vec::new();
    let mut sidecars = Vec::new();
    for e in &entries {
        let Some((folder, name)) = place_in_export(&e.path) else {
            continue;
        };
        if let Some(kind) = names::kind(name) {
            if e.encrypted {
                return Err(CliError::Other("the zip is encrypted".into()));
            }
            media.push((e, folder, name, kind));
        } else if name.to_ascii_lowercase().ends_with(".json") && e.size <= MAX_SIDECAR {
            sidecars.push((e, folder, name));
        }
    }
    let texts = read_small(
        archive,
        &sidecars.iter().map(|(e, ..)| *e).collect::<Vec<_>>(),
    )?;

    let tx = db.unchecked_transaction().map_err(db_error)?;
    tx.execute(
        "DELETE FROM archives WHERE address = ?1",
        [&archive.address],
    )
    .map_err(db_error)?;
    tx.execute(
        "INSERT INTO archives(address, name, size, stamp, indexed_at) VALUES(?1, ?2, ?3, ?4, ?5)",
        params![
            archive.address,
            archive.name,
            archive.size as i64,
            archive.stamp,
            Timestamp::now().to_string()
        ],
    )
    .map_err(db_error)?;
    let id = tx.last_insert_rowid();
    for (e, folder, name, kind) in media {
        tx.prepare_cached(
            "INSERT INTO members VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )
        .and_then(|mut q| {
            q.execute(params![
                id,
                folder,
                name,
                item_id(e.crc, e.size),
                kind.name(),
                e.crc,
                e.size as i64,
                e.packed as i64,
                e.method,
                e.span.start as i64,
                e.span.end as i64,
            ])
        })
        .map_err(db_error)?;
        counts.media += 1;
    }
    for ((_, folder, name), text) in sidecars.iter().zip(texts) {
        match text {
            Ok(bytes) => {
                if store_sidecar(&tx, id, folder, name, &bytes)? {
                    counts.sidecars += 1;
                }
            }
            Err(why) => counts.warnings.push(format!("{folder}/{name}: {why}")),
        }
    }
    tx.commit().map_err(db_error)?;
    Ok(counts)
}

/// Whether it was a photo's or video's sidecar.
fn store_sidecar(
    tx: &Transaction,
    archive: i64,
    folder: &str,
    name: &str,
    bytes: &[u8],
) -> Result<bool, CliError> {
    let Ok(v) = serde_json::from_slice::<Value>(bytes) else {
        return Ok(false);
    };
    let Some(title) = v["title"].as_str() else {
        return Ok(false);
    };
    if v["photoTakenTime"].is_object() {
        tx.prepare_cached("INSERT INTO sidecars VALUES(?1, ?2, ?3, ?4, ?5)")
            .and_then(|mut q| q.execute(params![archive, folder, name, title, v.to_string()]))
            .map_err(db_error)?;
        return Ok(true);
    }
    // `metadata.json`, in the account's language. Print orders and the like
    // have a title too, but not what every album has.
    if v["access"].is_string() || v["date"].is_object() {
        tx.execute(
            "INSERT INTO album_folders VALUES(?1, ?2, ?3)",
            params![archive, folder, title],
        )
        .map_err(db_error)?;
    }
    Ok(false)
}

/// Unpack many small members, reading neighbours together.
fn read_small(
    archive: &Archive,
    wanted: &[&Entry],
) -> Result<Vec<Result<Vec<u8>, String>>, CliError> {
    let mut runs: Vec<(Span, Vec<usize>)> = Vec::new();
    for (i, e) in wanted.iter().enumerate() {
        match runs.last_mut() {
            Some((run, of))
                if e.span.start <= run.end + GAP && e.span.end - run.start <= MAX_READ =>
            {
                run.end = e.span.end;
                of.push(i);
            }
            _ => runs.push((e.span, vec![i])),
        }
    }
    let mut out: Vec<Result<Vec<u8>, String>> = vec![Err("not read".into()); wanted.len()];
    let spans: Vec<Span> = runs.iter().map(|(s, _)| *s).collect();
    archive.read_each(&spans, &mut |r, from| {
        let (run, of) = &runs[r];
        let mut bytes = Vec::with_capacity(run.len() as usize);
        from.read_to_end(&mut bytes)
            .map_err(|e| CliError::Other(format!("cannot read {}: {e}", archive.address)))?;
        for &i in of {
            let e = wanted[i];
            let mut at = bytes
                .get((e.span.start - run.start) as usize..)
                .unwrap_or_default();
            let member = Packed {
                crc: e.crc,
                size: e.size,
                packed: e.packed,
                method: e.method,
            };
            let mut text = Vec::new();
            out[i] = ziptoc::unpack(&mut at, member, &mut text)
                .map(|()| text)
                .map_err(|e| e.to_string());
        }
        Ok(())
    })?;
    Ok(out)
}

// ── from members and sidecars to items ──────────────────────────────────

struct Member {
    item: String,
    folder: String,
    name: String,
    kind: String,
    size: i64,
}

#[derive(Default)]
struct Item {
    kind: String,
    name: String,
    bytes: i64,
    sidecar: Option<Value>,
    motion_of: Option<String>,
    albums: Vec<String>,
}

/// Rebuild `items` from everything read so far. A sidecar can be in another
/// zip than its photo, so matching always runs over all of them.
fn resolve(db: &Connection) -> Result<usize, CliError> {
    let home_zone = setting(db, "home_zone")?;
    let members: Vec<Member> = db
        .prepare(
            "SELECT m.item, m.folder, m.name, m.kind, m.size FROM members m
             JOIN archives a ON a.id = m.archive ORDER BY m.folder, m.name, a.name",
        )
        .and_then(|mut q| {
            q.query_map([], |r| {
                Ok(Member {
                    item: r.get(0)?,
                    folder: r.get(1)?,
                    name: r.get(2)?,
                    kind: r.get(3)?,
                    size: r.get(4)?,
                })
            })?
            .collect()
        })
        .map_err(db_error)?;
    let mut sidecars: HashMap<String, Vec<(String, String, String)>> = HashMap::new();
    // A later export's sidecar replaces an earlier one of the same name.
    let all: Vec<(String, String, String, String)> = db
        .prepare(
            "SELECT s.folder, s.name, s.title, s.json FROM sidecars s
             JOIN archives a ON a.id = s.archive ORDER BY a.name",
        )
        .and_then(|mut q| {
            q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect()
        })
        .map_err(db_error)?;
    let mut newest: BTreeMap<(String, String), (String, String)> = BTreeMap::new();
    for (folder, name, title, json) in all {
        newest.insert((folder, name), (title, json));
    }
    for ((folder, name), (title, json)) in newest {
        sidecars
            .entry(folder)
            .or_default()
            .push((name, title, json));
    }
    let albums: HashMap<String, String> = db
        .prepare("SELECT folder, title FROM album_folders")
        .and_then(|mut q| q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
        .map_err(db_error)?;

    let mut items: BTreeMap<String, Item> = BTreeMap::new();
    let mut at = 0;
    while at < members.len() {
        let folder = &members[at].folder;
        let end = at + members[at..].partition_point(|m| m.folder == *folder);
        let here = sidecars.get(folder).map(Vec::as_slice).unwrap_or_default();
        let lookup = Sidecars::new(
            here.iter()
                .enumerate()
                .map(|(i, (name, title, _))| (name.as_str(), title.as_str(), i)),
        );
        let photos: HashMap<&str, &str> = members[at..end]
            .iter()
            .filter(|m| m.kind == Kind::Photo.name())
            .map(|m| (names::split(&m.name).0, m.item.as_str()))
            .collect();
        for m in &members[at..end] {
            let item = items.entry(m.item.clone()).or_insert_with(|| Item {
                kind: m.kind.clone(),
                name: m.name.clone(),
                bytes: m.size,
                ..Item::default()
            });
            if let Some(album) = albums.get(folder) {
                if !album.is_empty() && !item.albums.contains(album) {
                    item.albums.push(album.clone());
                }
            }
            let Some((_, title, json)) = lookup.find(&m.name).map(|i| &here[i]) else {
                continue;
            };
            if m.kind == Kind::Video.name() && names::kind(title) == Some(Kind::Photo) {
                let stem = names::split(&m.name).0;
                let photo = photos.get(stem).or_else(|| photos.get(m.name.as_str()));
                item.motion_of = photo.map(|p| p.to_string());
            }
            if item.sidecar.is_none() {
                item.sidecar = serde_json::from_str(json).ok();
            }
        }
        at = end;
    }

    let tx = db.unchecked_transaction().map_err(db_error)?;
    for table in ["items", "item_albums", "item_people"] {
        tx.execute(&format!("DELETE FROM {table}"), [])
            .map_err(db_error)?;
    }
    for (id, item) in &items {
        store_item(&tx, id, item, &home_zone)?;
    }
    tx.commit().map_err(db_error)?;
    Ok(items.len())
}

fn seconds(v: &Value) -> Option<i64> {
    v["timestamp"].as_str()?.parse().ok()
}

/// Google writes 0, 0 for "no position".
fn position(v: &Value) -> Option<(f64, f64)> {
    let (lat, lon) = (v["latitude"].as_f64()?, v["longitude"].as_f64()?);
    let real = (lat != 0.0 || lon != 0.0) && lat.abs() <= 90.0 && lon.abs() <= 180.0;
    real.then_some((lat, lon))
}

fn store_item(
    tx: &Transaction,
    id: &str,
    item: &Item,
    home_zone: &Option<String>,
) -> Result<(), CliError> {
    let none = Value::Null;
    let s = item.sidecar.as_ref().unwrap_or(&none);
    let at = position(&s["geoDataExif"])
        .map(|p| (p, "camera"))
        .or_else(|| position(&s["geoData"]).map(|p| (p, "google")));
    let named = at.and_then(|((lat, lon), _)| gazetteer().name(lat, lon));
    let taken = times::weigh(&Clues {
        google: seconds(&s["photoTakenTime"]),
        camera: None,
        name: names::time(&item.name),
        place_zone: named.as_ref().map(|n| n.zone.clone()),
        home_zone: home_zone.clone(),
    });
    let flag = |key: &str| s[key].as_bool().unwrap_or(false);
    let caption = s["description"].as_str().filter(|t| !t.trim().is_empty());
    tx.prepare_cached(
        "INSERT INTO items VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
         ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)",
    )
    .and_then(|mut q| {
        q.execute(params![
            id,
            item.kind,
            item.name,
            item.bytes,
            taken.utc,
            taken
                .local
                .map(|l| l.strftime("%Y-%m-%dT%H:%M:%S").to_string()),
            taken.offset_minutes,
            taken.zone,
            taken.time_source,
            taken.zone_source,
            seconds(&s["creationTime"]),
            at.map(|((lat, _), _)| lat),
            at.map(|((_, lon), _)| lon),
            at.map(|(_, source)| source),
            named.as_ref().and_then(|n| n.place.clone()),
            named.as_ref().and_then(|n| n.region.clone()),
            named.as_ref().and_then(|n| n.country.clone()),
            named.as_ref().and_then(|n| n.country_code.clone()),
            caption,
            s["url"].as_str(),
            flag("favorited"),
            flag("archived"),
            flag("trashed"),
            item.sidecar.is_some(),
            item.motion_of,
        ])
    })
    .map_err(db_error)?;
    for album in &item.albums {
        tx.execute("INSERT INTO item_albums VALUES(?1, ?2)", [id, album])
            .map_err(db_error)?;
    }
    let people: HashSet<&str> = s["people"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["name"].as_str())
        .filter(|n| !n.is_empty())
        .collect();
    for person in people {
        tx.execute("INSERT INTO item_people VALUES(?1, ?2)", [id, person])
            .map_err(db_error)?;
    }
    Ok(())
}
