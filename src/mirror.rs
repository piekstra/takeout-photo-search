//! `tps mirror`: a second copy of the index and of what the passes keep, in a
//! folder on disk or in Drive.
//!
//! A library has hundreds of thousands of small files, so they travel in zips.
//! A run adds zips with what is new or changed since the last one and replaces
//! only the index. It never deletes.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use pk_cli_core::{output, CliError};
use rusqlite::{params, Connection};
use serde_json::json;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::cli::MirrorArgs;
use crate::drive;
use crate::fetch::{free_bytes, Scratch};
use crate::index;
use crate::library::{db_error, write, Library, INDEX};
use crate::Outcome;

/// The folders of a library that passes fill.
const KEPT: [&str; 3] = ["small", "frames", "sound"];
const INDEX_ZIP: &str = "tps-index.zip";
const FILES_ZIP: &str = "tps-files-";
/// The setting with the zip that is on its way to a destination, whose name
/// follows. After a run that was cut off, the next one puts its own in its place.
const ON_ITS_WAY: &str = "mirroring ";

/// The setting in the copy of the index at a destination: a library made of it
/// has the files with other times than those that were noted.
const UNPACKED: &str = "unpacked_from_a_mirror";

/// Whether a zip is of a mirror, by its name, and so of no export.
pub fn is_mirror(name: &str) -> bool {
    name == INDEX_ZIP || name.starts_with(FILES_ZIP)
}

enum Destination {
    Disk(PathBuf),
    Drive(String),
}

impl Destination {
    fn new(library: &Library, named: &str) -> Result<Self, CliError> {
        let known = index::known(&library.db)?;
        let (here, address) = if named.starts_with(drive::SCHEME) {
            let folder = drive::folder(named)?;
            (Destination::Drive(folder.clone()), folder)
        } else {
            let failed = |e: io::Error| CliError::Other(format!("cannot open {named}: {e}"));
            let folder = real(Path::new(named)).map_err(failed)?;
            let own = fs::canonicalize(&library.folder).map_err(failed)?;
            if folder.starts_with(&own) {
                return Err(CliError::Usage(format!("{named} is inside the library")));
            }
            let address = folder.display().to_string();
            (Destination::Disk(folder), address)
        };
        // `tps index` would take the zips there for a part of the export.
        if known.iter().any(|a| a.folder() == Some(address.as_str())) {
            return Err(CliError::Usage(format!(
                "{named} holds the export; name another folder"
            )));
        }
        if let Destination::Disk(folder) = &here {
            fs::create_dir_all(folder)
                .map_err(|e| CliError::Other(format!("cannot make {named}: {e}")))?;
        }
        Ok(here)
    }

    /// What it is called in the index.
    fn name(&self) -> String {
        match self {
            Destination::Disk(folder) => folder.display().to_string(),
            Destination::Drive(address) => address.clone(),
        }
    }

    fn holds(&self) -> Result<HashSet<String>, CliError> {
        match self {
            Destination::Drive(address) => drive::names(address),
            Destination::Disk(folder) => fs::read_dir(folder)
                .and_then(|d| {
                    d.map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
                        .collect()
                })
                .map_err(|e| CliError::Other(format!("cannot list {}: {e}", folder.display()))),
        }
    }

    /// Put a file there whole, in place of one of that name.
    fn put(&self, file: &Path, name: &str) -> Result<(), CliError> {
        match self {
            Destination::Drive(address) => drive::put(file, &format!("{address}/{name}")),
            Destination::Disk(folder) => {
                let part = folder.join(format!(".{name}.part"));
                let result = fs::copy(file, &part)
                    .and_then(|_| File::open(&part)?.sync_all())
                    .and_then(|()| fs::rename(&part, folder.join(name)));
                if result.is_err() {
                    let _ = fs::remove_file(&part);
                }
                result.map_err(|e| {
                    CliError::Other(format!("cannot write {name} in {}: {e}", folder.display()))
                })
            }
        }
    }
}

