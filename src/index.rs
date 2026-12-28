//! `tps index`: each zip's directory and sidecars into the index, without
//! reading a photo or video.

use std::collections::{BTreeMap, HashMap, HashSet};

use jiff::Timestamp;
use pk_cli_core::{output, CliError};
use rusqlite::{params, Connection, Transaction};
use serde_json::{json, Value};

use crate::cli::IndexArgs;
use crate::drive;
use crate::fetch;
use crate::library::{db_error, write, Library};
use crate::moments;
use crate::names::{self, Kind, Sidecars};
use crate::place::{self, gazetteer};
use crate::source::{self, Archive, Span};
use crate::times::{self, Clues};
use crate::ziptoc::{self, Entry, Packed};
use crate::Outcome;

/// No sidecar is anywhere near this large.
const MAX_SIDECAR: u64 = 8 << 20;
/// Sidecars this close together are read in one go.
const GAP: u64 = 64 << 10;
const MAX_READ: u64 = 8 << 20;

pub const HOME_ZONE: &str = "home_zone";
/// The setting that is 1 while `items` lacks something the other tables say.
pub const STALE: &str = "stale";
const DERIVED_WITH: &str = "derived_with";

/// An item's id: its CRC-32 and size, both known from the zip's directory.
pub fn item_id(crc: u32, size: u64) -> String {
    format!("{crc:08x}-{size:x}")
}

