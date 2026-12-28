//! From the filters on the command line to a condition on `items`.

use jiff::civil::Date;
use jiff::ToSpan;
use pk_cli_core::CliError;
use rusqlite::types::Value as Sql;
use rusqlite::Connection;

use crate::cli::{FilterArgs, KindArg};
use crate::moments;
use crate::place::{gazetteer, Meant};

/// A phrase to be found, and in which source; None for any.
#[derive(Debug, Clone, PartialEq)]
pub struct Term {
    pub phrase: String,
    pub source: Option<&'static str>,
}

#[derive(Debug, Default)]
pub struct Filter {
    /// Goes after WHERE.
    pub sql: String,
    pub values: Vec<Sql>,
    pub terms: Vec<Term>,
    /// What the user should know about how a filter was read.
    pub notes: Vec<String>,
}

/// The day an item was taken: local, or in UTC when nothing says where.
pub const DAY: &str =
    "coalesce(substr(items.taken_local, 1, 10), date(items.taken_utc, 'unixepoch'))";

impl Filter {
    pub fn new(args: &FilterArgs) -> Result<Self, CliError> {
        let mut f = Filter {
            sql: "1".into(),
            ..Filter::default()
        };
        if !args.trashed {
            f.and("NOT items.trashed", []);
        }
        if args.favorite {
            f.and("items.favorite", []);
        }
        if let Some(kind) = args.kind {
            let kind = match kind {
                KindArg::Photo => "photo",
                KindArg::Video => "video",
            };
            f.and("items.kind = ?", [kind.to_string().into()]);
        }
        for (length, compare) in [(args.longer, ">="), (args.shorter, "<=")] {
            if let Some(s) = length {
                f.and(
                    &format!("items.id IN (SELECT item FROM facts WHERE duration_s {compare} ?)"),
                    [s.into()],
                );
            }
        }
        if args.with_sound {
            f.and("items.id IN (SELECT item FROM loud)", []);
        }
        let from = args.from.as_deref().map(days).transpose()?;
        let to = args.to.as_deref().map(days).transpose()?;
        if let (Some((first, _)), Some((_, last))) = (from, to) {
            if first > last {
                return Err(CliError::Usage("--from is after --to".into()));
            }
        }
        if let Some((first, _)) = from {
            f.and(&format!("{DAY} >= ?"), [first.to_string().into()]);
        }
        if let Some((_, last)) = to {
            f.and(&format!("{DAY} <= ?"), [last.to_string().into()]);
        }
        if !(args.within > 0.0 && args.within.is_finite()) {
            return Err(CliError::Usage("--within must be more than 0 km".into()));
        }
        if let Some(near) = &args.near {
            let (lat, lon) = position(near)?;
            f.and(
                "km(items.lat, items.lon, ?, ?) <= ?",
                [lat.into(), lon.into(), args.within.into()],
            );
        }
        f.places(&args.place, args.within)?;
        let sources = [
            (&args.words, None),
            (&args.person, Some("person")),
            (&args.album, Some("album")),
            (&args.seen, Some("seen")),
            (&args.said, Some("said")),
            (&args.heard, Some("heard")),
        ];
        for (phrases, source) in sources {
            for phrase in phrases {
                f.term(phrase, source)?;
            }
        }
        Ok(f)
    }

    /// Of each moment, the first photo that the filter itself finds: the
    /// group's first may be one it does not.
    pub fn one_per_moment(&mut self, db: &Connection) -> Result<(), CliError> {
        if !moments::are_grouped(db)? {
            self.notes
                .push("photos are not grouped yet; run `tps moments` first".into());
        }
        self.values.extend(self.values.clone());
        let sql = &self.sql;
        self.sql = format!(
            "({sql}) AND (items.id NOT IN (SELECT item FROM moments) OR items.id IN
             (SELECT id FROM (SELECT items.id, row_number() OVER (PARTITION BY moments.moment
              ORDER BY coalesce(items.taken_utc, unixepoch(items.taken_local)), items.id) AS nth
              FROM items JOIN moments ON moments.item = items.id WHERE {sql}) WHERE nth = 1))"
        );
        Ok(())
    }

    fn and<const N: usize>(&mut self, condition: &str, values: [Sql; N]) {
        self.sql.push_str(" AND (");
        self.sql.push_str(condition);
        self.sql.push(')');
        self.values.extend(values);
    }

    fn term(&mut self, phrase: &str, source: Option<&'static str>) -> Result<(), CliError> {
        if !phrase.chars().any(char::is_alphanumeric) {
            return Err(CliError::Usage(format!(
                "`{}` has no word to search for",
                phrase.escape_debug()
            )));
        }
        let term = Term {
            phrase: phrase.to_string(),
            source,
        };
        let (matching, values) = term.matching();
        self.sql
            .push_str(&format!(" AND items.id IN (SELECT texts.item {matching})"));
        self.values.extend(values);
        self.terms.push(term);
        Ok(())
    }

    fn places(&mut self, names: &[String], within: f64) -> Result<(), CliError> {
        let mut any = Vec::new();
        for name in names {
            let meant = gazetteer().look_up(name).ok_or_else(|| {
                let like = gazetteer().like(name);
                let e = CliError::NotFound(format!("no place called `{}`", name.escape_debug()));
                if like.is_empty() {
                    e.with_remedy("use --near LAT,LON for a place that is not a town")
                } else {
                    e.with_remedy(format!("did you mean {}?", like.join(", ")))
                }
            })?;
            match meant {
                Meant::Country { country_code } => {
                    any.push("items.country_code = ?".to_string());
                    self.values.push(country_code.into());
                }
                Meant::Region { country_code, name } => {
                    any.push("items.country_code = ? AND items.region = ?".to_string());
                    self.values.extend([country_code.into(), name.into()]);
                }
                Meant::Towns(at) => {
                    if at.len() > 1 {
                        self.notes.push(format!(
                            "{} towns are called {name}; searching near all of them. Add a \
                             region or country, as in `{name}, <REGION>`, for one",
                            at.len()
                        ));
                    }
                    for (lat, lon) in at {
                        any.push("km(items.lat, items.lon, ?, ?) <= ?".to_string());
                        self.values.extend([lat.into(), lon.into(), within.into()]);
                    }
                }
            }
        }
        if !any.is_empty() {
            self.sql.push_str(&format!(" AND ({})", any.join(" OR ")));
        }
        Ok(())
    }
}