/// The path without links, also of a folder that is not there yet.
fn real(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    match fs::canonicalize(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => Ok(real(parent)?.join(name)),
            _ => Err(e),
        },
        found => found,
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Kept {
    /// Under the library folder.
    path: String,
    bytes: u64,
    stamp: String,
}

pub fn run(
    library: &Library,
    args: &MirrorArgs,
    json: bool,
    quiet: bool,
) -> Result<Outcome, CliError> {
    let to = Destination::new(library, &args.destination)?;
    let scratch = Scratch::new(library)?;
    let there = to.holds()?;
    let kept = kept(&library.folder)?;
    if index::setting(&library.db, UNPACKED)?.is_some() {
        note_new_times(&library.db, &kept)?;
    }
    let todo = undone(&library.db, &to.name(), &there, kept)?;
    let total = todo.len();
    let bundles = split(todo, (args.bundle_size * 1e6) as u64);
    let count = bundles.len();
    let on_its_way = format!("{ON_ITS_WAY}{}", to.name());
    let cut_off = index::setting(&library.db, &on_its_way)?.unwrap_or_default();
    let first = match number(&cut_off) {
        Some(n) => n,
        None => 1 + last_number(&library.db, &to.name(), &there)?,
    };
    let (mut files, mut bytes) = (0, 0);
    let mut stopped = None;
    for (i, bundle) in bundles.iter().enumerate() {
        let size: u64 = bundle.iter().map(|k| k.bytes).sum();
        stopped = no_room(free_bytes(&library.folder), size, args.keep_free);
        if stopped.is_some() {
            break;
        }
        let name = format!("{FILES_ZIP}{:06}.zip", first + i as u64);
        let made = scratch.folder().join(&name);
        pack(&library.folder, bundle, &made)
            .map_err(|e| CliError::Other(format!("cannot make {name}: {e}")))?;
        index::set(&library.db, &on_its_way, &name)?;
        to.put(&made, &name)?;
        scratch.clear()?;
        let tx = write(&library.db)?;
        for k in bundle {
            tx.prepare_cached("INSERT OR REPLACE INTO mirrored VALUES(?1, ?2, ?3, ?4)")
                .and_then(|mut q| q.execute(params![to.name(), k.path, k.stamp, name]))
                .map_err(db_error)?;
        }
        tx.execute("DELETE FROM settings WHERE key = ?1", [&on_its_way])
            .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        files += bundle.len();
        bytes += size;
        if !quiet {
            eprintln!("{} of {count}: {name}: {} files", i + 1, bundle.len());
        }
    }
    let index_size = fs::metadata(library.folder.join(INDEX)).map_or(0, |m| m.len());
    stopped =
        stopped.or_else(|| no_room(free_bytes(&library.folder), 2 * index_size, args.keep_free));
    if stopped.is_none() {
        send_index(library, &scratch, &to)?;
    }
    let left = total - files;
    let mut report = json!({
        "destination": to.name(),
        "files": files,
        "bytes": bytes,
        "left": left,
        "index": stopped.is_none(),
    });
    if let Some(why) = &stopped {
        report["stopped"] = json!(why);
    }
    output::emit(json, "mirror-report", report, |v| {
        println!("{files} files and the index mirrored, {left} left");
        if let Some(why) = v["stopped"].as_str() {
            println!("stopped before the index: {why}");
        }
    });
    Ok(Outcome::of(usize::from(stopped.is_some())))
}

/// The number in the name of a zip of files.
fn number(name: &str) -> Option<u64> {
    let n = name.strip_prefix(FILES_ZIP)?.strip_suffix(".zip")?;
    n.parse().ok()
}

/// The highest number so far, at the destination or in the index.
fn last_number(
    db: &Connection,
    destination: &str,
    there: &HashSet<String>,
) -> Result<u64, CliError> {
    let recorded: Option<String> = db
        .query_row(
            "SELECT max(bundle) FROM mirrored WHERE destination = ?1",
            [destination],
            |r| r.get(0),
        )
        .map_err(db_error)?;
    let all = there.iter().chain(&recorded);
    Ok(all.filter_map(|n| number(n)).max().unwrap_or(0))
}

/// Why nothing more is made. Where the free space cannot be asked, it goes on.
fn no_room(free: Option<u64>, needs: u64, keep_free: f64) -> Option<String> {
    let free = free?;
    ((free as f64) < needs as f64 + keep_free * 1e9).then(|| {
        format!(
            "{} GB is free, and --keep-free asks for {keep_free} GB",
            free / 1_000_000_000
        )
    })
}

/// Everything the passes keep.
fn kept(library: &Path) -> Result<Vec<Kept>, CliError> {
    let mut out = Vec::new();
    let mut folders: Vec<PathBuf> = KEPT.iter().map(|k| library.join(k)).collect();
    while let Some(folder) = folders.pop() {
        if !folder.exists() {
            continue;
        }
        let failed =
            |e: io::Error| CliError::Other(format!("cannot list {}: {e}", folder.display()));
        for entry in fs::read_dir(&folder).map_err(failed)? {
            let path = entry.map_err(failed)?.path();
            // What a run that was killed was writing.
            if path.extension().is_some_and(|e| e == "part" || e == "new") {
                continue;
            }
            let meta = match fs::metadata(&path) {
                Ok(meta) => meta,
                // Deleted since the folder was listed.
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(failed(e)),
            };
            if meta.is_dir() {
                folders.push(path);
                continue;
            }
            let changed = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            let under = path.strip_prefix(library).ok().and_then(Path::to_str);
            let under = under
                .ok_or_else(|| CliError::Other(format!("{} has no UTF-8 name", path.display())))?;
            out.push(Kept {
                path: under.to_string(),
                bytes: meta.len(),
                stamp: format!("{}-{changed}", meta.len()),
            });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// After unpacking a mirror: a file of the same size is the one that was noted,
/// or everything would be sent again.
fn note_new_times(db: &Connection, kept: &[Kept]) -> Result<(), CliError> {
    let tx = write(db)?;
    let destinations: String = tx
        .query_row(
            "SELECT json_group_array(DISTINCT destination) FROM mirrored",
            [],
            |r| r.get(0),
        )
        .map_err(db_error)?;
    for k in kept {
        // By the whole key, or each file would search the whole table.
        tx.prepare_cached(
            "UPDATE mirrored SET stamp = ?1
             WHERE destination IN (SELECT value FROM json_each(?2)) AND path = ?3
             AND stamp LIKE ?4",
        )
        .and_then(|mut q| {
            q.execute(params![
                k.stamp,
                destinations,
                k.path,
                format!("{}-%", k.bytes)
            ])
        })
        .map_err(db_error)?;
    }
    tx.execute("DELETE FROM settings WHERE key = ?1", [UNPACKED])
        .map_err(db_error)?;
    tx.commit().map_err(db_error)
}

/// Leave out what a zip that is still at the destination has.
fn undone(
    db: &Connection,
    destination: &str,
    there: &HashSet<String>,
    kept: Vec<Kept>,
) -> Result<Vec<Kept>, CliError> {
    let done: HashMap<String, String> = db
        .prepare("SELECT path, stamp, bundle FROM mirrored WHERE destination = ?1")
        .and_then(|mut q| {
            let rows = q.query_map([destination], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?))
            })?;
            rows.filter(|r| {
                r.as_ref()
                    .map_or(true, |(_, _, bundle)| there.contains(bundle))
            })
            .map(|r| r.map(|(path, stamp, _)| (path, stamp)))
            .collect()
        })
        .map_err(db_error)?;
    Ok(kept
        .into_iter()
        .filter(|k| done.get(&k.path) != Some(&k.stamp))
        .collect())
}

fn split(todo: Vec<Kept>, most: u64) -> Vec<Vec<Kept>> {
    let mut out: Vec<Vec<Kept>> = Vec::new();
    let mut held = 0;
    for k in todo {
        match out.last_mut() {
            Some(bundle) if held + k.bytes <= most => {
                held += k.bytes;
                bundle.push(k);
            }
            _ => {
                held = k.bytes;
                out.push(vec![k]);
            }
        }
    }
    out
}

/// The files are compressed already.
fn pack(library: &Path, files: &[Kept], to: &Path) -> io::Result<()> {
    let mut z = ZipWriter::new(BufWriter::new(File::create(to)?));
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .unix_permissions(0o600);
    for k in files {
        z.start_file(k.path.as_str(), options)?;
        io::copy(&mut File::open(library.join(&k.path))?, &mut z)?;
    }
    z.finish()?.into_inner().map_err(|e| e.into_error())?;
    Ok(())
}

fn send_index(library: &Library, scratch: &Scratch, to: &Destination) -> Result<(), CliError> {
    let copy = scratch.folder().join(INDEX);
    let text = copy
        .to_str()
        .ok_or_else(|| CliError::Usage("the library is not in a UTF-8 path".into()))?;
    // Whole and consistent, also while another command writes.
    library
        .db
        .execute("VACUUM INTO ?1", [text])
        .map_err(db_error)?;
    let other = Connection::open(&copy).map_err(db_error)?;
    index::set(&other, UNPACKED, "1")?;
    other.close().map_err(|(_, e)| db_error(e))?;
    let made = scratch.folder().join(INDEX_ZIP);
    let pack = || -> io::Result<()> {
        let mut z = ZipWriter::new(BufWriter::new(File::create(&made)?));
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .large_file(true)
            .unix_permissions(0o600);
        z.start_file(INDEX, options)?;
        io::copy(&mut File::open(&copy)?, &mut z)?;
        z.finish()?.into_inner().map_err(|e| e.into_error())?;
        Ok(())
    };
    pack().map_err(|e| CliError::Other(format!("cannot make {INDEX_ZIP}: {e}")))?;
    to.put(&made, INDEX_ZIP)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(path: &str, bytes: u64) -> Kept {
        Kept {
            path: path.into(),
            bytes,
            stamp: format!("{bytes}-1"),
        }
    }

    #[test]
    fn bundles_stay_under_the_size() {
        let of = |sizes: &[u64]| -> Vec<usize> {
            let all = sizes.iter().map(|n| kept("a", *n)).collect();
            split(all, 10).iter().map(Vec::len).collect()
        };
        assert_eq!(of(&[]), [0; 0]);
        assert_eq!(of(&[4, 6, 1]), [2, 1]);
        assert_eq!(of(&[1, 30, 1]), [1, 1, 1]);
    }

    #[test]
    fn only_what_a_zip_that_is_there_has_is_done() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("schema/8-mirror.sql"))
            .unwrap();
        db.execute_batch(
            "INSERT INTO mirrored VALUES
             ('d', 'same', '5-1', 'tps-files-000001.zip'),
             ('d', 'changed', '4-1', 'tps-files-000001.zip'),
             ('d', 'lost', '5-1', 'tps-files-000007.zip'),
             ('other', 'elsewhere', '5-1', 'tps-files-000009.zip')",
        )
        .unwrap();
        let there: HashSet<String> = ["tps-files-000001.zip", "x.zip"].map(String::from).into();
        let all = ["same", "changed", "lost", "elsewhere", "new"].map(|p| kept(p, 5));
        let left = undone(&db, "d", &there, all.to_vec()).unwrap();
        let left: Vec<&str> = left.iter().map(|k| k.path.as_str()).collect();
        assert_eq!(left, ["changed", "lost", "elsewhere", "new"]);
        // Later than the one that was taken away, whose place is not reused.
        assert_eq!(last_number(&db, "d", &there).unwrap(), 7);
        assert_eq!(last_number(&db, "none", &HashSet::new()).unwrap(), 0);
    }

    #[test]
    fn room_is_kept_free() {
        assert!(no_room(Some(5_000_000_000), 1_000_000_000, 4.0).is_none());
        assert!(no_room(Some(5_000_000_000), 1_000_000_001, 4.0).is_some());
        assert!(no_room(None, u64::MAX, 4.0).is_none());
    }
}
