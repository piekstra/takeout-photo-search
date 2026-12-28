//! `tps scan`: read the photos and videos themselves.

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
use crate::names::{self, Kind};
use crate::picture::{self, Camera};
use crate::sound;
use crate::video::{self, Choice, Probe};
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

/// Why an item was not read.
pub enum Fault {
    /// Something is wrong with the file: noted, and not tried again unasked.
    Item(String),
    /// Something is wrong here, such as a full disk: the run stops, and the
    /// item stays to be done.
    Here(String),
}

impl From<String> for Fault {
    fn from(why: String) -> Self {
        Fault::Item(why)
    }
}

/// So little that a program fails for want of it, whatever it says.
const NO_SPACE: u64 = 100_000_000;

impl Fault {
    /// The same, or that the disk is full when that may be the cause.
    fn or_full(self, folder: &Path) -> Self {
        match free_bytes(folder) {
            Some(free) if free < NO_SPACE => Fault::Here("the disk is full".into()),
            _ => self,
        }
    }
}

/// Where a video's sound is kept, with `--keep-sound`.
pub fn sound_path(library: &Path, item: &str) -> PathBuf {
    library
        .join("sound")
        .join(&item[..2])
        .join(format!("{item}.m4a"))
}

/// Where the frames of a video are kept.
pub fn frames_folder(library: &Path, item: &str) -> PathBuf {
    library.join("frames").join(&item[..2]).join(item)
}

pub fn frame_path(library: &Path, item: &str, at_ms: i64) -> PathBuf {
    frames_folder(library, item).join(format!("{at_ms}.jpg"))
}

/// Where they are until the index says that they are kept.
fn new_frames(library: &Path, item: &str) -> PathBuf {
    frames_folder(library, item).with_extension("new")
}

/// Put the frames of a scan in place of those of the one before, if any.
fn place_frames(library: &Path, item: &str) -> std::io::Result<()> {
    let (kept, new) = (frames_folder(library, item), new_frames(library, item));
    if kept.exists() {
        fs::remove_dir_all(&kept)?;
    }
    if new.exists() {
        fs::rename(&new, &kept)?;
    }
    Ok(())
}

#[derive(Default)]
struct Facts {
    camera: Camera,
    size: Option<(u32, u32)>,
    look: Option<u64>,
    video: Option<Probe>,
    frames: Vec<(i64, &'static str)>,
    /// Why its sound is not kept, though that was asked. `listen` then reads
    /// the video.
    sound_lost: Option<String>,
}

pub fn run(
    library: &Library,
    args: &ScanArgs,
    json: bool,
    quiet: bool,
) -> Result<Outcome, CliError> {
    let db = &library.db;
    if args.frame_every.is_nan()
        || args.frame_every <= 0.0
        || !(0.0..=1.0).contains(&args.scene_score)
    {
        return Err(CliError::Usage(
            "--frame-every is more than 0 seconds and --scene-score from 0 to 1".into(),
        ));
    }
    let by_length = args.filter.longer.or(args.filter.shorter).is_some();
    if by_length && !args.again {
        return Err(CliError::Usage(
            "a video's length is known once it is scanned: --longer and --shorter work here \
             only with --again"
                .into(),
        ));
    }
    let filter = Filter::new(&args.filter)?;
    if !quiet {
        for note in &filter.notes {
            eprintln!("{note}");
        }
    }
    let mut enough = String::new();
    if args.again {
        enough.push_str(" AND 0");
    }
    if args.retry_failed {
        enough.push_str(" AND facts.error IS NULL");
    }
    if args.small > 0 {
        // Scanned without a small copy, and now one is wanted.
        enough.push_str(" AND (facts.error IS NOT NULL OR facts.small > 0)");
    }
    let mut left_out = 0;
    let videos = if !video::can_read() {
        left_out = videos_under(db, &filter)?;
        if left_out > 0 && !quiet {
            eprintln!("{left_out} videos are left out: ffmpeg and ffprobe are not installed");
        }
        "AND items.kind = 'photo'"
    } else if args.motion {
        ""
    } else {
        "AND items.motion_of IS NULL"
    };
    let Pending { wanted, gone, all } = pending(
        db,
        &format!(
            "{} {videos} AND NOT EXISTS
             (SELECT 1 FROM facts WHERE facts.item = items.id {enough})",
            filter.sql
        ),
        &filter.values,
        &args.pass,
    )?;
    let scratch = Scratch::new(library)?;
    let folder = library.folder.as_path();
    let total = wanted.len();
    let (mut scanned, mut failed, mut sounds_lost) = (0, 0, 0);
    let mut told = Instant::now();
    let mut stopped = None;
    let mut unread = Unread::default();
    for batch in batches(wanted, args.pass.scratch_bytes(), MOST_IN_BATCH) {
        if unread.skips(&batch) {
            continue;
        }
        if let Some(why) = short_of_space(library, &args.pass, unpacked(&batch)) {
            stopped = Some(why);
            break;
        }
        let fetched = scratch.fetch(&batch);
        unread.note(&batch, &fetched);
        let work: Vec<_> = batch.iter().zip(&fetched.files).collect();
        each_in_parallel(
            &work,
            args.pass.jobs(),
            |(l, path)| {
                let path = path.as_ref().map_err(Clone::clone)?;
                read(folder, l, path, args)
            },
            |(l, _), result| {
                let result = match result.map_err(|e| e.or_full(folder)) {
                    Ok(facts) => {
                        scanned += 1;
                        if let Some(why) = &facts.sound_lost {
                            sounds_lost += 1;
                            if !quiet {
                                eprintln!("{}: its sound is not kept: {why}", l.item);
                            }
                        }
                        Ok(facts)
                    }
                    Err(Fault::Item(why)) => {
                        failed += 1;
                        Err(why)
                    }
                    Err(Fault::Here(why)) => {
                        stopped = Some(why);
                        return Ok(());
                    }
                };
                // One by one: what is read is kept when the run is stopped,
                // and others can write in between.
                let tx = write(db)?;
                store(&tx, &l.item, args.small, result)?;
                place_frames(folder, &l.item)
                    .map_err(|e| CliError::Other(format!("cannot keep the frames: {e}")))?;
                index::set(&tx, index::STALE, "1")?;
                tx.commit().map_err(db_error)
            },
        )?;
        scratch.clear()?;
        if stopped.is_some() {
            break;
        }
        let done = scanned + failed;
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
        "scanned": scanned,
        "failed": failed,
        "left": all - gone - scanned - failed,
        "zips_gone": gone,
    });
    if args.keep_sound {
        report["sounds_not_kept"] = json!(sounds_lost);
    }
    if left_out > 0 {
        report["videos_left_out"] = json!(left_out);
    }
    if let Some(why) = stopped {
        report["stopped"] = json!(why);
    }
    output::emit(json, "scan-report", report, |v| {
        println!(
            "{} scanned, {} failed, {} left",
            v["scanned"], v["failed"], v["left"]
        );
        if gone > 0 {
            println!(
                "{gone} skipped: their zip is gone or has changed; `tps index` reads it again"
            );
        }
    });
    Ok(outcome)
}

