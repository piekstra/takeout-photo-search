//! Bringing files out of the export for a pass that has to read them: in
//! batches, in a scratch folder that never holds more than its limit.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use pk_cli_core::CliError;

use crate::drive;
use crate::get::Located;
use crate::library::Library;
use crate::names;
use crate::ziptoc;

/// Held by `index`, and by a pass that reads the files themselves.
pub const INDEX: &str = "index";
const PASS: &str = "pass";

/// Keep others from doing the same work on a library until this is dropped.
pub fn hold(library: &Library, work: &str) -> Result<File, CliError> {
    let failed = |e: io::Error| CliError::Other(format!("cannot lock the library: {e}"));
    let lock = File::create(library.folder.join(format!("{work}.lock"))).map_err(failed)?;
    let mut locked = lock.try_lock();
    if locked.is_err() {
        // `is_busy` holds it for a moment.
        std::thread::sleep(Duration::from_millis(100));
        locked = lock.try_lock();
    }
    match locked {
        Ok(()) => Ok(lock),
        Err(fs::TryLockError::WouldBlock) => Err(CliError::Other(format!(
            "another tps {work} is running on this library; run this one after it"
        ))),
        Err(fs::TryLockError::Error(e)) => Err(failed(e)),
    }
}

/// Holds the library's one place for heavy work: two passes at once would
/// both be slow and could fill the disk.
pub struct Scratch {
    folder: PathBuf,
    _lock: File,
}

impl Scratch {
    pub fn new(library: &Library) -> Result<Self, CliError> {
        let failed = |e: io::Error| CliError::Other(format!("cannot make a scratch folder: {e}"));
        let lock = hold(library, PASS)?;
        Aside::sweep(&library.folder);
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

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Copy in files that are kept, in place of unpacking them.
    pub fn take(&self, kept: &[PathBuf]) -> Fetched {
        let copy = |from: &PathBuf| {
            let to = self.folder.join(from.file_name().unwrap_or_default());
            fs::copy(from, &to).map(|_| to).map_err(|e| e.to_string())
        };
        Fetched {
            files: kept.iter().map(copy).collect(),
            stopped: None,
            not_written: false,
        }
    }

    /// Unpack a batch, all of one archive.
    pub fn fetch(&self, batch: &[Located]) -> Fetched {
        unpack_into(&self.folder, batch)
    }
}

/// A folder in the library for one file, beside the scratch folder of a pass
/// that may be running.
pub struct Aside(tempfile::TempDir);

impl Aside {
    const PREFIX: &str = "aside-";
    /// One that is older was left by a run that was killed.
    const OLD: Duration = Duration::from_secs(24 * 3_600);

    /// For a file of `size` bytes, and what is made of it.
    pub fn new(library: &Library, size: u64) -> Result<Self, CliError> {
        Self::sweep(&library.folder);
        let needs = size.saturating_mul(2).saturating_add(1_000_000_000);
        if free_bytes(&library.folder).is_some_and(|free| free < needs) {
            return Err(CliError::Other(format!(
                "too little free space: this takes up to {:.1} GB",
                needs as f64 / 1e9
            )));
        }
        tempfile::Builder::new()
            .prefix(Self::PREFIX)
            .tempdir_in(&library.folder)
            .map(Aside)
            .map_err(|e| CliError::Other(format!("cannot make a scratch folder: {e}")))
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }

