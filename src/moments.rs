//! `tps moments`: which photos are of the same moment.

use pk_cli_core::{output, CliError};
use rusqlite::{params, Connection};
use serde_json::json;

use crate::cli::MomentsArgs;
use crate::index;
use crate::library::{db_error, write, Library};

struct Shot {
    id: String,
    at: i64,
    look: u64,
}

/// The setting that holds how photos are grouped, `<seconds> <bits>`, once
/// they are.
const MOMENTS: &str = "moments";

pub fn run(library: &Library, args: &MomentsArgs, json: bool) -> Result<(), CliError> {
    if args.look_distance > 64 {
        return Err(CliError::Usage(
            "--look-distance is a number of bits, from 0 to 64".into(),
        ));
    }
    let db = &library.db;
    let tx = write(db)?;
    let how = format!("{} {}", args.seconds, args.look_distance);
    index::set(&tx, MOMENTS, &how)?;
    // When the items are rebuilt, that groups them too.
    if !index::is_stale(&tx)? {
        regroup(&tx)?;
    }
    tx.commit().map_err(db_error)?;
    index::resolve_if_stale(db)?;
    let (moments, photos): (i64, i64) = db
        .query_row(
            "SELECT count(DISTINCT moment), count(*) FROM moments",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(db_error)?;
    let compared = shots(db)?.len();
    output::emit(
        json,
        "moments-report",
        json!({"compared": compared, "moments": moments, "photos": photos}),
        |v| {
            println!(
                "{} of {} scanned photos are in {} groups of one moment",
                v["photos"], v["compared"], v["moments"]
            )
        },
    );
    Ok(())
}

/// Whether `tps moments` has said how to group.
pub fn are_grouped(db: &Connection) -> Result<bool, CliError> {
    Ok(index::setting(db, MOMENTS)?.is_some())
}

/// Group anew, in the transaction that changed the items or how to group.
pub fn regroup(db: &Connection) -> Result<(), CliError> {
    db.execute("DELETE FROM moments", []).map_err(db_error)?;
    let how = index::setting(db, MOMENTS)?;
    let how = how.as_deref().and_then(|h| h.split_once(' '));
    let Some((Ok(gap), Ok(distance))) = how.map(|(g, d)| (g.parse(), d.parse())) else {
        return Ok(());
    };
    let shots = shots(db)?;
    let groups = group(&shots, gap, distance);
    for (i, &first) in groups.iter().enumerate() {
        db.prepare_cached("INSERT INTO moments VALUES(?1, ?2)")
            .and_then(|mut q| q.execute(params![shots[i].id, shots[first].id]))
            .map_err(db_error)?;
    }
    // A photo alone is no group.
    db.execute(
        "DELETE FROM moments WHERE moment IN
         (SELECT moment FROM moments GROUP BY moment HAVING count(*) = 1)",
        [],
    )
    .map(|_| ())
    .map_err(db_error)
}

fn shots(db: &Connection) -> Result<Vec<Shot>, CliError> {
    db.prepare(
        "SELECT i.id, coalesce(i.taken_utc, unixepoch(i.taken_local)) AS at, f.look
         FROM items i JOIN facts f ON f.item = i.id
         WHERE f.look IS NOT NULL AND at IS NOT NULL AND i.time_source != 'name-day'
           AND i.kind = 'photo'
         ORDER BY at, i.id",
    )
    .and_then(|mut q| {
        q.query_map([], |r| {
            Ok(Shot {
                id: r.get(0)?,
                at: r.get(1)?,
                look: r.get::<_, i64>(2)? as u64,
            })
        })?
        .collect()
    })
    .map_err(db_error)
}

/// Thousands of photos can have one time, such as after an import that lost
/// theirs. Each is compared with this many before it at most.
const MOST_COMPARED: usize = 500;

/// For each shot, in order of time, the first of its group. A shot joins the
/// group of any shot within `seconds` before it that looks alike.
fn group(shots: &[Shot], seconds: i64, differ: u32) -> Vec<usize> {
    let mut first: Vec<usize> = (0..shots.len()).collect();
    fn root(first: &mut [usize], mut i: usize) -> usize {
        while first[i] != i {
            first[i] = first[first[i]];
            i = first[i];
        }
        i
    }
    let mut from = 0;
    for i in 0..shots.len() {
        while shots[i].at - shots[from].at > seconds {
            from += 1;
        }
        for j in from.max(i.saturating_sub(MOST_COMPARED))..i {
            if (shots[i].look ^ shots[j].look).count_ones() <= differ {
                let (a, b) = (root(&mut first, i), root(&mut first, j));
                first[a.max(b)] = a.min(b);
            }
        }
    }
    (0..shots.len()).map(|i| root(&mut first, i)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_needs_both_closeness_and_likeness() {
        let shots: Vec<Shot> = [
            (0, 0b0000),
            (3, 0b0001), // like the first
            (4, u64::MAX),
            (9, 0b0011),  // like the second
            (60, 0b0011), // the same, too late
        ]
        .into_iter()
        .map(|(at, look)| Shot {
            id: at.to_string(),
            at,
            look,
        })
        .collect();
        assert_eq!(group(&shots, 10, 1), [0, 0, 2, 0, 4]);
        assert_eq!(group(&shots, 10, 0), [0, 1, 2, 3, 4]);
        assert_eq!(group(&shots, 100, 1), [0, 0, 2, 0, 0]);
    }

    #[test]
    fn many_photos_of_one_time_are_not_all_compared() {
        let shot = |look| Shot {
            id: String::new(),
            at: 0,
            look,
        };
        let mut shots = vec![shot(0)];
        shots.extend((0..MOST_COMPARED).map(|_| shot(u64::MAX)));
        shots.push(shot(0));
        let groups = group(&shots, 10, 1);
        assert_eq!((groups[1], groups[MOST_COMPARED]), (1, 1));
        assert_eq!(groups[MOST_COMPARED + 1], MOST_COMPARED + 1);
    }
}
