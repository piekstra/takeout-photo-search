//! `tps describe`: what is seen, by a model command the user plugs in.

use std::path::Path;
use std::time::{Duration, Instant};

use pk_cli_core::{output, CliError};
use rusqlite::params_from_iter;
use serde_json::{json, Value};

use crate::cli::DescribeArgs;
use crate::filter::Filter;
use crate::library::{db_error, write, Library};
use crate::plug;
use crate::scan::{each_in_parallel, frame_path, small_path};
use crate::texts::{self, Pass, Piece};
use crate::Outcome;

/// Asks for what a search needs, and for nothing about who people are.
const PROMPT: &str = "Describe what is visible in two to four plain sentences: \
the setting, the people (how many, roughly how old, what they do), animals by species, \
objects, readable text. Say only what can be seen. Do not guess names, relations or places. \
Several images are frames of one video, in order.";

/// What a command gets on its standard input.
struct Task {
    id: String,
    request: Value,
}

pub fn run(
    library: &Library,
    args: &DescribeArgs,
    json: bool,
    quiet: bool,
) -> Result<Outcome, CliError> {
    let db = &library.db;
    let mut filter = Filter::new(&args.filter)?;
    if args.one_per_moment {
        filter.one_per_moment(db)?;
    }
    if !quiet {
        for note in &filter.notes {
            eprintln!("{note}");
        }
    }
    let prompt = match &args.prompt_file {
        Some(p) => std::fs::read_to_string(p)
            .map_err(|e| CliError::Usage(format!("cannot read {}: {e}", p.display())))?,
        None => PROMPT.to_string(),
    };
    let undone = match args.again {
        true => "1".to_string(),
        false => Pass::Describe.undone(args.retry_failed),
    };
    let rows: Vec<(String, String)> = db
        .prepare(&format!(
            "SELECT items.id, items.kind FROM items WHERE {} AND {undone}
             ORDER BY items.taken_utc, items.id",
            filter.sql
        ))
        .and_then(|mut q| {
            q.query_map(params_from_iter(&filter.values), |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect()
        })
        .map_err(db_error)?;
    // How many have no picture yet, and how many --limit leaves for later.
    let (mut without_picture, mut beyond) = (0, 0);
    let mut tasks = Vec::new();
    for (id, kind) in rows {
        let images = images(library, &id)?;
        if images.is_empty() {
            without_picture += 1;
        } else if args.limit == 0 || tasks.len() < args.limit {
            tasks.push(Task {
                request: json!({
                    "schema": "describe-request/v1",
                    "id": id,
                    "kind": kind,
                    "prompt": prompt.trim(),
                    "images": images,
                }),
                id,
            });
        } else {
            beyond += 1;
        }
    }
    if args.dry_run {
        output::emit(
            json,
            "describe-plan",
            json!({
                "items": tasks.len(),
                "without_picture": without_picture,
                "first": tasks.first().map(|t| &t.request),
            }),
            |v| {
                println!(
                    "{} to describe; {without_picture} need `tps scan` first",
                    v["items"]
                )
            },
        );
        return Ok(Outcome::Whole);
    }

    let total = tasks.len();
    let limit = Duration::from_secs(args.timeout);
    let store = |id: &str, result: Result<Vec<Piece>, String>| {
        let tx = write(db)?;
        texts::store(&tx, Pass::Describe, id, args.model.as_deref(), result)?;
        tx.commit().map_err(db_error)
    };
    let (mut described, mut failed) = (0, 0);
    // The failures since the last success. They may be the command's and not
    // the photos', so they are noted only when it works again.
    let mut in_a_row: Vec<(String, String)> = Vec::new();
    let mut told = Instant::now();
    let mut stopped = None;
    // In small groups, so that a stop loses little and a command that does
    // not work at all is not run for every photo.
    for group in tasks.chunks(usize::from(args.jobs)) {
        each_in_parallel(
            group,
            usize::from(args.jobs),
            |t| {
                let input = t.request.to_string();
                plug::run(&args.command, input.as_bytes(), limit).and_then(|out| answer(&out))
            },
            |t, result| match result {
                Ok(pieces) => {
                    described += 1;
                    store(&t.id, Ok(pieces))?;
                    for (id, e) in in_a_row.drain(..) {
                        failed += 1;
                        store(&id, Err(e))?;
                    }
                    Ok(())
                }
                Err(e) => {
                    if !quiet {
                        eprintln!("{}: {e}", t.id);
                    }
                    in_a_row.push((t.id.clone(), e));
                    Ok(())
                }
            },
        )?;
        if in_a_row.len() >= args.give_up as usize {
            let last = in_a_row.last().map_or("", |(_, e)| e);
            stopped = Some(format!(
                "{} failures in a row, the last: {last}. These items are tried again next time",
                in_a_row.len()
            ));
            in_a_row.clear();
            break;
        }
        let done = described + failed + in_a_row.len();
        if !quiet && (told.elapsed() > Duration::from_secs(5) || done == total) {
            eprintln!("described {done} of {total}");
            told = Instant::now();
        }
    }
    for (id, e) in in_a_row {
        failed += 1;
        store(&id, Err(e))?;
    }
    let mut report = json!({
        "described": described,
        "failed": failed,
        "left": total + beyond - described - failed,
        "without_picture": without_picture,
    });
    if let Some(why) = &stopped {
        report["stopped"] = json!(why);
    }
    output::emit(json, "describe-report", report, |v| {
        println!(
            "{} described, {} failed, {} left",
            v["described"], v["failed"], v["left"]
        );
        if failed > 0 {
            println!("--retry-failed tries the failed ones again");
        }
        if without_picture > 0 {
            println!("{without_picture} have no small copy yet; `tps scan` makes them");
        }
        if let Some(why) = v["stopped"].as_str() {
            println!("stopped: {why}");
        }
    });
    Ok(Outcome::of(failed + usize::from(stopped.is_some())))
}

/// A video's frames with their times; else the small copy.
fn images(library: &Library, id: &str) -> Result<Vec<Value>, CliError> {
    let picture = |path: &Path, at_s: Option<f64>| {
        let mut v = json!({"path": path.display().to_string()});
        if let Some(s) = at_s {
            v["at_s"] = json!(s);
        }
        path.is_file().then_some(v)
    };
    let frames: Vec<i64> = library
        .db
        .prepare_cached("SELECT at_ms FROM frames WHERE item = ?1 ORDER BY at_ms")
        .and_then(|mut q| q.query_map([id], |r| r.get(0))?.collect())
        .map_err(db_error)?;
    let frames: Vec<Value> = frames
        .into_iter()
        .filter_map(|at| {
            let path = frame_path(&library.folder, id, at);
            picture(&path, Some(at as f64 / 1000.0))
        })
        .collect();
    if !frames.is_empty() {
        return Ok(frames);
    }
    Ok(picture(&small_path(&library.folder, id), None)
        .into_iter()
        .collect())
}

/// Plain text, or JSON: `{"text": …, "scenes": [{"start_s", "end_s", "text"}]}`. A scene
/// may say `at_s` instead, as the frames in the request do.
fn answer(out: &[u8]) -> Result<Vec<Piece>, String> {
    let text = String::from_utf8_lossy(out);
    let text = text.trim();
    let parsed = serde_json::from_str::<Value>(text)
        .ok()
        .filter(Value::is_object);
    let Some(v) = parsed else {
        if text.is_empty() {
            return Err("it printed nothing".into());
        }
        return Ok(vec![Piece {
            text: text.to_string(),
            ..Piece::default()
        }]);
    };
    let piece = |v: &Value| {
        let text = v["text"].as_str()?.trim();
        (!text.is_empty()).then(|| Piece {
            text: text.to_string(),
            start_s: v["start_s"].as_f64().or(v["at_s"].as_f64()),
            end_s: v["end_s"].as_f64(),
            ..Piece::default()
        })
    };
    let pieces: Vec<Piece> = piece(&v)
        .into_iter()
        .chain(
            v["scenes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(piece),
        )
        .collect();
    match pieces.is_empty() {
        true => Err("its JSON has no \"text\" and no \"scenes\"".into()),
        false => Ok(pieces),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_text_or_json() {
        let texts = |s: &str| -> Vec<(String, Option<f64>)> {
            answer(s.as_bytes())
                .unwrap()
                .into_iter()
                .map(|p| (p.text, p.start_s))
                .collect()
        };
        assert_eq!(texts(" A boat.\n"), [("A boat.".to_string(), None)]);
        assert_eq!(
            texts(
                r#"{"text": "A trip.", "scenes": [{"at_s": 4, "text": "A quay."},
                 {"start_s": 9.5, "text": "A gull."}, {}]}"#
            ),
            [
                ("A trip.".to_string(), None),
                ("A quay.".to_string(), Some(4.0)),
                ("A gull.".to_string(), Some(9.5))
            ]
        );
        assert!(answer(b" \n").is_err());
        assert!(answer(b"{\"error\": \"no model\"}").is_err());
    }
}
