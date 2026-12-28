//! `tps scan`: read the photos themselves.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use pk_cli_core::{output, CliError};
use rusqlite::{params, params_from_iter, Connection};
use serde_json::json;

use crate::cli::{PassArgs, ScanArgs};
use crate::fetch::{batches, free_bytes, Scratch, Unread};
use crate::filter::Filter;
use crate::get::{locate, Located};
use crate::index;
use crate::library::{db_error, write, Library};
use crate::picture::{self, Camera};
use crate::Outcome;

/// More small files than this at once gain nothing.
const MOST_IN_BATCH: usize = 500;

/// Where an item's small copy is kept.
pub fn small_path(library: &Path, item: &str) -> PathBuf {
    library
        .join("small")
        .join(&item[..2])
        .join(format!("{item}.jpg"))
}

#[derive(Default)]
struct Facts {
    camera: Camera,
    size: Option<(u32, u32)>,
    look: Option<u64>,
}

pub fn run(
    library: &Library,
    args: &ScanArgs,
    json: bool,
    quiet: bool,
) -> Result<Outcome, CliError> {
    let db = &library.db;
    let filter = Filter::new(&args.filter)?;
    if !quiet {
        for note in &filter.notes {
            eprintln!("{note}");
        }
    }
    let retry = if args.retry_failed {
        "AND facts.error IS NULL"
    } else {
        ""
    };
    let (wanted, gone) = pending(
        db,
        &format!(
            "items.kind = 'photo' AND {} AND NOT EXISTS
             (SELECT 1 FROM facts WHERE facts.item = items.id {retry})",
            filter.sql
        ),
        &filter.values,
        &args.pass,
    )?;
    let scratch = Scratch::new(library)?;
    let folder = library.folder.as_path();
    let total = wanted.len();
    let (mut done, mut failed) = (0, 0);
    let mut told = Instant::now();
    let mut stopped = None;
    let mut unread = Unread::default();
    for batch in batches(wanted, args.pass.scratch_bytes(), MOST_IN_BATCH) {
        if unread.skips(&batch) {
            continue;
        }
        if let Some(why) = short_of_space(library, &args.pass, &batch) {
            stopped = Some(why);
            break;
        }
        let fetched = scratch.fetch(&batch);
        if let Some(e) = &fetched.stopped {
            unread.note(&batch, e);
        }
        let work: Vec<_> = batch.iter().zip(&fetched.files).collect();
        each_in_parallel(
            &work,
            args.pass.jobs(),
            |(l, path)| {
                let path = path.as_ref().map_err(Clone::clone)?;
                read(folder, l, path, args.small)
            },
            |(l, _), result| {
                if result.is_err() {
                    failed += 1;
                }
                // One by one: what is read is kept when the run is stopped,
                // and others can write in between.
                let tx = write(db)?;
                store(&tx, &l.item, result)?;
                index::set(&tx, index::STALE, "1")?;
                tx.commit().map_err(db_error)
            },
        )?;
        scratch.clear()?;
        done += work.len();
        if !quiet && (told.elapsed() > Duration::from_secs(5) || done == total) {
            eprintln!("scanned {done} of {total}");
            told = Instant::now();
        }
    }
    drop(scratch);
    stopped = stopped.or(unread.why);
    index::resolve_if_stale(db)?;
    if !quiet {
        if let Some(why) = &stopped {
            eprintln!("stopped: {why}");
        }
    }
    let outcome = Outcome::of(failed + usize::from(stopped.is_some()));
    let mut report = json!({
        "scanned": done - failed,
        "failed": failed,
        "left": total - done,
        "zips_gone": gone,
    });
    if let Some(why) = stopped {
        report["stopped"] = json!(why);
    }
    output::emit(json, "scan-report", report, |v| {
        println!(
            "{} scanned, {} failed, {} left",
            v["scanned"], v["failed"], v["left"]
        );
        if gone > 0 {
            println!("{gone} skipped: their zip is not there any more");
        }
    });
    Ok(outcome)
}

/// `--limit` for SQL, where a negative number is none.
pub fn at_most(limit: usize) -> i64 {
    match limit {
        0 => -1,
        n => i64::try_from(n).unwrap_or(-1),
    }
}

