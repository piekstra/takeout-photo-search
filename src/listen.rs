//! `tps listen`: where videos have sound, what is said, what is heard; and
//! `tps audio`, which takes the sound out.

use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pk_cli_core::{output, CliError};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

use crate::cli::{AudioArgs, ListenArgs};
use crate::fetch::{batches, unpack_into, Aside, Scratch, Unread};
use crate::filter::Filter;
use crate::get::{locate, name_without_replacing, plain_name, Located};
use crate::kinds::{self, Ears, KINDS_RATE, SPECIES_RATE};
use crate::library::{db_error, write, Library};
use crate::models;
use crate::scan::{each_in_parallel, pending, short_of_space, sound_path, unpacked, Pending};
use crate::show;
use crate::sound::{self, Loud, Wav};
use crate::speech::{self, Speech};
use crate::texts::{self, Pass};
use crate::video;
use crate::Outcome;

const MOST_IN_BATCH: usize = 200;

/// What was found in one video before anything is transcribed.
struct Heard {
    loud: Vec<Loud>,
    /// For the models; none when there is nothing to hear.
    wav: Option<PathBuf>,
}

pub fn run(
    library: &Library,
    args: &ListenArgs,
    json: bool,
    quiet: bool,
) -> Result<Outcome, CliError> {
    let db = &library.db;
    if !video::can_read() {
        return Err(CliError::Other(
            "listening needs ffmpeg and ffprobe, which are not installed".into(),
        ));
    }
    for model in [&args.speech_model, &args.voice_model]
        .into_iter()
        .flatten()
    {
        if !model.is_file() {
            return Err(CliError::Usage(format!("there is no {}", model.display())));
        }
    }
    let speech = args.speech_model.as_deref().map(|model| Speech {
        model,
        voice_model: args.voice_model.as_deref(),
        language: &args.language,
        least: args.speech_score,
    });
    if speech.is_some() && !speech::can_run() {
        return Err(CliError::Other(format!(
            "speech needs {} from whisper.cpp, which is not installed",
            speech::PROGRAM
        )));
    }
    if args.filter.with_sound && !args.again {
        return Err(CliError::Usage(
            "where there is sound is known once a video is listened to: --with-sound works here \
             only with --again"
                .into(),
        ));
    }
    let mut ears = match args.kinds {
        false => None,
        true => {
            let kinds = models::KINDS.there(&library.folder)?;
            let species = match args.species {
                true => Some(models::SPECIES.there(&library.folder)?),
                false => None,
            };
            let scores = (args.kind_score as f32, args.species_score as f32);
            let ears = Ears::new(&kinds, species.as_deref(), scores, args.pass.jobs());
            Some(ears.map_err(CliError::Other)?)
        }
    };
    let models_wanted = speech.is_some() || ears.is_some();
    let filter = Filter::new(&args.filter)?;
    if !quiet {
        for note in &filter.notes {
            eprintln!("{note}");
        }
    }
    let asked: Vec<Pass> = [
        (Pass::Transcribe, speech.is_some()),
        (Pass::Sounds, args.kinds),
        (Pass::Species, args.species),
    ]
    .into_iter()
    .filter_map(|(pass, asked)| asked.then_some(pass))
    .collect();
    let undone = match args.again {
        true => "1".into(),
        false => [Pass::Listen]
            .iter()
            .chain(&asked)
            .map(|p| p.undone(args.retry_failed))
            .collect::<Vec<_>>()
            .join(" OR "),
    };
    // Of the passes asked for, those an item needs. What it has from another
    // run, or from an import, stays.
    let needed = |db: &Connection, item: &str| -> Result<Vec<Pass>, CliError> {
        let mut out = asked.clone();
        if !args.again {
            for p in &asked {
                if !p.is_undone(db, item, args.retry_failed)? {
                    out.retain(|o| o != p);
                }
            }
        }
        Ok(out)
    };
    let motion = if args.motion {
        ""
    } else {
        "AND items.motion_of IS NULL"
    };
    let Pending { wanted, gone, all } = pending(
        db,
        &format!(
            "{} AND items.kind = 'video' {motion} AND ({undone})",
            filter.sql
        ),
        &filter.values,
        &args.pass,
    )?;
    let scratch = Scratch::new(library)?;
    let total = wanted.len();
    let (mut done, mut with_sound, mut with_speech, mut with_named) = (0, 0, 0, 0);
    // A video can fail to be written down and to be named, and counts once.
    let mut failed: HashSet<String> = HashSet::new();
    let mut told = Instant::now();
    let mut stopped = None;
    let mut unread = Unread::default();
    let folder = library.folder.as_path();
    let is_kept = |l: &Located| sound_path(folder, &l.item).is_file();
    let (kept, others): (Vec<_>, Vec<_>) = wanted.into_iter().partition(is_kept);
    let from_zips = |wanted: Vec<Located>| {
        let batches = batches(wanted, args.pass.scratch_bytes(), MOST_IN_BATCH);
        batches.into_iter().map(|b| (false, unpacked(&b), b))
    };
    let mut sizes = Vec::new();
    for l in &kept {
        sizes.push(size_as_sound(db, folder, l)?);
    }
    // Each with whether it is of kept sound, and the bytes it needs.
    let mut queue: VecDeque<(bool, u64, Vec<Located>)> =
        in_groups(kept, &sizes, args.pass.scratch_bytes(), MOST_IN_BATCH)
            .into_iter()
            .map(|(needs, b)| (true, needs, b))
            .chain(from_zips(others))
            .collect();
    while let Some((kept, needs, batch)) = queue.pop_front() {
        if !kept && unread.skips(&batch) {
            continue;
        }
        if let Some(why) = short_of_space(library, &args.pass, needs) {
            stopped = Some(why);
            break;
        }
        let fetched = if kept {
            let paths: Vec<_> = batch.iter().map(|l| sound_path(folder, &l.item)).collect();
            scratch.take(&paths)
        } else {
            scratch.fetch(&batch)
        };
        unread.note(&batch, &fetched);
        let work: Vec<_> = batch.iter().zip(&fetched.files).collect();
        let mut to_hear: Vec<ToHear> = Vec::new();
        // Kept sound that is damaged: the video still has it.
        let mut again: Vec<Located> = Vec::new();
        each_in_parallel(
            &work,
            args.pass.jobs(),
            |(_, path)| {
                let path = path.as_ref().map_err(Clone::clone)?;
                hear(path, args.floor, models_wanted)
            },
            |(l, path), result| {
                if kept && result.is_err() {
                    again.push((*l).clone());
                    return Ok(());
                }
                let tx = write(db)?;
                let needed = needed(&tx, &l.item)?;
                match result {
                    Ok(heard) => {
                        with_sound += usize::from(!heard.loud.is_empty());
                        store_loud(&tx, &l.item, &heard.loud)?;
                        texts::mark(&tx, Pass::Listen, &l.item, None, None)?;
                        if let (Some(wav), Ok(video)) = (heard.wav, path) {
                            to_hear.push(ToHear {
                                item: l.item.clone(),
                                video: video.clone(),
                                wav,
                                loud: heard.loud,
                                needed,
                            });
                        } else {
                            for pass in needed {
                                texts::store(&tx, pass, &l.item, None, Ok(vec![]))?;
                            }
                        }
                    }
                    Err(e) => {
                        failed.insert(l.item.clone());
                        if !quiet {
                            eprintln!("{}: {e}", l.item);
                        }
                        texts::mark(&tx, Pass::Listen, &l.item, None, Some(&e))?;
                        // Or it would be tried in every run for its speech and kinds.
                        for pass in needed {
                            texts::mark(&tx, pass, &l.item, None, Some(&e))?;
                        }
                    }
                }
                tx.commit().map_err(db_error)
            },
        )?;
        // Those that a program that does not work leaves to be done.
        let mut waiting = 0;
        if let Some(speech) = &speech {
            let to_transcribe: Vec<&ToHear> = to_hear
                .iter()
                .filter(|h| h.needed.contains(&Pass::Transcribe))
                .collect();
            waiting = to_transcribe.len();
            let model = file_name(speech.model);
            for group in to_transcribe.chunks(speech::GROUP) {
                let files: Vec<PathBuf> = group.iter().map(|h| h.wav.clone()).collect();
                let said = match speech::transcribe(&files, speech) {
                    Ok(said) => said,
                    // Not the videos' fault: they stay to be transcribed.
                    Err(why) => {
                        stopped = Some(why);
                        break;
                    }
                };
                waiting -= group.len();
                let tx = write(db)?;
                for (ToHear { item, loud, .. }, mut result) in group.iter().zip(said) {
                    for p in result.iter_mut().flatten() {
                        if let (Some(start), Some(end)) = (p.start_s, p.end_s) {
                            p.start_s = Some(sound::heard_from(loud, start, end));
                        }
                    }
                    match &result {
                        Ok(p) => with_speech += usize::from(!p.is_empty()),
                        Err(e) => {
                            failed.insert(item.clone());
                            if !quiet {
                                eprintln!("{item}: {e}");
                            }
                        }
                    }
                    texts::store(&tx, Pass::Transcribe, item, Some(&model), result)?;
                }
                tx.commit().map_err(db_error)?;
            }
        }
        if let Some(ears) = &mut ears {
            for h in &to_hear {
                let species = h.needed.contains(&Pass::Species);
                if !species && !h.needed.contains(&Pass::Sounds) {
                    continue;
                }
                let (kinds, species) = match named_in(h, ears, species) {
                    Ok(heard) => (Ok(heard.kinds), heard.species),
                    Err(e) => (Err(e.clone()), Err(e)),
                };
                let mut named = false;
                let tx = write(db)?;
                for (pass, result) in [(Pass::Sounds, kinds), (Pass::Species, species)] {
                    if !h.needed.contains(&pass) {
                        continue;
                    }
                    match &result {
                        Ok(p) => named |= !p.is_empty(),
                        Err(e) => {
                            if failed.insert(h.item.clone()) && !quiet {
                                eprintln!("{}: {e}", h.item);
                            }
                        }
                    }
                    texts::store(&tx, pass, &h.item, None, result)?;
                }
                tx.commit().map_err(db_error)?;
                with_named += usize::from(named);
            }
        }
        scratch.clear()?;
        done += work.len() - waiting - again.len();
        queue.extend(from_zips(again));
        if stopped.is_some() {
            break;
        }
        if !quiet && (told.elapsed() > Duration::from_secs(5) || done == total) {
            eprintln!("listened to {done} of {total}");
            told = Instant::now();
        }
    }
    stopped = stopped.or(unread.why);
    let failed = failed.len();
    let outcome = Outcome::of(failed + usize::from(stopped.is_some()));
    let mut report = json!({
        "listened": done,
        "with_sound": with_sound,
        "failed": failed,
        "left": all - gone - done,
        "zips_gone": gone,
    });
    if speech.is_some() {
        report["with_speech"] = json!(with_speech);
    }
    if ears.is_some() {
        report["with_named_sound"] = json!(with_named);
    }
    if let Some(why) = stopped {
        report["stopped"] = json!(why);
    }
    output::emit(json, "listen-report", report, |v| {
        print!("{done} videos, {with_sound} with sound");
        if speech.is_some() {
            print!(", {with_speech} with speech");
        }
        if ears.is_some() {
            print!(", {with_named} with a sound it can name");
        }
        println!("; {failed} failed, {} left", v["left"]);
        if let Some(why) = v["stopped"].as_str() {
            println!("stopped: {why}");
        }
    });
    Ok(outcome)
}

