//! `tps import`: descriptions, speech or sounds made elsewhere.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};

use pk_cli_core::{output, CliError};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::cli::ImportArgs;
use crate::library::{db_error, write, Library};
use crate::texts::{self, Pass, Piece};

type Found = (Pass, Vec<Piece>);

pub fn run(library: &Library, args: &ImportArgs, json: bool) -> Result<(), CliError> {
    let from: Box<dyn BufRead> = if args.file.as_os_str() == "-" {
        Box::new(io::stdin().lock())
    } else {
        let f = File::open(&args.file)
            .map_err(|e| CliError::NotFound(format!("cannot open {}: {e}", args.file.display())))?;
        Box::new(BufReader::new(f))
    };
    // All of an item's lines are stored together: they replace what was there.
    let mut found: BTreeMap<(String, &'static str), Found> = BTreeMap::new();
    let (mut lines, mut unknown) = (0, 0);
    for (i, line) in from.lines().enumerate() {
        let line = line.map_err(|e| CliError::Other(format!("reading line {}: {e}", i + 1)))?;
        if line.trim().is_empty() {
            continue;
        }
        lines += 1;
        let bad = |why: &str| CliError::Usage(format!("line {}: {why}", i + 1));
        let v: Value = serde_json::from_str(&line).map_err(|e| bad(&e.to_string()))?;
        let source = v["source"].as_str().unwrap_or_default();
        let pass = Pass::ALL
            .into_iter()
            .find(|p| p.source() == source)
            .ok_or_else(|| bad("\"source\" is seen, said or heard"))?;
        let text = v["text"].as_str().unwrap_or_default().trim();
        if text.is_empty() {
            return Err(bad("it has no \"text\""));
        }
        if v["id"].as_str().is_none()
            && (v["archive"].as_str().is_none() || v["path"].as_str().is_none())
        {
            return Err(bad("it needs an \"id\", or an \"archive\" and a \"path\""));
        }
        let Some(item) = item(&library.db, &v)? else {
            unknown += 1;
            continue;
        };
        let (_, pieces) = found
            .entry((item, pass.name()))
            .or_insert_with(|| (pass, Vec::new()));
        pieces.push(Piece {
            text: text.to_string(),
            start_s: v["start_s"].as_f64(),
            end_s: v["end_s"].as_f64(),
            score: v["score"].as_f64(),
            model: v["model"].as_str().map(str::to_string),
        });
    }
    let tx = write(&library.db)?;
    let items = found.len();
    let mut kept = 0;
    let mut replaced: BTreeMap<&str, i64> = Pass::ALL.map(|p| (p.source(), 0)).into();
    for ((item, _), (pass, pieces)) in found {
        let earlier: i64 = tx
            .prepare_cached("SELECT count(*) FROM texts WHERE item = ?1 AND source = ?2")
            .and_then(|mut q| q.query_row([&item, pass.source()], |r| r.get(0)))
            .map_err(db_error)?;
        if args.keep_existing && earlier > 0 {
            kept += 1;
            continue;
        }
        *replaced.entry(pass.source()).or_default() += earlier;
        if pass == Pass::Sounds {
            // The lines stand for all that is heard.
            texts::store(&tx, Pass::Species, &item, None, Ok(vec![]))?;
        }
        texts::store(&tx, pass, &item, None, Ok(pieces))?;
    }
    match args.dry_run {
        true => tx.rollback(),
        false => tx.commit(),
    }
    .map_err(db_error)?;
    output::emit(
        json,
        "import-report",
        json!({
            "lines": lines,
            "items": items - kept,
            "kept": kept,
            "replaced": replaced,
            "unknown": unknown,
            "dry_run": args.dry_run,
        }),
        |v| {
            println!(
                "{} lines; {} items take theirs, {kept} keep what they had; \
                 {} lines are for files not in the index",
                v["lines"], v["items"], v["unknown"]
            );
            for (source, n) in replaced.iter().filter(|(_, n)| **n > 0) {
                println!("{n} earlier texts of what is {source} are replaced");
            }
            if args.dry_run {
                println!("nothing is changed");
            }
        },
    );
    Ok(())
}

/// By `id`, or by `archive` and `path` in it.
fn item(db: &Connection, v: &Value) -> Result<Option<String>, CliError> {
    if let Some(id) = v["id"].as_str() {
        return db
            .prepare_cached("SELECT id FROM items WHERE id = ?1")
            .and_then(|mut q| q.query_row([id], |r| r.get(0)).optional())
            .map_err(db_error);
    }
    let (Some(archive), Some(path)) = (v["archive"].as_str(), v["path"].as_str()) else {
        return Ok(None);
    };
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    db.prepare_cached(
        "SELECT m.item FROM archives a JOIN members m ON m.archive = a.id
         WHERE m.folder = ?2 AND m.name = ?3 AND a.name = ?1",
    )
    .and_then(|mut q| {
        q.query_row([archive, folder, name], |r| r.get(0))
            .optional()
    })
    .map_err(db_error)
}