fn videos_under(db: &Connection, filter: &Filter) -> Result<i64, CliError> {
    db.query_row(
        &format!(
            "SELECT count(*) FROM items WHERE {} AND items.kind = 'video'",
            filter.sql
        ),
        params_from_iter(&filter.values),
        |r| r.get(0),
    )
    .map_err(db_error)
}

/// What a pass has to do.
pub struct Pending {
    /// Where to read the items of this run, at most `--limit`.
    pub wanted: Vec<Located>,
    /// How many were passed over: no zip is left to read them from.
    pub gone: usize,
    /// How many there are without the limit.
    pub all: usize,
}

/// The items under `condition`.
pub fn pending(
    db: &Connection,
    condition: &str,
    values: &[rusqlite::types::Value],
    pass: &PassArgs,
) -> Result<Pending, CliError> {
    let ids: Vec<String> = db
        .prepare(&format!(
            "SELECT items.id FROM items WHERE {condition}
             ORDER BY items.taken_utc, items.id"
        ))
        .and_then(|mut q| {
            q.query_map(params_from_iter(values), |r| r.get(0))?
                .collect()
        })
        .map_err(db_error)?;
    // Asked once for each zip, not for each photo.
    let mut there = std::collections::HashMap::new();
    let mut gone = 0;
    let mut wanted = Vec::new();
    let all = ids.len();
    for id in ids {
        if pass.limit > 0 && wanted.len() == pass.limit {
            break;
        }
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
    Ok(Pending { wanted, gone, all })
}

/// What a batch takes once it is unpacked.
pub fn unpacked(batch: &[Located]) -> u64 {
    batch.iter().map(|l| l.packed.size).sum()
}

/// Why the next batch, which needs so many bytes, must not be fetched, if so.
pub fn short_of_space(library: &Library, pass: &PassArgs, needs: u64) -> Option<String> {
    let free = free_bytes(&library.folder)?;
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

fn read(library: &Path, l: &Located, path: &Path, args: &ScanArgs) -> Result<Facts, Fault> {
    if names::kind(&l.name) == Some(Kind::Video) {
        return read_video(library, l, path, args);
    }
    let side = args.small;
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let camera = picture::camera(&bytes);
    let image = picture::open(path, &bytes, &camera)?;
    if side > 0 {
        let to = small_path(library, &l.item);
        let jpeg = picture::small(&image, side)?;
        write_whole(&to, &jpeg)
            .map_err(|e| Fault::Here(format!("cannot write {}: {e}", to.display())))?;
    }
    Ok(Facts {
        camera,
        size: Some((image.width(), image.height())),
        look: Some(picture::look(&image)),
        ..Facts::default()
    })
}

fn read_video(library: &Path, l: &Located, path: &Path, args: &ScanArgs) -> Result<Facts, Fault> {
    let folder = path.with_extension("frames");
    let facts = facts_of_video(library, l, path, &folder, args);
    // Now, and not with the batch: the pictures come on top of its size.
    let _ = fs::remove_dir_all(&folder);
    if facts.is_err() {
        let _ = fs::remove_dir_all(new_frames(library, &l.item));
    }
    facts
}

fn facts_of_video(
    library: &Path,
    l: &Located,
    path: &Path,
    folder: &Path,
    args: &ScanArgs,
) -> Result<Facts, Fault> {
    let probe = video::probe(path)?;
    let choice = Choice {
        every_s: args.frame_every,
        scene: args.scene_score,
        most: args.max_frames,
        // For how it looks, when no picture is kept.
        side: args.small.max(args.frame_size).max(256),
    };
    let frames = video::frames(path, folder, probe.duration_s, choice)?;
    let written = |to: PathBuf, bytes: Vec<u8>| {
        write_whole(&to, &bytes)
            .map_err(|e| Fault::Here(format!("cannot write {}: {e}", to.display())))
    };
    let new = new_frames(library, &l.item);
    // What a run that was killed left.
    if new.exists() {
        fs::remove_dir_all(&new)
            .map_err(|e| Fault::Here(format!("cannot empty {}: {e}", new.display())))?;
    }
    let mut look = None;
    let mut pictures = Vec::new();
    for f in &frames {
        // Reduced one by one: forty 4K frames would be a gigabyte.
        let mut image = f.open()?;
        look = look.or_else(|| Some(picture::look(&image)));
        if args.frame_size > 0 {
            let jpeg = picture::small(&image, args.frame_size)?;
            written(new.join(format!("{}.jpg", f.at_ms)), jpeg)?;
        }
        if args.small > 0 {
            if image.width().max(image.height()) > args.small {
                image = image.thumbnail(args.small, args.small);
            }
            pictures.push(image);
        }
    }
    if let Some(sheet) = video::sheet(&pictures, args.small) {
        let jpeg = picture::small(&sheet, args.small)?;
        written(small_path(library, &l.item), jpeg)?;
    }
    let mut sound_lost = None;
    if args.keep_sound && probe.audio_codec.is_some() {
        let made = path.with_extension("sound.m4a");
        match sound::keep(path, &made) {
            // Moved, so that a run that is killed leaves nothing beside it.
            Ok(()) => put(&made, &sound_path(library, &l.item))
                .map_err(|e| Fault::Here(format!("cannot keep its sound: {e}")))?,
            Err(why) => {
                let _ = fs::remove_file(&made);
                sound_lost = Some(why);
            }
        }
    }
    Ok(Facts {
        camera: probe.camera.clone(),
        size: Some((probe.width, probe.height)),
        look,
        video: Some(probe),
        sound_lost,
        frames: match args.frame_size {
            0 => Vec::new(),
            _ => frames.iter().map(|f| (f.at_ms, f.why)).collect(),
        },
    })
}

/// Move a file to a folder of the same disk that may not be there yet.
fn put(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to.parent().unwrap_or(Path::new(".")))?;
    fs::rename(from, to)
}

/// Write a file so that it is there whole or not at all.
pub fn write_whole(to: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let folder = to.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(folder)?;
    let part = to.with_extension("part");
    fs::write(&part, bytes)?;
    fs::rename(&part, to)
}

fn store(
    db: &Connection,
    item: &str,
    small: u32,
    result: Result<Facts, String>,
) -> Result<(), CliError> {
    let (f, error) = match result {
        Ok(f) => (f, None),
        Err(e) => (Facts::default(), Some(e)),
    };
    let video = f.video.unwrap_or_default();
    db.execute("DELETE FROM frames WHERE item = ?1", [item])
        .map_err(db_error)?;
    for (at_ms, why) in &f.frames {
        db.prepare_cached("INSERT OR IGNORE INTO frames VALUES(?1, ?2, ?3)")
            .and_then(|mut q| q.execute(params![item, at_ms, why]))
            .map_err(db_error)?;
    }
    db.prepare_cached(
        "INSERT OR REPLACE INTO facts(item, scanned_at, error, width, height, make, model,
         camera_time, camera_offset, lat, lon, look, duration_s, fps, video_codec, audio_codec,
         small)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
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
            video.duration_s,
            video.fps,
            video.video_codec,
            video.audio_codec,
            small,
        ])
    })
    .map(|_| ())
    .map_err(db_error)
}
