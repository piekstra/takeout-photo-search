//! `tps events`: runs of photos and videos close together in time and place.

use std::collections::BTreeMap;

use pk_cli_core::{output, CliError};
use rusqlite::params_from_iter;
use serde_json::{json, Value};

use crate::cli::EventsArgs;
use crate::filter::Filter;
use crate::library::{db_error, Library};
use crate::place::distance_km;
use crate::show;

/// How many of an event's places, people and albums are named.
const NAMED: usize = 5;

pub fn run(library: &Library, args: &EventsArgs, json: bool, quiet: bool) -> Result<(), CliError> {
    if !(args.gap > 0.0 && args.distance > 0.0) {
        return Err(CliError::Usage(
            "--gap and --distance must be more than 0".into(),
        ));
    }
    let db = &library.db;
    let filter = Filter::new(&args.filter)?;
    if !quiet {
        for note in &filter.notes {
            eprintln!("{note}");
        }
    }
    // Without a zone the local time stands in for the instant.
    let at = "coalesce(taken_utc, unixepoch(taken_local))";
    let sql = format!(
        "SELECT *, {at} AS at FROM items
         WHERE {at} IS NOT NULL AND time_source != 'name-day' AND {} ORDER BY at, id",
        filter.sql
    );
    let mut q = db.prepare(&sql).map_err(db_error)?;
    let rows = q
        .query_map(params_from_iter(&filter.values), |r| {
            Ok((r.get::<_, i64>("at")?, show::item(db, r)?))
        })
        .map_err(db_error)?;
    let mut events: Vec<Value> = Vec::new();
    let mut run: Vec<Value> = Vec::new();
    let mut last: Option<i64> = None;
    let mut last_position: Option<(f64, f64)> = None;
    for row in rows {
        let (at, item) = row.map_err(db_error)?;
        let position = item["lat"].as_f64().zip(item["lon"].as_f64());
        let paused = last.is_some_and(|l| (at - l) as f64 > args.gap * 3600.0);
        let moved = last_position
            .zip(position)
            .is_some_and(|(a, b)| distance_km(a, b) > args.distance);
        if paused || moved {
            finish(&mut events, std::mem::take(&mut run), args.min);
            last_position = None;
        }
        last = Some(at);
        last_position = position.or(last_position);
        run.push(item);
    }
    finish(&mut events, run, args.min);
    output::emit_list(
        json,
        "event",
        events,
        &[
            "start", "end", "photos", "videos", "places", "people", "albums",
        ],
    );
    Ok(())
}

fn finish(events: &mut Vec<Value>, run: Vec<Value>, min: usize) {
    if run.is_empty() || run.len() < min {
        return;
    }
    let count = |kind: &str| run.iter().filter(|i| i["kind"] == kind).count();
    let ids: Vec<&Value> = run.iter().map(|i| &i["id"]).collect();
    let mut event = json!({
        "start": run[0]["taken"],
        "end": run[run.len() - 1]["taken"],
        "photos": count("photo"),
        "videos": count("video"),
    });
    for (key, from) in [
        ("places", "place"),
        ("people", "people"),
        ("albums", "albums"),
    ] {
        let names = most_common(&run, from);
        if !names.is_empty() {
            event[key] = json!(names);
        }
    }
    event["ids"] = json!(ids);
    events.push(event);
}

/// The names under `key`, the most frequent first.
fn most_common(run: &[Value], key: &str) -> Vec<String> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for item in run {
        let names = match &item[key] {
            Value::Array(all) => all.iter().filter_map(Value::as_str).collect(),
            one => Vec::from_iter(one.as_str()),
        };
        for name in names {
            *counts.entry(name).or_default() += 1;
        }
    }
    let mut names: Vec<(&str, usize)> = counts.into_iter().collect();
    names.sort_by_key(|(name, n)| (std::cmp::Reverse(*n), *name));
    names
        .into_iter()
        .take(NAMED)
        .map(|(name, _)| name.to_string())
        .collect()
}