/// What kept sound takes while it is listened to: its copy, and the wav made of
/// it, which is much larger.
fn size_as_sound(db: &Connection, library: &Path, l: &Located) -> Result<u64, CliError> {
    let copy = std::fs::metadata(sound_path(library, &l.item)).map_or(0, |m| m.len());
    let length_s: Option<f64> = db
        .prepare_cached("SELECT duration_s FROM facts WHERE item = ?1")
        .and_then(|mut q| q.query_row([&l.item], |r| r.get(0)).optional())
        .map_err(db_error)?
        .flatten();
    let wav = length_s.map_or(l.packed.size, |s| {
        (s * f64::from(speech::RATE) * 2.0) as u64
    });
    Ok(copy + wav)
}

/// In groups of at most `limit` bytes and `most` elements, each with its size.
/// One that is larger is a group of its own.
fn in_groups<T>(all: Vec<T>, sizes: &[u64], limit: u64, most: usize) -> Vec<(u64, Vec<T>)> {
    let mut out: Vec<(u64, Vec<T>)> = Vec::new();
    for (one, size) in all.into_iter().zip(sizes) {
        match out.last_mut() {
            Some((held, group)) if *held + size <= limit && group.len() < most => {
                *held += size;
                group.push(one);
            }
            _ => out.push((*size, vec![one])),
        }
    }
    out
}

