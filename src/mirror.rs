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

use jiff::Timestamp;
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
            fs::create_dir_all(named).map_err(failed)?;
            let folder = fs::canonicalize(named).map_err(failed)?;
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
    let todo = undone(&library.db, &to.name(), &there, kept(&library.folder)?)?;
    let total = todo.len();
    let bundles = split(todo, (args.bundle_size * 1e6) as u64);
    let count = bundles.len();
    let run = Timestamp::now().strftime("%Y%m%dT%H%M%SZ").to_string();
    let (mut files, mut bytes) = (0, 0);
    let mut stopped = None;
    for (i, bundle) in bundles.iter().enumerate() {
        let size: u64 = bundle.iter().map(|k| k.bytes).sum();
        stopped = no_room(&library.folder, size, args.keep_free);
        if stopped.is_some() {
            break;
        }
        let name = format!("tps-files-{run}-{:04}.zip", i + 1);
        let made = scratch.folder().join(&name);
        pack(&library.folder, bundle, &made)
            .map_err(|e| CliError::Other(format!("cannot make {name}: {e}")))?;
        to.put(&made, &name)?;
        scratch.clear()?;
        let tx = write(&library.db)?;
        for k in bundle {
            tx.prepare_cached("INSERT OR REPLACE INTO mirrored VALUES(?1, ?2, ?3, ?4)")
                .and_then(|mut q| q.execute(params![to.name(), k.path, k.stamp, name]))
                .map_err(db_error)?;
        }
        tx.commit().map_err(db_error)?;
        files += bundle.len();
        bytes += size;
        if !quiet {
            eprintln!("{} of {count}: {name}: {} files", i + 1, bundle.len());
        }
    }
    let index_size = fs::metadata(library.folder.join(INDEX)).map_or(0, |m| m.len());
    stopped = stopped.or_else(|| no_room(&library.folder, 2 * index_size, args.keep_free));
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

fn no_room(folder: &Path, needs: u64, keep_free: f64) -> Option<String> {
    let free = free_bytes(folder)?;
    ((free as f64) < needs as f64 + keep_free.max(0.0) * 1e9).then(|| {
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
            if let Some(under) = path.strip_prefix(library).ok().and_then(Path::to_str) {
                out.push(Kept {
                    path: under.to_string(),
                    bytes: meta.len(),
                    stamp: format!("{}-{changed}", meta.len()),
                });
            }
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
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
