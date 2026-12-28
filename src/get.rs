//! `tps get`: originals out of the export, by the offsets the index holds.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, FileTimes};
use std::io::{self, BufWriter, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use pk_cli_core::{output, CliError};
use rusqlite::{Connection, Row};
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
                    size: unsigned(r, 4)?,
                    stamp: r.get(5)?,
                },
                span: Span {
                    start: unsigned(r, 6)?,
                    end: unsigned(r, 7)?,
                },
                packed: Packed {
                    crc: r.get(8)?,
                    size: unsigned(r, 9)?,
                    packed: unsigned(r, 10)?,
                    method: r.get(11)?,
                },
            })
        })?
        .collect()
    })
    .map_err(db_error)
}

fn unsigned(r: &Row, column: usize) -> rusqlite::Result<u64> {
    let n: i64 = r.get(column)?;
    u64::try_from(n).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(column, n))
}

/// Why one item was not fetched, with a code that scripts can go by.
fn failure(item: &str, code: &str, message: impl std::fmt::Display) -> Value {
    json!({"id": item, "code": code, "message": message.to_string()})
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
            if io::stdin().is_terminal() {
                return Err(CliError::Usage(
                    "`-` reads ids from standard input: tps search kite --ids | tps get -".into(),
                ));
            }
            let mut text = String::new();
            io::stdin()
                .read_to_string(&mut text)
                .map_err(|e| CliError::Other(format!("reading ids: {e}")))?;
            wanted.extend(text.split_whitespace().map(str::to_string));
        } else {
            wanted.push(id.clone());
        }
    }
    if wanted.is_empty() && !quiet {
        eprintln!("no ids were given");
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
            None => {
                let zip = copies.first().map(|c| c.archive.address.as_str());
                unreadable.push(failure(
                    &id,
                    "zip_gone",
                    format!(
                        "{} is not there any more, or has changed",
                        zip.unwrap_or("its zip")
                    ),
                ));
            }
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
            match destination(folder, &l, &mut claimed) {
                Ok(Place::Held(path)) => files.push(report(&l, &path, false)),
                Ok(Place::New(path)) => todo.push((l, path)),
                Err(why) => failed.push(failure(&l.item, "name_taken", why)),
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
                Err(e) => {
                    let code = match e.kind() {
                        _ if ziptoc::is_damage(&e) => "damaged",
                        io::ErrorKind::AlreadyExists => "name_taken",
                        _ => "not_written",
                    };
                    failed.push(failure(&l.item, code, e));
                }
            }
            done = i + 1;
            Ok(())
        });
        if let Err(e) = read {
            // The last one may only have been cut short.
            let last = done.checked_sub(1).map(|i| &todo[i].0.item);
            if last.is_some_and(|id| failed.last().is_some_and(|f| f["id"] == id.as_str())) {
                failed.pop();
                done -= 1;
            }
            let (code, why) = match e.is_auth() {
                true => (
                    "sign_in",
                    format!("{}; {}", e.message(), e.remedy().unwrap_or("")),
                ),
                false => ("zip_unreadable", e.message().to_string()),
            };
            for (l, _) in &todo[done..] {
                failed.push(failure(&l.item, code, &why));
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
    let outcome = Outcome::of(failed.len());
    output::emit(
        json,
        "get-report",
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

/// The name for a copy. A name in a zip can be anything, so only its last part
/// is used, or the id.
pub fn plain_name(l: &Located) -> &str {
    match l.name.rsplit(['/', '\\']).next().unwrap_or_default() {
        "" | "." | ".." => &l.item,
        n => n,
    }
}

/// The original name, or with the id in it when another file has that name,
/// there already or earlier in this run (`claimed`, in lower case, since
/// some file systems take `A.jpg` and `a.jpg` for one).
fn destination(folder: &Path, l: &Located, claimed: &mut HashSet<String>) -> Result<Place, String> {
    let name = plain_name(l);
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
    Err(format!(
        "{} holds other files named {name} and {stem} {}{ext}",
        folder.display(),
        l.item
    ))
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

/// Unpack into a file beside the destination, which gets its name once it is
/// whole. Another run at the same time has a file of its own.
fn write(from: &mut dyn Read, l: &Located, path: &Path) -> io::Result<()> {
    let part = path.with_file_name(format!(".{}.{}.part", l.item, std::process::id()));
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
        name_without_replacing(&part, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

/// A file that came to be there since it was looked for stays too: unlike a
/// rename, a link fails then.
pub fn name_without_replacing(part: &Path, path: &Path) -> io::Result<()> {
    match fs::hard_link(part, path) {
        Ok(()) => fs::remove_file(part),
        // Some disks have no links.
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists && path.symlink_metadata().is_err() => {
            fs::rename(part, path)
        }
        Err(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("another {} has appeared; run this again", path.display()),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_appeared_meanwhile_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (part, path) = (dir.path().join("part"), dir.path().join("a.jpg"));
        fs::write(&part, "new").unwrap();
        fs::write(&path, "theirs").unwrap();
        let e = name_without_replacing(&part, &path).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"theirs");
        fs::remove_file(&path).unwrap();
        name_without_replacing(&part, &path).unwrap();
        assert!(path.is_file() && !part.exists());
    }
}
