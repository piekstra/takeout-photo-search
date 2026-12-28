//! `tps get`: originals out of the export, by the offsets the index holds.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, FileTimes};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use pk_cli_core::{output, CliError};
use rusqlite::Connection;
use serde_json::{json, Value};

use crate::cli::GetArgs;
use crate::library::{db_error, Library};
use crate::names;
use crate::show;
use crate::source::{Archive, Span};
use crate::ziptoc::{self, Packed};
use crate::Outcome;

/// Where one item's bytes are.
#[derive(Debug, Clone)]
pub struct Located {
    pub item: String,
    pub name: String,
    pub taken: Option<i64>,
    pub archive: Archive,
    pub span: Span,
    pub packed: Packed,
}

/// The copies of an item, the best first: a zip on disk before one in Drive.
pub fn locate(db: &Connection, item: &str) -> Result<Vec<Located>, CliError> {
    db.prepare_cached(
        "SELECT m.name, i.taken_utc, a.address, a.name, a.size, a.stamp,
                m.span_start, m.span_end, m.crc, m.size, m.packed, m.method
         FROM members m JOIN archives a ON a.id = m.archive JOIN items i ON i.id = m.item
         WHERE m.item = ?1 ORDER BY a.address LIKE 'gdrive:%', a.name",
    )
    .and_then(|mut q| {
        q.query_map([item], |r| {
            Ok(Located {
                item: item.to_string(),
                name: r.get(0)?,
                taken: r.get(1)?,
                archive: Archive {
                    address: r.get(2)?,
                    name: r.get(3)?,
                    size: r.get::<_, i64>(4)? as u64,
                    stamp: r.get(5)?,
                },
                span: Span {
                    start: r.get::<_, i64>(6)? as u64,
                    end: r.get::<_, i64>(7)? as u64,
                },
                packed: Packed {
                    crc: r.get(8)?,
                    size: r.get::<_, i64>(9)? as u64,
                    packed: r.get::<_, i64>(10)? as u64,
                    method: r.get(11)?,
                },
            })
        })?
        .collect()
    })
    .map_err(db_error)
}

pub fn run(
    library: &Library,
    args: &GetArgs,
    json: bool,
    quiet: bool,
) -> Result<Outcome, CliError> {
    let db = &library.db;
    let mut wanted: Vec<String> = Vec::new();
    for id in &args.ids {
        if id == "-" {
            let mut text = String::new();
            io::stdin()
                .read_to_string(&mut text)
                .map_err(|e| CliError::Other(format!("reading ids: {e}")))?;
            wanted.extend(text.split_whitespace().map(str::to_string));
        } else {
            wanted.push(id.clone());
        }
    }
    // Every id is looked up before anything is written.
    let mut seen = HashSet::new();
    let mut by_archive: BTreeMap<String, Vec<Located>> = BTreeMap::new();
    let mut unreadable = Vec::new();
    for id in &wanted {
        let id = output::scalar(&show::find(db, id)?["id"]);
        if !seen.insert(id.clone()) {
            continue;
        }
        let copies = locate(db, &id)?;
        match copies.iter().find(|c| c.archive.is_there()) {
            Some(one) => by_archive
                .entry(one.archive.address.clone())
                .or_default()
                .push(one.clone()),
            None => unreadable.push(json!({
                "id": id,
                "message": format!(
                    "{} is not there any more",
                    copies.first().map_or("its zip", |c| c.archive.address.as_str())
                ),
            })),
        }
    }
    let folder = &args.output;
    fs::create_dir_all(folder)
        .map_err(|e| CliError::Other(format!("cannot make {}: {e}", folder.display())))?;

    let mut files = Vec::new();
    let mut failed = unreadable;
    let mut claimed = HashSet::new();
    for mut located in by_archive.into_values() {
        located.sort_by_key(|l| l.span.start);
        let mut todo = Vec::new();
        for l in located {
            match destination(folder, &l, &mut claimed)? {
                Place::Held(path) => files.push(report(&l, &path, false)),
                Place::New(path) => todo.push((l, path)),
            }
        }
        let spans: Vec<Span> = todo.iter().map(|(l, _)| l.span).collect();
        let Some((first, _)) = todo.first() else {
            continue;
        };
        let mut done = 0;
        let read = first.archive.read_each(&spans, &mut |i, from| {
            let (l, path) = &todo[i];
            match write(from, l, path) {
                Ok(()) => files.push(report(l, path, true)),
                Err(e) => failed.push(json!({"id": l.item, "message": e.to_string()})),
            }
            done = i + 1;
            Ok(())
        });
        if let Err(e) = read {
            for (l, _) in &todo[done..] {
                failed.push(json!({"id": l.item, "message": e.message()}));
            }
        }
    }
    if !quiet {
        for f in &failed {
            eprintln!(
                "not fetched: {}: {}",
                output::scalar(&f["id"]),
                output::scalar(&f["message"])
            );
        }
    }
    if files.is_empty() && !failed.is_empty() {
        return Err(CliError::Other(format!(
            "none fetched: {}",
            output::scalar(&failed[0]["message"])
        )));
    }
    let outcome = Outcome::of(failed.len());
    output::emit(
        json,
        "fetched-list",
        json!({"items": files, "failed": failed}),
        |v| {
            for f in output::rows_of(v, "items") {
                println!("{}", output::scalar(&f["path"]));
            }
        },
    );
    Ok(outcome)
}