    fn sweep(library: &Path) {
        for f in fs::read_dir(library).into_iter().flatten().flatten() {
            let old = || f.metadata().ok()?.modified().ok()?.elapsed().ok();
            let ours = f.file_name().to_string_lossy().starts_with(Self::PREFIX);
            if ours && old().is_some_and(|age| age > Self::OLD) {
                let _ = fs::remove_dir_all(f.path());
            }
        }
    }
}

/// Whether a run is under way that brings the index up to date at its end.
pub fn is_busy(folder: &Path) -> bool {
    [INDEX, PASS].iter().any(|work| {
        let lock = File::open(folder.join(format!("{work}.lock")));
        lock.is_ok_and(|l| matches!(l.try_lock_shared(), Err(fs::TryLockError::WouldBlock)))
    })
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
    /// Drive is not asked any more: none of its archives can be read.
    refused: bool,
    /// This disk cannot be written.
    not_written: bool,
    /// What the report says.
    pub why: Option<String>,
}

impl Unread {
    /// Remember what kept a batch from being fetched whole, if anything did.
    pub fn note(&mut self, batch: &[Located], fetched: &Fetched) {
        let Some(e) = &fetched.stopped else { return };
        self.addresses
            .extend(batch.first().map(|l| l.archive.address.clone()));
        self.refused |= e.is_auth() || drive::is_off();
        self.not_written |= fetched.not_written;
        self.why = Some(e.message().to_string());
    }

    pub fn skips(&self, batch: &[Located]) -> bool {
        self.not_written
            || batch.iter().any(|l| {
                (self.refused && l.archive.is_in_drive())
                    || self.addresses.contains(&l.archive.address)
            })
    }
}

pub struct Fetched {
    /// Where each file is, or what is wrong with it, in the batch's order.
    /// Shorter than the batch when the archive could not be read further.
    pub files: Vec<Result<PathBuf, String>>,
    /// Why. It says nothing about the files that are missing here.
    pub stopped: Option<CliError>,
    /// It was this disk's fault and not the archive's.
    pub not_written: bool,
}

/// Unpack a batch, all of one archive, into a folder.
pub fn unpack_into(folder: &Path, batch: &[Located]) -> Fetched {
    let mut files = Vec::new();
    let Some(first) = batch.first() else {
        return Fetched {
            files,
            stopped: None,
            not_written: false,
        };
    };
    let spans: Vec<_> = batch.iter().map(|l| l.span).collect();
    let mut not_written = false;
    let read = first.archive.read_each(&spans, &mut |i, from| {
        let l = &batch[i];
        let path = folder.join(scratch_name(l));
        let file = File::create(&path)
            .map(BufWriter::new)
            .and_then(|mut to| {
                ziptoc::unpack(from, l.packed, &mut to)?;
                to.flush()
            })
            .map(|()| path);
        match file {
            Err(e) if !ziptoc::is_damage(&e) => {
                not_written = true;
                Err(CliError::Other(format!("cannot unpack {}: {e}", l.name)))
            }
            file => {
                files.push(file.map_err(|e| e.to_string()));
                Ok(())
            }
        }
    });
    let stopped = read.err();
    if stopped.is_some() && !not_written {
        // The last one may only have been cut short.
        files.pop_if(|f| f.is_err());
    }
    Fetched {
        files,
        stopped,
        not_written,
    }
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
    fn a_refused_sign_in_keeps_only_drive_out() {
        let batch = |address: &str| {
            let mut l = located("z", 0, 1);
            l.archive.address = address.into();
            [l]
        };
        let stopped = |e: CliError, not_written| Fetched {
            files: Vec::new(),
            stopped: Some(e),
            not_written,
        };
        let mut unread = Unread::default();
        let first = batch("gdrive:me/F/1");
        unread.note(
            &first,
            &stopped(CliError::Upstream("no answer".into()), false),
        );
        assert!(unread.skips(&first) && !unread.skips(&batch("gdrive:me/F/2")));
        unread.note(&first, &stopped(CliError::Auth("lapsed".into()), false));
        assert!(unread.skips(&batch("gdrive:me/F/2")) && !unread.skips(&batch("/z.zip")));
        unread.note(&first, &stopped(CliError::Other("full".into()), true));
        assert!(unread.skips(&batch("/z.zip")));
    }

    #[test]
    fn a_scratch_file_stays_in_its_folder() {
        let mut l = located("a", 0, 1);
        assert_eq!(scratch_name(&l), "a0.jpg");
        l.name = r"x.b\..\..\y".into();
        assert!(!scratch_name(&l).contains('\\'));
    }
}
