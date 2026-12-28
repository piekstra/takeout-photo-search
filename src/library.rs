//! The library folder: the index and what later passes keep beside it.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pk_cli_core::CliError;
use rusqlite::{Connection, OpenFlags};

const SCHEMA: &str = include_str!("schema.sql");
/// Raised with every change to the tables.
const VERSION: i64 = 1;

pub struct Library {
    pub db: Connection,
    pub folder: PathBuf,
}

/// An error of the index itself.
pub fn db_error(e: rusqlite::Error) -> CliError {
    CliError::Other(format!("the index: {e}"))
}

/// `--library`, else the user's data folder.
pub fn folder(chosen: Option<&Path>) -> Result<PathBuf, CliError> {
    if let Some(p) = chosen {
        return Ok(p.to_path_buf());
    }
    let from = |var: &str| std::env::var_os(var).filter(|v| !v.is_empty());
    let data = from("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| from("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .ok_or_else(|| CliError::Usage("HOME is not set; name a folder with --library".into()))?;
    Ok(data.join("takeout-photo-search"))
}

impl Library {
    /// Open the index to change it, making the folder and the index if they
    /// are not there.
    pub fn create(folder: &Path) -> Result<Self, CliError> {
        let failed =
            |e: std::io::Error| CliError::Other(format!("cannot make {}: {e}", folder.display()));
        if !folder.exists() {
            fs::create_dir_all(folder).map_err(failed)?;
            private(folder).map_err(failed)?;
        }
        let db = Connection::open(folder.join("index.sqlite")).map_err(db_error)?;
        db.busy_timeout(Duration::from_secs(30)).map_err(db_error)?;
        db.pragma_update(None, "journal_mode", "WAL")
            .map_err(db_error)?;
        db.pragma_update(None, "foreign_keys", true)
            .map_err(db_error)?;
        if version(&db)? == 0 {
            db.execute_batch(&format!(
                "BEGIN; {SCHEMA} PRAGMA user_version = {VERSION}; COMMIT;"
            ))
            .map_err(db_error)?;
        }
        Self::checked(db, folder)
    }

    /// Open an index that is there, to read it.
    pub fn open(folder: &Path) -> Result<Self, CliError> {
        let path = folder.join("index.sqlite");
        if !path.is_file() {
            return Err(
                CliError::NotFound(format!("there is no index in {}", folder.display()))
                    .with_remedy("make one with `tps index <SOURCE>`"),
            );
        }
        let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(db_error)?;
        db.busy_timeout(Duration::from_secs(30)).map_err(db_error)?;
        db.pragma_update(None, "query_only", true)
            .map_err(db_error)?;
        Self::checked(db, folder)
    }

    fn checked(db: Connection, folder: &Path) -> Result<Self, CliError> {
        match version(&db)? {
            VERSION => Ok(Library {
                db,
                folder: folder.to_path_buf(),
            }),
            v if v > VERSION => Err(CliError::Other(format!(
                "the index in {} was made by a newer tps",
                folder.display()
            ))
            .with_remedy("run `tps self-update`")),
            v => Err(CliError::Other(format!(
                "the index in {} has version {v}, which this tps cannot read",
                folder.display()
            ))),
        }
    }
}

fn version(db: &Connection) -> Result<i64, CliError> {
    db.pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(db_error)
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
