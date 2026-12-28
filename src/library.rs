//! The library folder: the index and what later passes keep beside it.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pk_cli_core::CliError;
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

use crate::fetch;
use crate::index;
use crate::place::distance_km;

/// The tables, in steps: an index has had as many as its `user_version` says,
/// and opening it applies the rest. A released step is never edited. A step
/// may drop and remake what `index::resolve` derives, and then sets `stale`;
/// to everything else it only adds.
const STEPS: &[&str] = &[
    include_str!("schema/1-index.sql"),
    include_str!("schema/2-search.sql"),
    include_str!("schema/3-scan.sql"),
    include_str!("schema/4-moments.sql"),
    include_str!("schema/5-video.sql"),
    include_str!("schema/6-describe.sql"),
    include_str!("schema/7-audio.sql"),
    include_str!("schema/8-mirror.sql"),
];
/// The index's file in the library folder.
pub const INDEX: &str = "index.sqlite";
/// Rebuilding the items of a large library keeps others waiting this long.
const PATIENCE: Duration = Duration::from_secs(300);

pub struct Library {
    pub db: Connection,
    pub folder: PathBuf,
}

/// An error of the index itself.
pub fn db_error(e: rusqlite::Error) -> CliError {
    CliError::Other(format!("the index: {e}"))
}

/// Where a library is, and whether opening it may say something.
pub struct Folder {
    pub path: PathBuf,
    pub quiet: bool,
}

/// `--library`, else the user's data folder.
pub fn folder(chosen: Option<&Path>, quiet: bool) -> Result<Folder, CliError> {
    if let Some(p) = chosen {
        return Ok(Folder {
            path: p.to_path_buf(),
            quiet,
        });
    }
    let from = |var: &str| std::env::var_os(var).filter(|v| !v.is_empty());
    let data = from("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| from("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .ok_or_else(|| CliError::Usage("HOME is not set; name a folder with --library".into()))?;
    Ok(Folder {
        path: data.join("takeout-photo-search"),
        quiet,
    })
}

impl Library {
    /// Open the index to change it, making the folder and the index if they
    /// are not there.
    pub fn create(at: &Folder) -> Result<Self, CliError> {
        let folder = at.path.as_path();
        let failed =
            |e: std::io::Error| CliError::Other(format!("cannot make {}: {e}", folder.display()));
        if !folder.exists() {
            fs::create_dir_all(folder).map_err(failed)?;
            private(folder).map_err(failed)?;
        }
        only_for_the_owner();
        let path = folder.join(INDEX);
        // SQLite gives the files beside it the same mode.
        private_file(&path).map_err(failed)?;
        let db = Connection::open(path).map_err(db_error)?;
        db.busy_timeout(PATIENCE).map_err(db_error)?;
        db.pragma_update(None, "journal_mode", "WAL")
            .map_err(db_error)?;
        // With a write-ahead log this can lose the last steps in a power cut,
        // never damage the index; the next run repeats them.
        db.pragma_update(None, "synchronous", "NORMAL")
            .map_err(db_error)?;
        db.pragma_update(None, "foreign_keys", true)
            .map_err(db_error)?;
        Self::brought_up_to_date(db, at)
    }

    /// Open an index that is there, to change it.
    pub fn open_to_change(at: &Folder) -> Result<Self, CliError> {
        // `open` says it well when there is none.
        Self::open(at)?;
        Self::create(at)
    }

    /// Open an index that is there, to read it.
    pub fn open(at: &Folder) -> Result<Self, CliError> {
        let folder = at.path.as_path();
        let path = folder.join(INDEX);
        if !path.is_file() {
            return Err(
                CliError::NotFound(format!("there is no index in {}", folder.display()))
                    .with_remedy("make one with `tps index <SOURCE>`"),
            );
        }
        let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(db_error)?;
        db.busy_timeout(PATIENCE).map_err(db_error)?;
        let library = Self::brought_up_to_date(db, at)?;
        library
            .db
            .pragma_update(None, "query_only", true)
            .map_err(db_error)?;
        Ok(library)
    }

    fn brought_up_to_date(db: Connection, at: &Folder) -> Result<Self, CliError> {
        let folder = at.path.as_path();
        db.create_scalar_function(
            "km",
            4,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |c| {
                let v = |i| c.get::<Option<f64>>(i);
                Ok(match (v(0)?, v(1)?, v(2)?, v(3)?) {
                    (Some(a), Some(b), Some(c), Some(d)) => Some(distance_km((a, b), (c, d))),
                    _ => None,
                })
            },
        )
        .map_err(db_error)?;
        let had = version(&db)?;
        if had < STEPS.len() {
            let tx = write(&db)?;
            // Another run may have done it while this one waited.
            for (i, step) in STEPS.iter().enumerate().skip(version(&tx)?) {
                tx.execute_batch(step).map_err(db_error)?;
                tx.pragma_update(None, "user_version", i as i64 + 1)
                    .map_err(db_error)?;
            }
            tx.commit().map_err(db_error)?;
            index::resolve(&db, had > 0 && !at.quiet)?;
        } else if had > STEPS.len() {
            return Err(CliError::Other(format!(
                "the index in {} was made by a newer tps",
                folder.display()
            ))
            .with_remedy("run `tps self-update`"));
        } else if index::derived_otherwise(&db)? {
            index::resolve(&db, !at.quiet)?;
        } else if !fetch::is_busy(folder) {
            // A run that was stopped left it. One that is under way does it at
            // its end, and would leave it again after each zip or photo.
            if index::is_stale(&db)? {
                index::resolve(&db, !at.quiet)?;
            }
        }
        Ok(Library {
            db,
            folder: folder.to_path_buf(),
        })
    }
}

/// A transaction that holds the right to write from its start, so that what
/// it reads is still so when it writes.
pub fn write(db: &Connection) -> Result<Transaction<'_>, CliError> {
    Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(db_error)
}

fn version(db: &Connection) -> Result<usize, CliError> {
    db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
        .map(|v| usize::try_from(v).unwrap_or(usize::MAX))
        .map_err(db_error)
}

/// Whatever this run writes from here on, in a library whose folder others may
/// look into too: small copies, scratch files, and what other programs make.
fn only_for_the_owner() {
    #[cfg(unix)]
    // SAFETY: it sets a number of this process and cannot fail.
    unsafe {
        libc::umask(0o077);
    }
}

/// The index says where and when photos were taken: only for its owner.
fn private(folder: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// The same for one file, made empty when it is not there. The folder can be
/// one that others may look into.
fn private_file(path: &Path) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let file = options.mode(0o600).open(path)?;
        if file.metadata()?.permissions().mode() & 0o077 != 0 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
    }
    #[cfg(not(unix))]
    options.open(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_index_of_a_newer_tps_is_refused_and_one_opened_twice_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let at = Folder {
            path: dir.path().to_path_buf(),
            quiet: true,
        };
        let library = Library::create(&at).unwrap();
        index::set(&library.db, "kept", "yes").unwrap();
        drop(library);
        let again = Library::create(&at).unwrap();
        assert_eq!(version(&again.db).unwrap(), STEPS.len());
        let kept = index::setting(&again.db, "kept").unwrap();
        assert_eq!(kept.as_deref(), Some("yes"));
        let newer = STEPS.len() as i64 + 1;
        again.db.pragma_update(None, "user_version", newer).unwrap();
        let refused = Library::open(&at).err().unwrap();
        assert!(refused.message().contains("newer"));
    }
}