pub fn run(
    library: &Library,
    args: &IndexArgs,
    json: bool,
    quiet: bool,
) -> Result<Outcome, CliError> {
    let _held = fetch::hold(library, fetch::INDEX)?;
    if let Some(zone) = &args.home_zone {
        jiff::tz::TimeZone::get(zone).map_err(|_| {
            CliError::Usage(format!(
                "`{zone}` is not a time zone; use a name such as Europe/Paris"
            ))
        })?;
        if setting(&library.db, HOME_ZONE)?.as_ref() != Some(zone) {
            set(&library.db, HOME_ZONE, zone)?;
            set(&library.db, STALE, "1")?;
        }
    }
    let mut found: Vec<Archive> = Vec::new();
    let mut listed: HashSet<String> = HashSet::new();
    for s in &args.sources {
        let source = source::list(s)?;
        listed.extend(source.folder);
        for a in source.archives {
            if !found.iter().any(|f| f.address == a.address) {
                found.push(a);
            }
        }
    }
    let known = known(&library.db)?;
    let named = |a: &Archive| found.iter().any(|f| f.address == a.address);
    let mut elsewhere: Vec<&Archive> = known.iter().filter(|a| !named(a)).collect();
    let total = found.len();
    let mut warnings: Vec<Value> = Vec::new();
    let (mut read, mut unchanged) = (0, 0);
    // Why Drive could not be read, and how many zips that leaves.
    let mut unanswered: Option<CliError> = None;
    let mut not_reached = 0;
    for (i, archive) in found.iter().enumerate() {
        let same = |k: &Archive| k.address == archive.address && k.stamp == archive.stamp;
        if known.iter().any(same) {
            unchanged += 1;
            continue;
        }
        if let Some(at) = elsewhere.iter().position(|k| k.moved_to(archive)) {
            relocate(&library.db, elsewhere.swap_remove(at), archive)?;
            unchanged += 1;
            continue;
        }
        if drive::is_off() && archive.is_in_drive() {
            not_reached += 1;
            continue;
        }
        // One damaged zip must not keep the others out. An error of the index
        // itself is no zip's, and ends the run.
        match contents(archive) {
            Ok(contents) => {
                let counts = store(&library.db, archive, contents)?;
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
            // Drive's fault, which says nothing about the zip.
            Err(e)
                if archive.is_in_drive()
                    && matches!(e.base(), CliError::Auth(_) | CliError::Upstream(_)) =>
            {
                not_reached += 1;
                warnings.push(json!({"archive": archive.name, "message": e.message()}));
                unanswered = Some(e);
            }
            Err(e) => warnings.push(json!({"archive": archive.name, "message": e.message()})),
        }
    }
    let mut forgotten = 0;
    let forget_skipped = args.forget_missing && unanswered.is_some();
    if args.forget_missing && !forget_skipped {
        let named: HashSet<&str> = found.iter().map(|a| a.address.as_str()).collect();
        forgotten = forget_missing(&library.db, &listed, &named, quiet)?;
    }
    resolve_if_stale(&library.db)?;
    let items: i64 = library
        .db
        .query_row("SELECT count(*) FROM items", [], |r| r.get(0))
        .map_err(db_error)?;
    if !quiet {
        for w in &warnings {
            eprintln!(
                "warning: {}: {}",
                output::scalar(&w["archive"]),
                output::scalar(&w["message"])
            );
        }
    }
    if forget_skipped && !quiet {
        eprintln!("nothing is forgotten, since Google Drive could not be read");
    }
    let failed = total - read - unchanged - not_reached;
    let report = json!({
        "archives": total,
        "read": read,
        "unchanged": unchanged,
        "failed": failed,
        "not_reached": not_reached,
        "forgotten": forgotten,
        "forget_skipped": forget_skipped,
        "items": items,
        "warnings": warnings,
    });
    if let (Some(e), 0) = (unanswered, read + unchanged + failed) {
        return Err(e);
    }
    if failed > 0 && read + unchanged + not_reached == 0 {
        return Err(CliError::Other(format!(
            "none of the {total} zips could be read"
        )));
    }
    output::emit(json, "index-report", report, |v| {
        println!(
            "{} photos and videos in the index; {} zips read, {} unchanged, {} failed",
            v["items"], v["read"], v["unchanged"], v["failed"]
        );
        if not_reached > 0 {
            println!("{not_reached} zips in Google Drive are left for the next run");
        }
    });
    Ok(Outcome::of(failed + not_reached))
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

pub fn setting(db: &Connection, key: &str) -> Result<Option<String>, CliError> {
    let mut q = db
        .prepare("SELECT value FROM settings WHERE key = ?1")
        .map_err(db_error)?;
    let mut rows = q.query([key]).map_err(db_error)?;
    match rows.next().map_err(db_error)? {
        Some(r) => r.get(0).map(Some).map_err(db_error),
        None => Ok(None),
    }
}

pub fn known(db: &Connection) -> Result<Vec<Archive>, CliError> {
    db.prepare("SELECT address, name, size, stamp FROM archives")
        .and_then(|mut q| {
            q.query_map([], |r| {
                Ok(Archive {
                    address: r.get(0)?,
                    name: r.get(1)?,
                    size: r.get::<_, i64>(2)? as u64,
                    stamp: r.get(3)?,
                })
            })?
            .collect()
        })
        .map_err(db_error)
}

/// The zip was moved: the same name, size and time somewhere else.
fn relocate(db: &Connection, from: &Archive, to: &Archive) -> Result<(), CliError> {
    let tx = write(db)?;
    // Another zip that was there before.
    let replaced = tx
        .execute("DELETE FROM archives WHERE address = ?1", [&to.address])
        .map_err(db_error)?;
    if replaced > 0 {
        set(&tx, STALE, "1")?;
    }
    tx.execute(
        "UPDATE archives SET address = ?1 WHERE address = ?2",
        [&to.address, &from.address],
    )
    .map_err(db_error)?;
    tx.commit().map_err(db_error)
}

/// Take out the zips that are gone from the folders this run listed. Of any
/// other it cannot be told whether it is deleted or its disk not connected.
fn forget_missing(
    db: &Connection,
    listed: &HashSet<String>,
    named: &HashSet<&str>,
    quiet: bool,
) -> Result<usize, CliError> {
    let tx = write(db)?;
    let mut forgotten = 0;
    for a in known(&tx)?.iter().filter(|a| {
        !named.contains(a.address.as_str()) && a.folder().is_some_and(|f| listed.contains(f))
    }) {
        if !quiet {
            eprintln!("forgotten: {}", a.address);
        }
        forgotten += tx
            .execute("DELETE FROM archives WHERE address = ?1", [&a.address])
            .map_err(db_error)?;
    }
    if forgotten > 0 {
        set(&tx, STALE, "1")?;
    }
    tx.commit().map_err(db_error)?;
    Ok(forgotten)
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

/// What is taken from one zip.
struct Contents {
    media: Vec<(Entry, Kind)>,
    /// Each with its text, or why it could not be read.
    sidecars: Vec<(Entry, Result<Vec<u8>, String>)>,
}

/// Read one zip's directory and sidecars.
fn contents(archive: &Archive) -> Result<Contents, CliError> {
    let mut media = Vec::new();
    let mut sidecars = Vec::new();
    for e in ziptoc::entries(archive)? {
        let Some((_, name)) = place_in_export(&e.path) else {
            continue;
        };
        if let Some(kind) = names::kind(name) {
            if e.encrypted {
                return Err(CliError::Other("the zip is encrypted".into()));
            }
            media.push((e, kind));
        } else if name.to_ascii_lowercase().ends_with(".json") && e.size <= MAX_SIDECAR {
            sidecars.push(e);
        }
    }
    let texts = read_small(archive, &sidecars)?;
    Ok(Contents {
        media,
        sidecars: sidecars.into_iter().zip(texts).collect(),
    })
}

/// Replace what was known of a zip.
fn store(db: &Connection, archive: &Archive, contents: Contents) -> Result<Counts, CliError> {
    let mut counts = Counts::default();
    let tx = write(db)?;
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
    for (e, kind) in &contents.media {
        let (folder, name) = place_in_export(&e.path).unwrap_or_default();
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
    for (e, text) in &contents.sidecars {
        let (folder, name) = place_in_export(&e.path).unwrap_or_default();
        match text {
            Ok(bytes) => {
                if store_sidecar(&tx, id, folder, name, bytes)? {
                    counts.sidecars += 1;
                }
            }
            Err(why) => counts.warnings.push(format!("{folder}/{name}: {why}")),
        }
    }
    set(&tx, STALE, "1")?;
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
    wanted: &[Entry],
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
            let e = &wanted[i];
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

/// What a scan read in the file about when and where.
struct FileFacts {
    time: Option<jiff::civil::DateTime>,
    offset_minutes: Option<i32>,
    position: Option<(f64, f64)>,
}

#[derive(Default)]
struct Item {
    kind: String,
    name: String,
    bytes: i64,
    /// Its row in `sidecars`.
    sidecar: Option<i64>,
    motion_of: Option<String>,
    albums: Vec<String>,
}

pub fn resolve_if_stale(db: &Connection) -> Result<(), CliError> {
    match is_stale(db)? {
        true => resolve(db, false),
        false => Ok(()),
    }
}

pub fn is_stale(db: &Connection) -> Result<bool, CliError> {
    Ok(setting(db, STALE)?.as_deref() == Some("1") || derived_otherwise(db)?)
}

/// What items are derived with: this code and the table of places. Raise the
/// number with every change to what `resolve` makes of the same input.
fn derivation() -> String {
    format!("1-{:08x}", place::table_sum())
}

/// Whether another `tps` derived the items from what was read.
pub fn derived_otherwise(db: &Connection) -> Result<bool, CliError> {
    let with = setting(db, DERIVED_WITH)?;
    Ok(with.is_some_and(|w| w != derivation()))
}

/// Rebuild `items` from everything read so far. A sidecar can be in another
/// zip than its photo, so matching always runs over all of them.
pub fn resolve(db: &Connection, tell: bool) -> Result<(), CliError> {
    let tx = write(db)?;
    let db = &tx;
    if !is_stale(db)? {
        // Another run did it while this one waited.
        return Ok(());
    }
    if tell {
        eprintln!("bringing the index up to date");
    }
    let home_zone = setting(db, HOME_ZONE)?;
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
    let mut sidecars: HashMap<String, Vec<(String, String, i64)>> = HashMap::new();
    // A later export's sidecar replaces an earlier one of the same name.
    let all: Vec<(String, String, String, i64)> = db
        .prepare(
            "SELECT s.folder, s.name, s.title, s.rowid FROM sidecars s
             JOIN archives a ON a.id = s.archive ORDER BY a.name",
        )
        .and_then(|mut q| {
            q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect()
        })
        .map_err(db_error)?;
    let mut newest: BTreeMap<(String, String), (String, i64)> = BTreeMap::new();
    for (folder, name, title, row) in all {
        newest.insert((folder, name), (title, row));
    }
    for ((folder, name), (title, row)) in newest {
        sidecars.entry(folder).or_default().push((name, title, row));
    }
    let albums: HashMap<String, String> = db
        .prepare("SELECT folder, title FROM album_folders")
        .and_then(|mut q| q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
        .map_err(db_error)?;

    let facts: HashMap<String, FileFacts> = db
        .prepare("SELECT item, camera_time, camera_offset, lat, lon FROM facts")
        .and_then(|mut q| {
            q.query_map([], |r| {
                let time: Option<String> = r.get(1)?;
                Ok((
                    r.get(0)?,
                    FileFacts {
                        time: time.and_then(|t| t.parse().ok()),
                        offset_minutes: r.get(2)?,
                        position: r.get::<_, Option<f64>>(3)?.zip(r.get(4)?),
                    },
                ))
            })?
            .collect()
        })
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
            let Some((_, title, row)) = lookup.find(&m.name).map(|i| &here[i]) else {
                continue;
            };
            if m.kind == Kind::Video.name() && names::kind(title) == Some(Kind::Photo) {
                let stem = names::split(&m.name).0;
                let photo = photos.get(stem).or_else(|| photos.get(m.name.as_str()));
                item.motion_of = photo.map(|p| p.to_string());
            }
            item.sidecar.get_or_insert(*row);
        }
        at = end;
    }

    tx.execute(
        "DELETE FROM texts WHERE source IN ('name', 'caption', 'album', 'person', 'place')",
        [],
    )
    .map_err(db_error)?;
    for table in ["items", "item_albums", "item_people"] {
        tx.execute(&format!("DELETE FROM {table}"), [])
            .map_err(db_error)?;
    }
    for (id, item) in &items {
        store_item(&tx, id, item, facts.get(id), &home_zone)?;
    }
    moments::regroup(&tx)?;
    set(&tx, STALE, "0")?;
    set(&tx, DERIVED_WITH, &derivation())?;
    tx.commit().map_err(db_error)?;
    Ok(())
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
    file: Option<&FileFacts>,
    home_zone: &Option<String>,
) -> Result<(), CliError> {
    // One at a time: a large library's sidecars are hundreds of megabytes.
    let s = match item.sidecar {
        Some(row) => {
            let text: String = tx
                .prepare_cached("SELECT json FROM sidecars WHERE rowid = ?1")
                .and_then(|mut q| q.query_row([row], |r| r.get(0)))
                .map_err(db_error)?;
            serde_json::from_str(&text).unwrap_or(Value::Null)
        }
        None => Value::Null,
    };
    let at = position(&s["geoDataExif"])
        .map(|p| (p, "camera"))
        .or_else(|| Some((file?.position?, "camera")))
        .or_else(|| position(&s["geoData"]).map(|p| (p, "google")));
    let named = at.and_then(|((lat, lon), _)| gazetteer().name(lat, lon));
    let taken = times::weigh(&Clues {
        google: seconds(&s["photoTakenTime"]),
        camera: file.and_then(|f| Some((f.time?, f.offset_minutes))),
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
    let mut texts: Vec<(&str, String)> = vec![("name", item.name.clone())];
    texts.extend(caption.map(|c| ("caption", c.to_string())));
    if let Some(n) = &named {
        let words: Vec<&str> = [&n.place, &n.region, &n.country]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect();
        if !words.is_empty() {
            texts.push(("place", words.join(", ")));
        }
    }
    for album in &item.albums {
        texts.push(("album", album.clone()));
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
        texts.push(("person", person.to_string()));
        tx.execute("INSERT INTO item_people VALUES(?1, ?2)", [id, person])
            .map_err(db_error)?;
    }
    for (source, text) in texts {
        tx.prepare_cached("INSERT INTO texts(item, source, text) VALUES(?1, ?2, ?3)")
            .and_then(|mut q| q.execute([id, source, &text]))
            .map_err(db_error)?;
    }
    Ok(())
}
