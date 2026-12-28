//! Bringing files out of the export for a pass that has to read them: in
//! batches, in a scratch folder that never holds more than its limit.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use pk_cli_core::CliError;

use crate::get::Located;
use crate::library::Library;
use crate::names;
use crate::ziptoc;

/// Holds the library's one place for heavy work: two passes at once would
/// both be slow and could fill the disk.
pub struct Scratch {
    folder: PathBuf,
    _lock: File,
}

impl Scratch {
    pub fn new(library: &Library) -> Result<Self, CliError> {
        let failed = |e: io::Error| CliError::Other(format!("cannot make a scratch folder: {e}"));
        let lock = File::create(library.folder.join("pass.lock")).map_err(failed)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                return Err(CliError::Other(
                    "another tps pass is running on this library; run this one after it".into(),
                ))
            }
            Err(fs::TryLockError::Error(e)) => return Err(failed(e)),
        }
        let folder = library.folder.join("scratch");
        // What a run that was killed left behind.
        if folder.exists() {
            fs::remove_dir_all(&folder).map_err(failed)?;
        }
        fs::create_dir_all(&folder).map_err(failed)?;
        Ok(Scratch {
            folder,
            _lock: lock,
        })
    }

    /// Empty it between batches.
    pub fn clear(&self) -> Result<(), CliError> {
        fs::remove_dir_all(&self.folder)
            .and_then(|()| fs::create_dir_all(&self.folder))
            .map_err(|e| CliError::Other(format!("cannot empty the scratch folder: {e}")))
    }

    /// Unpack a batch, all of one archive.
    pub fn fetch(&self, batch: &[Located]) -> Fetched {
        unpack_into(&self.folder, batch)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// Which archives a pass gave up on, and whether it is of use to go on.
#[derive(Default)]
pub struct Unread {
    addresses: Vec<String>,
    refused: bool,
    /// What the report says.
    pub why: Option<String>,
}

impl Unread {
    pub fn note(&mut self, batch: &[Located], e: &CliError) {
        self.addresses
            .extend(batch.first().map(|l| l.archive.address.clone()));
        self.refused |= e.is_auth();
        self.why = Some(e.message().to_string());
    }

    pub fn skips(&self, batch: &[Located]) -> bool {
        self.refused
            || batch
                .iter()
                .any(|l| self.addresses.contains(&l.archive.address))
    }
}

pub struct Fetched {
    /// Where each file is, or what is wrong with it, in the batch's order.
    /// Shorter than the batch when the archive could not be read further.
    pub files: Vec<Result<PathBuf, String>>,
    /// Why. It says nothing about the files that are missing here.
    pub stopped: Option<CliError>,
}

/// Unpack a batch, all of one archive, into a folder.
pub fn unpack_into(folder: &Path, batch: &[Located]) -> Fetched {
    let mut files = Vec::new();
    let Some(first) = batch.first() else {
        return Fetched {
            files,
            stopped: None,
        };
    };
    let spans: Vec<_> = batch.iter().map(|l| l.span).collect();
    let read = first.archive.read_each(&spans, &mut |i, from| {
        let l = &batch[i];
        let path = folder.join(scratch_name(l));
        let file = File::create(&path)
            .map(BufWriter::new)
            .and_then(|mut to| {
                ziptoc::unpack(from, l.packed, &mut to)?;
                to.flush()
            })
            .map(|()| path)
            .map_err(|e| e.to_string());
        files.push(file);
        Ok(())
    });
    let stopped = read.err();
    if stopped.is_some() {
        // The last one may only have been cut short.
        files.pop_if(|f| f.is_err());
    }
    Fetched { files, stopped }
}

/// The extension stays, since decoders go by it, but a name in a zip can hold
/// anything.
fn scratch_name(l: &Located) -> String {
    let (_, ext) = names::split(&l.name);
    match ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        true => format!("{}.{ext}", l.item),
        false => l.item.clone(),
    }
}

/// Split into batches of one archive each, in the order the files lie, of at
/// most `limit` bytes. A file larger than that is a batch of its own.
pub fn batches(mut wanted: Vec<Located>, limit: u64, most: usize) -> Vec<Vec<Located>> {
    wanted.sort_by(|a, b| {
        let key = |l: &Located| (l.archive.name.clone(), l.archive.address.clone());
        key(a).cmp(&key(b)).then(a.span.start.cmp(&b.span.start))
    });
    let mut out: Vec<Vec<Located>> = Vec::new();
    let mut held = 0;
    for l in wanted {
        let size = l.packed.size;
        match out.last_mut() {
            Some(batch)
                if batch[0].archive.address == l.archive.address
                    && held + size <= limit
                    && batch.len() < most =>
            {
                held += size;
                batch.push(l);
            }
            _ => {
                held = size;
                out.push(vec![l]);
            }
        }
    }
    out
}

/// Free space where `folder` is, or None where that cannot be asked.
pub fn free_bytes(folder: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(folder.as_os_str().as_bytes()).ok()?;
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: `path` ends in a zero byte and `s` is a valid statvfs.
        (unsafe { libc::statvfs(path.as_ptr(), &mut s) } == 0)
            .then(|| s.f_bavail as u64 * s.f_frsize as u64)
    }
    #[cfg(not(unix))]
    {
        let _ = folder;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{Archive, Span};
    use crate::ziptoc::{Packed, STORED};

    fn located(zip: &str, at: u64, size: u64) -> Located {
        Located {
            item: format!("{zip}{at}"),
            name: "a.jpg".into(),
            taken: None,
            archive: Archive {
                address: format!("/{zip}"),
                name: zip.into(),
                size: 1_000,
                stamp: String::new(),
            },
            span: Span {
                start: at,
                end: at + size,
            },
            packed: Packed {
                crc: 0,
                size,
                packed: size,
                method: STORED,
            },
        }
    }

    #[test]
    fn a_batch_is_of_one_archive_and_within_its_limits() {
        let wanted = vec![
            located("b", 0, 10),
            located("a", 50, 60),
            located("a", 0, 40),
            located("a", 110, 1),
            located("b", 10, 500),
            located("b", 510, 10),
        ];
        let split = |limit, most| -> Vec<String> {
            let names = |b: Vec<Located>| b.into_iter().map(|l| l.item).collect::<Vec<_>>();
            let all = batches(wanted.clone(), limit, most).into_iter();
            all.map(|b| names(b).join(" ")).collect()
        };
        assert_eq!(split(100, 9), ["a0 a50", "a110", "b0", "b10", "b510"]);
        assert_eq!(split(1_000, 9), ["a0 a50 a110", "b0 b10 b510"]);
        assert_eq!(split(1_000, 2), ["a0 a50", "a110", "b0 b10", "b510"]);
        assert!(batches(Vec::new(), 100, 9).is_empty());
    }

    #[test]
    fn a_scratch_file_stays_in_its_folder() {
        let mut l = located("a", 0, 1);
        assert_eq!(scratch_name(&l), "a0.jpg");
        l.name = r"x.b\..\..\y".into();
        assert!(!scratch_name(&l).contains('\\'));
    }
}