fn report(l: &Located, path: &Path, new: bool) -> Value {
    json!({
        "id": l.item,
        "path": path.display().to_string(),
        "bytes": l.packed.size,
        "new": new,
    })
}

enum Place {
    /// The same file is there already.
    Held(PathBuf),
    New(PathBuf),
}

/// The original name, or with the id in it when another file has that name,
/// there already or earlier in this run (`claimed`, in lower case, since
/// some file systems take `A.jpg` and `a.jpg` for one).
fn destination(
    folder: &Path,
    l: &Located,
    claimed: &mut HashSet<String>,
) -> Result<Place, CliError> {
    // A name in a zip can be anything; only its last part is used.
    let name = l.name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = match name {
        "" | "." | ".." => l.item.as_str(),
        n => n,
    };
    let (stem, _) = names::split(name);
    let ext = &name[stem.len()..];
    for candidate in [name.to_string(), format!("{stem} {}{ext}", l.item)] {
        let key = candidate.to_lowercase();
        if claimed.contains(&key) {
            continue;
        }
        let path = folder.join(candidate);
        match path.symlink_metadata() {
            Err(_) => {
                claimed.insert(key);
                return Ok(Place::New(path));
            }
            Ok(_) if holds(&path, l.packed) => return Ok(Place::Held(path)),
            Ok(_) => {}
        }
    }
    Err(CliError::Other(format!(
        "{} holds other files named {name} and {stem} {}{ext}",
        folder.display(),
        l.item
    )))
}

fn holds(path: &Path, member: Packed) -> bool {
    let same_size = fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == member.size);
    let sum = || -> io::Result<u32> {
        let mut crc = flate2::CrcReader::new(File::open(path)?);
        io::copy(&mut crc, &mut io::sink())?;
        Ok(crc.crc().sum())
    };
    same_size && sum().is_ok_and(|s| s == member.crc)
}

/// Unpack into a file beside the destination, renamed once it is whole.
fn write(from: &mut dyn Read, l: &Located, path: &Path) -> io::Result<()> {
    let part = path.with_file_name(format!(".{}.part", l.item));
    let result = (|| {
        let mut to = BufWriter::new(File::create(&part)?);
        ziptoc::unpack(from, l.packed, &mut to)?;
        to.flush()?;
        let file = to.into_inner().map_err(|e| e.into_error())?;
        if let Some(at) = l.taken.and_then(|t| u64::try_from(t).ok()) {
            let at = UNIX_EPOCH + Duration::from_secs(at);
            file.set_times(FileTimes::new().set_modified(at))?;
        }
        file.sync_all()?;
        fs::rename(&part, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}
