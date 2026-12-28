//! Where archives are, and reading byte ranges out of them.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use pk_cli_core::CliError;

/// Bytes `start` up to, not including, `end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: u64,
    pub end: u64,
}

impl Span {
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }
}

/// One zip of an export.
#[derive(Debug, Clone, PartialEq)]
pub struct Archive {
    /// What finds it again: an absolute path.
    pub address: String,
    pub name: String,
    pub size: u64,
    /// Changes when the file does.
    pub stamp: String,
}

/// The zips a source names: one zip, or every zip directly in a folder.
pub fn archives(source: &str) -> Result<Vec<Archive>, CliError> {
    let path = fs::canonicalize(source)
        .map_err(|e| CliError::NotFound(format!("cannot open {source}: {e}")))?;
    if path.is_file() {
        return Ok(vec![local(&path)?]);
    }
    let listed = fs::read_dir(&path)
        .and_then(|d| {
            d.map(|e| e.map(|e| e.path()))
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|e| CliError::Other(format!("cannot list {source}: {e}")))?;
    let mut zips: Vec<PathBuf> = listed
        .into_iter()
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")))
        .collect();
    zips.sort();
    if zips.is_empty() {
        return Err(CliError::NotFound(format!("no zip files in {source}")));
    }
    zips.iter().map(|p| local(p)).collect()
}

fn local(path: &Path) -> Result<Archive, CliError> {
    let failed =
        |e: std::io::Error| CliError::Other(format!("cannot read {}: {e}", path.display()));
    let meta = fs::metadata(path).map_err(failed)?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let address = path
        .to_str()
        .ok_or_else(|| CliError::Usage(format!("{} is not a UTF-8 path", path.display())))?;
    Ok(Archive {
        address: address.to_string(),
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        size: meta.len(),
        stamp: format!("{}-{modified}", meta.len()),
    })
}

impl Archive {
    /// Whether it is where it was when it was indexed, and unchanged.
    pub fn is_there(&self) -> bool {
        local(Path::new(&self.address)).is_ok_and(|now| now.stamp == self.stamp)
    }

    /// Whether it is certainly deleted: its folder is there and it is not.
    pub fn is_deleted(&self) -> bool {
        let path = Path::new(&self.address);
        let absent =
            fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        absent && path.parent().is_some_and(Path::is_dir)
    }

    /// Hand each span to `each`, in order, as a reader of exactly its bytes.
    /// `each` need not read to the end.
    pub fn read_each(
        &self,
        spans: &[Span],
        each: &mut dyn FnMut(usize, &mut dyn Read) -> Result<(), CliError>,
    ) -> Result<(), CliError> {
        let failed =
            |e: std::io::Error| CliError::Other(format!("cannot read {}: {e}", self.address));
        let mut file = File::open(&self.address).map_err(failed)?;
        for (i, span) in spans.iter().enumerate() {
            file.seek(SeekFrom::Start(span.start)).map_err(failed)?;
            each(i, &mut (&mut file).take(span.len()))?;
        }
        Ok(())
    }

    /// One span, held in memory.
    pub fn read(&self, span: Span) -> Result<Vec<u8>, CliError> {
        let mut bytes = Vec::new();
        self.read_each(&[span], &mut |_, from| {
            from.read_to_end(&mut bytes)
                .map(|_| ())
                .map_err(|e| CliError::Other(format!("cannot read {}: {e}", self.address)))
        })?;
        if bytes.len() as u64 != span.len() {
            return Err(CliError::Other(format!(
                "{} is shorter than when it was listed",
                self.address
            )));
        }
        Ok(bytes)
    }
}