impl Term {
    /// `FROM … WHERE …` over `texts` for the texts this is found in.
    pub fn matching(&self) -> (String, Vec<Sql>) {
        let mut sql = "FROM texts_fts JOIN texts ON texts.id = texts_fts.rowid \
                       WHERE texts_fts MATCH ?"
            .to_string();
        // Quoted, so that nothing in it is read as search syntax.
        let (phrase, start) = match self.phrase.strip_suffix('*') {
            Some(p) => (p, "*"),
            None => (self.phrase.as_str(), ""),
        };
        let mut values = vec![Sql::from(format!(
            "\"{}\"{start}",
            phrase.replace('"', "\"\"")
        ))];
        if let Some(source) = self.source {
            sql.push_str(" AND texts.source = ?");
            values.push(source.to_string().into());
        }
        (sql, values)
    }
}

/// The first and last day of `2021`, `2021-07` or `2021-07-10`.
fn days(typed: &str) -> Result<(Date, Date), CliError> {
    let bad = || {
        CliError::Usage(format!(
            "`{}` is not a date; write 2021, 2021-07 or 2021-07-10",
            typed.escape_debug()
        ))
    };
    let number = |s: &str, len: usize| -> Option<i16> {
        (s.len() == len && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    let parts: Vec<&str> = typed.split('-').collect();
    let read = || -> Option<(Date, Date)> {
        let year = number(parts.first()?, 4)?;
        let part = |i: usize| match parts.get(i) {
            Some(p) => number(p, 2).map(|n| Some(n as i8)),
            None => Some(None),
        };
        let (month, day) = (part(1)?, part(2)?);
        let first = Date::new(year, month.unwrap_or(1), day.unwrap_or(1)).ok()?;
        let last = match (month, day) {
            (_, Some(_)) => first,
            (Some(_), None) => first.last_of_month(),
            (None, _) => first
                .checked_add(1.year())
                .and_then(|d| d.checked_sub(1.day()))
                .ok()?,
        };
        (parts.len() <= 3).then_some((first, last))
    };
    read().ok_or_else(bad)
}

fn position(typed: &str) -> Result<(f64, f64), CliError> {
    typed
        .split_once(',')
        .and_then(|(lat, lon)| Some((lat.trim().parse().ok()?, lon.trim().parse().ok()?)))
        .filter(|(lat, lon): &(f64, f64)| lat.abs() <= 90.0 && lon.abs() <= 180.0)
        .ok_or_else(|| {
            CliError::Usage(format!(
                "`{}` is not a position; write LAT,LON in degrees, such as 64.13,-21.89",
                typed.escape_debug()
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_stand_for_their_first_and_last_day() {
        let d = |s: &str| days(s).map(|(a, b)| format!("{a} {b}")).ok();
        assert_eq!(d("2021").as_deref(), Some("2021-01-01 2021-12-31"));
        assert_eq!(d("2024-02").as_deref(), Some("2024-02-01 2024-02-29"));
        assert_eq!(d("2021-07-10").as_deref(), Some("2021-07-10 2021-07-10"));
        for bad in [
            "21",
            "2021-7",
            "2021-13",
            "2021-02-30",
            "2021-01-01-01",
            "x",
            "",
        ] {
            assert_eq!(d(bad), None, "{bad}");
        }
    }
}
