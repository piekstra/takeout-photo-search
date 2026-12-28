//! What a pass found in an item: pieces of text, and that it was done.

use jiff::Timestamp;
use pk_cli_core::CliError;
use rusqlite::{params, Connection};

use crate::library::db_error;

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
}

impl Pass {
    /// Those that find text.
    pub const ALL: [Pass; 3] = [Pass::Describe, Pass::Transcribe, Pass::Sounds];

    pub fn name(self) -> &'static str {
        match self {
            Pass::Listen => "listen",
            Pass::Describe => "describe",
            Pass::Transcribe => "transcribe",
            Pass::Sounds => "sounds",
        }
    }

    pub fn source(self) -> &'static str {
        match self {
            Pass::Listen => "",
            Pass::Describe => "seen",
            Pass::Transcribe => "said",
            Pass::Sounds => "heard",
        }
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
            db.prepare_cached("DELETE FROM texts WHERE item = ?1 AND source = ?2")?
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