/// A video with something to hear, for the models.
struct ToHear {
    item: String,
    video: PathBuf,
    wav: PathBuf,
    loud: Vec<Loud>,
    needed: Vec<Pass>,
}

fn named_in(h: &ToHear, ears: &mut Ears, species: bool) -> Result<kinds::Heard, String> {
    // whisper and this model want the same rate.
    const { assert!(speech::RATE == KINDS_RATE) };
    let finer = h.wav.with_extension("finer.wav");
    let mut wav = Wav::open(&h.wav, KINDS_RATE)?;
    // Only the parts it asks for: all of a long video would take much disk.
    ears.listen(&mut wav, &h.loud, species, |start_s, length_s| {
        sound::wav(&h.video, &finer, SPECIES_RATE, Some((start_s, length_s)))?;
        Wav::open(&finer, SPECIES_RATE)?.part(0.0, length_s)
    })
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn hear(path: &Path, floor: f64, keep: bool) -> Result<Heard, String> {
    let nothing = Heard {
        loud: Vec::new(),
        wav: None,
    };
    if sound::codec(path)?.is_none() {
        return Ok(nothing);
    }
    let wav = path.with_extension("wav");
    sound::wav(path, &wav, speech::RATE, None)?;
    let mut sound = Wav::open(&wav, speech::RATE)?;
    let mut read = 0;
    let samples = sound.samples()?.inspect(|_| read += 1);
    let loud = sound::loud(samples, speech::RATE, floor);
    if read < sound.count() {
        return Err("its sound could not be read to the end".into());
    }
    if loud.is_empty() || !keep {
        let _ = std::fs::remove_file(&wav);
        return Ok(Heard { loud, wav: None });
    }
    Ok(Heard {
        loud,
        wav: Some(wav),
    })
}

fn store_loud(db: &Connection, item: &str, loud: &[Loud]) -> Result<(), CliError> {
    let write = || -> rusqlite::Result<()> {
        db.prepare_cached("DELETE FROM loud WHERE item = ?1")?
            .execute([item])?;
        for l in loud {
            db.prepare_cached("INSERT INTO loud VALUES(?1, ?2, ?3, ?4)")?
                .execute(params![item, l.start_s, l.end_s, l.peak_db])?;
        }
        Ok(())
    };
    write().map_err(db_error)
}

/// `tps audio`: one video's sound, whole or a part of it.
pub fn audio(library: &Library, args: &AudioArgs, json: bool) -> Result<(), CliError> {
    let time = |t: &Option<String>| {
        t.as_deref()
            .map(|t| {
                sound::seconds(t).ok_or_else(|| {
                    CliError::Usage(format!(
                        "`{}` is not a time; write 1:20 or 80.5",
                        t.escape_debug()
                    ))
                })
            })
            .transpose()
    };
    let range = (time(&args.from)?, time(&args.to)?);
    if range.1.is_some_and(|to| to <= range.0.unwrap_or(0.0)) {
        return Err(CliError::Usage("--to is not after --from".into()));
    }
    let v = show::find(&library.db, &args.id)?;
    let id = output::scalar(&v["id"]);
    // A live or motion photo stands for its video.
    let id = match v["kind"].as_str() {
        Some("photo") => library
            .db
            .query_row("SELECT id FROM items WHERE motion_of = ?1", [&id], |r| {
                r.get::<_, String>(0)
            })
            .map_err(|_| CliError::Usage(format!("{id} is a photo, without a video")))?,
        _ => id,
    };
    let copies = locate(&library.db, &id)?;
    let from = copies
        .iter()
        .find(|c| c.archive.is_there())
        .ok_or_else(|| CliError::NotFound(format!("the zip of {id} is not there any more")))?;

    let failed = |e: String| CliError::Other(format!("{id}: {e}"));
    let stem = crate::names::split(plain_name(from)).0;
    let part = match (&args.from, &args.to) {
        (None, None) => String::new(),
        (a, b) => {
            let dots = |t: &Option<String>| t.as_deref().unwrap_or("").replace(':', ".");
            format!(" {}-{}", dots(a), dots(b))
        }
    };
    let folder = &args.output;
    std::fs::create_dir_all(folder)
        .map_err(|e| failed(format!("cannot make {}: {e}", folder.display())))?;
    let extension = args.format.extension();
    let temporary = Aside::new(library, from.packed.size)?;
    let mut fetched = unpack_into(temporary.path(), std::slice::from_ref(from));
    if let Some(e) = fetched.stopped {
        return Err(e);
    }
    let video = fetched.files.remove(0).map_err(failed)?;
    let codec = video::probe(&video).map_err(failed)?.audio_codec;
    if codec.is_none() {
        return Err(CliError::NotFound(format!("{id} has no sound")));
    }
    let made = temporary.path().join(format!("sound.{extension}"));
    sound::extract(&video, &made, range, codec.as_deref()).map_err(failed)?;
    // As `get` does: a file that is there stays, and another of the same name
    // gets the id in its own.
    let mut to = folder.join(format!("{stem}{part}.{extension}"));
    if to.exists() && !same(&made, &to).map_err(|e| failed(e.to_string()))? {
        to = folder.join(format!("{stem}{part} {id}.{extension}"));
    }
    let new = !to.exists();
    if new {
        let beside = folder.join(format!(".{id}.{}.part", std::process::id()));
        std::fs::copy(&made, &beside)
            .and_then(|_| name_without_replacing(&beside, &to))
            .map_err(|e| {
                let _ = std::fs::remove_file(&beside);
                failed(format!("cannot write {}: {e}", to.display()))
            })?;
    } else if !same(&made, &to).map_err(|e| failed(e.to_string()))? {
        return Err(failed(format!("{} is something else", to.display())));
    }
    let bytes = std::fs::metadata(&to).map_or(0, |m| m.len());
    output::emit(
        json,
        "audio-file",
        json!({"id": id, "path": to.display().to_string(), "bytes": bytes, "new": new}),
        |v| println!("{}", output::scalar(&v["path"])),
    );
    Ok(())
}

fn same(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut x, mut y) = (vec![0; 1 << 16], vec![0; 1 << 16]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(true);
        }
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}

/// The stretches of sound of one video, for `tps show`.
pub fn loud_of(db: &Connection, item: &str) -> Result<Vec<serde_json::Value>, CliError> {
    db.prepare_cached("SELECT start_s, end_s, peak_db FROM loud WHERE item = ?1 ORDER BY 1")
        .and_then(|mut q| {
            q.query_map([item], |r| {
                Ok(json!({
                    "start_s": r.get::<_, f64>(0)?,
                    "end_s": r.get::<_, f64>(1)?,
                    "peak_db": r.get::<_, f64>(2)?,
                }))
            })?
            .collect()
        })
        .map_err(db_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_stay_under_both_limits() {
        let of = |limit, most| in_groups(vec!["a", "b", "c", "d"], &[4, 5, 20, 1], limit, most);
        let (ab, c, d) = ((9, vec!["a", "b"]), (20, vec!["c"]), (1, vec!["d"]));
        assert_eq!(of(10, 9), [ab, c.clone(), d.clone()]);
        assert_eq!(of(10, 1), [(4, vec!["a"]), (5, vec!["b"]), c, d]);
    }
}
