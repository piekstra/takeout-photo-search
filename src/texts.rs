//! What a pass found in an item: pieces of text, and that it was done.

use jiff::Timestamp;
use pk_cli_core::CliError;
use rusqlite::{params, Connection};

use crate::library::db_error;
use crate::models;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Piece {
    pub text: String,
    /// Where in a video, in seconds.
    pub start_s: Option<f64>,
    pub end_s: Option<f64>,
    pub score: Option<f64>,
    /// When it is not the pass's one model.
    pub model: Option<String>,
}

/// A pass, and the source its texts are under in a search.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pass {
    /// Where there is sound; it finds no text.
    Listen,
    Describe,
    Transcribe,
    Sounds,
    /// Animals by their calls: what is heard too, by a model of its own.
    Species,
}

impl Pass {
    /// Those that find text.
    pub const ALL: [Pass; 4] = [
        Pass::Describe,
        Pass::Transcribe,
        Pass::Sounds,
        Pass::Species,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Pass::Listen => "listen",
            Pass::Describe => "describe",
            Pass::Transcribe => "transcribe",
            Pass::Sounds => "sounds",
            Pass::Species => "species",
        }
    }

    pub fn source(self) -> &'static str {
        match self {
            Pass::Listen => "",
            Pass::Describe => "seen",
            Pass::Transcribe => "said",
            Pass::Sounds | Pass::Species => "heard",
        }
    }

    /// A condition on `texts`: which of its source are this pass's.
    fn own(self) -> String {
        let species = models::SPECIES.label;
        match self {
            Pass::Sounds => format!("model IS NOT '{species}'"),
            Pass::Species => format!("model IS '{species}'"),
            _ => "1".into(),
        }
    }

    /// Whether this pass has an item still to do.
    pub fn is_undone(
        self,
        db: &Connection,
        item: &str,
        retry_failed: bool,
    ) -> Result<bool, CliError> {
        let sql = format!(
            "SELECT {} FROM items WHERE id = ?1",
            self.undone(retry_failed)
        );
        db.prepare_cached(&sql)
            .and_then(|mut q| q.query_row([item], |r| r.get(0)))
            .map_err(db_error)
    }

    /// A condition on `items`: what this pass has still to do.
    pub fn undone(self, retry_failed: bool) -> String {
        let failed = if retry_failed {
            "AND done.error IS NULL"
        } else {
            ""
        };
        format!(
            "NOT EXISTS (SELECT 1 FROM done WHERE done.item = items.id
             AND done.pass = '{}' {failed})",
            self.name()
        )
    }
}

/// Replace what the pass said of an item. After a failure what an earlier run
/// found stays.
pub fn store(
    db: &Connection,
    pass: Pass,
    item: &str,
    model: Option<&str>,
    result: Result<Vec<Piece>, String>,
) -> Result<(), CliError> {
    let write = || -> rusqlite::Result<()> {
        if let Ok(pieces) = &result {
            let own = pass.own();
            db.prepare_cached(&format!(
                "DELETE FROM texts WHERE item = ?1 AND source = ?2 AND {own}"
            ))?
            .execute([item, pass.source()])?;
            for p in pieces {
                db.prepare_cached(
                    "INSERT INTO texts(item, source, text, start_s, end_s, model, score)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )?
                .execute(params![
                    item,
                    pass.source(),
                    p.text,
                    p.start_s,
                    p.end_s,
                    p.model.as_deref().or(model),
                    p.score
                ])?;
            }
        }
        Ok(())
    };
    write().map_err(db_error)?;
    mark(
        db,
        pass,
        item,
        model,
        result.as_ref().err().map(String::as_str),
    )
}

/// Note that a pass did an item, or why it could not.
pub fn mark(
    db: &Connection,
    pass: Pass,
    item: &str,
    model: Option<&str>,
    error: Option<&str>,
) -> Result<(), CliError> {
    db.prepare_cached("INSERT OR REPLACE INTO done VALUES(?1, ?2, ?3, ?4, ?5)")
        .and_then(|mut q| {
            q.execute(params![
                item,
                pass.name(),
                Timestamp::now().to_string(),
                model,
                error
            ])
        })
        .map(|_| ())
        .map_err(db_error)
}