/// The items under `condition` and where to read them, and how many have no
/// zip left to read them from.
pub fn pending(
    db: &Connection,
    condition: &str,
    values: &[rusqlite::types::Value],
    pass: &PassArgs,
) -> Result<(Vec<Located>, usize), CliError> {
    let limit = at_most(pass.limit);
    let ids: Vec<String> = db
        .prepare(&format!(
            "SELECT items.id FROM items WHERE {condition}
             ORDER BY items.taken_utc, items.id LIMIT {limit}"
        ))
        .and_then(|mut q| {
            q.query_map(params_from_iter(values), |r| r.get(0))?
                .collect()
        })
        .map_err(db_error)?;
    // Asked once for each zip, not for each photo.
    let mut there = std::collections::HashMap::new();
    let mut gone = 0;
    let mut wanted = Vec::with_capacity(ids.len());
    for id in ids {
        let copy = locate(db, &id)?.into_iter().find(|c| {
            *there
                .entry(c.archive.address.clone())
                .or_insert_with(|| c.archive.is_there())
        });
        match copy {
            Some(c) => wanted.push(c),
            None => gone += 1,
        }
    }
    Ok((wanted, gone))
}

/// Why the next batch must not be fetched, if so.
pub fn short_of_space(library: &Library, pass: &PassArgs, batch: &[Located]) -> Option<String> {
    let free = free_bytes(&library.folder)?;
    let needs: u64 = batch.iter().map(|l| l.packed.size).sum();
    (free < needs.saturating_add(pass.keep_free_bytes())).then(|| {
        format!(
            "{} GB is free, and --keep-free asks for {} GB",
            free / 1_000_000_000,
            pass.keep_free
        )
    })
}

/// Run `work` on every element with `jobs` threads, and `finish` on this one
/// with each result as it comes.
pub fn each_in_parallel<T: Sync, R: Send>(
    all: &[T],
    jobs: usize,
    work: impl Fn(&T) -> R + Sync,
    mut finish: impl FnMut(&T, R) -> Result<(), CliError>,
) -> Result<(), CliError> {
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        let (send, results) = mpsc::channel();
        for _ in 0..jobs.min(all.len()) {
            let send = send.clone();
            let (next, work) = (&next, &work);
            s.spawn(move || loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(one) = all.get(i) else { break };
                if send.send((i, work(one))).is_err() {
                    break;
                }
            });
        }
        drop(send);
        for (i, result) in results {
            finish(&all[i], result)?;
        }
        Ok(())
    })
}

fn read(library: &Path, l: &Located, path: &Path, side: u32) -> Result<Facts, String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let camera = picture::camera(&bytes);
    let image = picture::open(path, &bytes, &camera)?;
    if side > 0 {
        let to = small_path(library, &l.item);
        let jpeg = picture::small(&image, side)?;
        write_whole(&to, &jpeg).map_err(|e| format!("cannot write {}: {e}", to.display()))?;
    }
    Ok(Facts {
        camera,
        size: Some((image.width(), image.height())),
        look: Some(picture::look(&image)),
    })
}

/// Write a file so that it is there whole or not at all.
pub fn write_whole(to: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let folder = to.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(folder)?;
    let part = to.with_extension("part");
    fs::write(&part, bytes)?;
    fs::rename(&part, to)
}

fn store(db: &Connection, item: &str, result: Result<Facts, String>) -> Result<(), CliError> {
    let (f, error) = match result {
        Ok(f) => (f, None),
        Err(e) => (Facts::default(), Some(e)),
    };
    db.prepare_cached(
        "INSERT OR REPLACE INTO facts(item, scanned_at, error, width, height, make, model,
         camera_time, camera_offset, lat, lon, look)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )
    .and_then(|mut q| {
        q.execute(params![
            item,
            Timestamp::now().to_string(),
            error,
            f.size.map(|s| s.0),
            f.size.map(|s| s.1),
            f.camera.make,
            f.camera.model,
            f.camera.time.map(|t| t.to_string()),
            f.camera.offset_minutes,
            f.camera.position.map(|p| p.0),
            f.camera.position.map(|p| p.1),
            f.look.map(|l| l as i64),
        ])
    })
    .map(|_| ())
    .map_err(db_error)
}
