//! `tps search`, `tps people` and `tps albums`.

use pk_cli_core::{output, CliError};
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Map, Value};

use crate::cli::SearchArgs;
use crate::filter::Filter;
use crate::library::{db_error, Library};
use crate::moments;
use crate::show;

/// The most places one phrase is reported at in one video.
const MATCHES: usize = 5;

pub fn run(library: &Library, args: &SearchArgs, json: bool, quiet: bool) -> Result<(), CliError> {
    let db = &library.db;
    let mut filter = Filter::new(&args.filter)?;
    if args.one_per_moment {
        filter.sql = one_per_moment(&mut filter);
        if !moments::are_grouped(db)? {
            filter
                .notes
                .push("photos are not grouped yet; run `tps moments` first".into());
        }
    }
    if !quiet {
        for note in &filter.notes {
            eprintln!("{note}");
        }
    }
    let total: i64 = db
        .query_row(
            &format!("SELECT count(*) FROM items WHERE {}", filter.sql),
            params_from_iter(&filter.values),
            |r| r.get(0),
        )
        .map_err(db_error)?;
    let direction = if args.newest { "DESC" } else { "ASC" };
    // Ids go to another program, which cannot tell that some are missing.
    let limit = match args.limit.unwrap_or(if args.ids { 0 } else { 50 }) {
        0 => -1,
        n => n as i64,
    };
    let sql = format!(
        "SELECT * FROM items WHERE {} ORDER BY taken_utc IS NULL AND taken_local IS NULL,
         coalesce(taken_utc, unixepoch(taken_local)) {direction}, id LIMIT {limit}",
        filter.sql
    );
    let mut q = db.prepare(&sql).map_err(db_error)?;
    let rows = q
        .query_map(params_from_iter(&filter.values), |r| show::item(db, r))
        .map_err(db_error)?;
    let mut items = Vec::new();
    for row in rows {
        let mut item = row.map_err(db_error)?;
        if args.ids {
            println!("{}", output::scalar(&item["id"]));
            continue;
        }
        let found = matches(db, &filter, &output::scalar(&item["id"]))?;
        if !found.is_empty() {
            item["matches"] = json!(found);
        }
        items.push(item);
    }
    if args.ids {
        return Ok(());
    }
    let shown = items.len();
    output::emit(
        json,
        "item-list",
        json!({"items": items, "total": total}),
        |v| {
            let rows: Vec<Value> = output::rows_of(v, "items").iter().map(row).collect();
            if !rows.is_empty() {
                output::table(&rows);
            }
        },
    );
    if !json && !quiet {
        match total {
            0 => eprintln!("nothing found"),
            n if n as usize > shown => eprintln!("{shown} of {n}; --limit shows more"),
            _ => {}
        }
    }
    Ok(())
}

/// Of each moment, the first photo that the filter itself finds: the group's
/// first may be one it does not.
fn one_per_moment(filter: &mut Filter) -> String {
    let twice: Vec<_> = filter
        .values
        .iter()
        .chain(&filter.values)
        .cloned()
        .collect();
    filter.values = twice;
    let sql = &filter.sql;
    format!(
        "({sql}) AND (items.id NOT IN (SELECT item FROM moments) OR items.id IN
         (SELECT id FROM (SELECT items.id, row_number() OVER (PARTITION BY moments.moment
          ORDER BY coalesce(items.taken_utc, unixepoch(items.taken_local)), items.id) AS nth
          FROM items JOIN moments ON moments.item = items.id WHERE {sql}) WHERE nth = 1))"
    )
}

/// Where the phrases were found, for those that say more than the item's own
/// fields do.
fn matches(db: &Connection, filter: &Filter, id: &str) -> Result<Vec<Value>, CliError> {
    let mut found: Vec<Value> = Vec::new();
    for term in &filter.terms {
        if matches!(term.source, Some("person" | "album")) {
            continue;
        }
        let (matching, mut values) = term.matching();
        values.push(id.to_string().into());
        let sql = format!(
            "SELECT texts.source, texts.text, texts.start_s, texts.end_s, texts.score {matching}
             AND texts.item = ? ORDER BY texts.start_s, texts.id LIMIT {MATCHES}"
        );
        let rows: Vec<Value> = db
            .prepare_cached(&sql)
            .and_then(|mut q| {
                q.query_map(params_from_iter(values), |r| {
                    let mut o = Map::new();
                    o.insert("source".into(), json!(r.get::<_, String>(0)?));
                    o.insert("text".into(), json!(r.get::<_, String>(1)?));
                    for (i, key) in [(2, "start"), (3, "end"), (4, "score")] {
                        if let Some(n) = r.get::<_, Option<f64>>(i)? {
                            o.insert(key.into(), json!(n));
                        }
                    }
                    Ok(Value::Object(o))
                })?
                .collect()
            })
            .map_err(db_error)?;
        for row in rows {
            if !found.contains(&row) {
                found.push(row);
            }
        }
    }
    Ok(found)
}

/// `754.2` seconds as `12:34`.
pub fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

/// One line of the table.
fn row(item: &Value) -> Value {
    let text = |key: &str| item[key].as_str().unwrap_or_default().to_string();
    let names = |key: &str| {
        let all = item[key].as_array().into_iter().flatten();
        all.filter_map(Value::as_str).collect::<Vec<_>>().join(", ")
    };
    let found = item["matches"].as_array().into_iter().flatten().map(|m| {
        let at = m["start"]
            .as_f64()
            .map(|s| format!(" at {}", clock(s)))
            .unwrap_or_default();
        format!(
            "{}{at}: {}",
            output::scalar(&m["source"]),
            short(&m["text"])
        )
    });
    json!({
        "id": text("id"),
        "kind": text("kind"),
        "taken": text("taken").get(..16).unwrap_or_default().replace('T', " "),
        "place": text("place"),
        "people": names("people"),
        "found": found.collect::<Vec<_>>().join("; "),
    })
}

fn short(text: &Value) -> String {
    let text = output::scalar(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.chars().count() <= 80 {
        return text;
    }
    text.chars().take(79).chain(['…']).collect()
}

#[derive(Debug, Clone, Copy)]
pub enum Label {
    Person,
    Album,
}

pub fn labels(library: &Library, label: Label, json: bool) -> Result<(), CliError> {
    let (record, table) = match label {
        Label::Person => ("person", "item_people"),
        Label::Album => ("album", "item_albums"),
    };
    let sql = format!("SELECT {record}, count(*) FROM {table} GROUP BY 1 ORDER BY 2 DESC, 1");
    let rows = library
        .db
        .prepare(&sql)
        .and_then(|mut q| {
            q.query_map([], |r| {
                Ok(json!({"name": r.get::<_, String>(0)?, "items": r.get::<_, i64>(1)?}))
            })?
            .collect::<Result<Vec<Value>, _>>()
        })
        .map_err(db_error)?;
    output::emit_list(json, record, rows, &["name", "items"]);
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn seconds_print_as_a_player_shows_them() {
        assert_eq!(super::clock(4.9), "0:04");
        assert_eq!(super::clock(754.2), "12:34");
        assert_eq!(super::clock(3_725.0), "1:02:05");
    }
}
