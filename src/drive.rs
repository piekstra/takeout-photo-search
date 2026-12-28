//! Archives in Google Drive, read through the `gdrv` command, which holds the
//! sign-in. Reading transfers only the bytes that are asked for. `tps mirror`
//! also lists a folder and uploads whole files.

use std::collections::{BTreeMap, HashSet};
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use pk_cli_core::{output, CliError};
use serde_json::Value;

use crate::source::{Archive, Listed, Span};
use crate::tool;

const PROGRAM: &str = "gdrv";
pub const SCHEME: &str = "gdrive:";
/// For one question to gdrv. It gives up on Drive sooner by itself.
const MOST_TIME: Duration = Duration::from_secs(300);
/// For one upload, over a slow line.
const MOST_UPLOAD: Duration = Duration::from_secs(6 * 3_600);
/// How long a read may bring nothing, in seconds, unless `SILENCE` says.
const MOST_SILENCE_S: u64 = 300;
const SILENCE: &str = "TPS_GDRV_SILENCE";
/// Bytes between two members that are read and dropped: a request of its own
/// costs more.
const GAP: u64 = 1 << 20;

/// `gdrive:<profile>/<folder id>` and the zips in it, or one zip by its id.
pub fn list(source: &str) -> Result<Listed, CliError> {
    let profile = source
        .strip_prefix(SCHEME)
        .and_then(|s| s.split_once('/'))
        .filter(|(profile, rest)| !profile.is_empty() && !rest.is_empty())
        .map(|(profile, _)| profile)
        .ok_or_else(|| {
            CliError::Usage(format!(
                "`{}` is not gdrive:<profile>/<folder id>",
                source.escape_debug()
            ))
        })?;
    let item = ask(&["stat", source, "--json"])?;
    let archive = |file: &Value, name: &str, folder: &str| -> Option<Archive> {
        let (id, size, md5) = (
            file["id"].as_str()?,
            file["size"].as_u64()?,
            file["md5"].as_str()?,
        );
        Some(Archive {
            address: format!("{SCHEME}{profile}/{folder}/{id}"),
            name: name.to_string(),
            size,
            stamp: format!("{size}-{md5}"),
        })
    };
    if item["type"] != "folder" {
        let name = item["name"].as_str().unwrap_or_default();
        let folder = item["parent"].as_str().unwrap_or("-");
        let one = archive(&item, name, folder)
            .ok_or_else(|| CliError::Usage(format!("{source} is not a zip file")))?;
        return Ok(Listed {
            archives: vec![one],
            folder: None,
        });
    }
    let id = item["id"]
        .as_str()
        .ok_or_else(|| CliError::Upstream(format!("{PROGRAM} did not say the id of {source}")))?;
    let inside = ask(&["ls", &format!("{SCHEME}{profile}/{id}"), "--json"])?;
    let mut archives: Vec<Archive> = output::rows_of(&inside, "items")
        .iter()
        .filter(|f| f["type"] == "file")
        .filter_map(|f| Some((f, f["path"].as_str()?)))
        .filter(|(_, name)| name.to_lowercase().ends_with(".zip"))
        // Not left out in silence: it would look deleted.
        .map(|(f, name)| {
            archive(f, name, id).ok_or_else(|| {
                CliError::Upstream(format!("{PROGRAM} did not say the size and md5 of {name}"))
            })
        })
        .collect::<Result<_, _>>()?;
    archives.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Listed {
        archives,
        folder: Some(format!("{SCHEME}{profile}/{id}")),
    })
}

/// The stamps of the zips in the folders asked about in this run, by address.
static STAMPS: Mutex<BTreeMap<String, Option<BTreeMap<String, String>>>> =
    Mutex::new(BTreeMap::new());

/// Whether a zip is still what it was when it was indexed. Asks once for each
/// folder. When Drive does not say, reading it will.
pub fn is_there(archive: &Archive) -> bool {
    let stamps = |source: &str| -> Result<BTreeMap<String, String>, CliError> {
        let listed = list(source)?.archives.into_iter();
        Ok(listed.map(|a| (a.address, a.stamp)).collect())
    };
    let folder = archive.address.rsplit_once('/').map_or("", |(f, _)| f);
    if !folder.ends_with("/-") {
        let mut asked = STAMPS.lock().unwrap_or_else(PoisonError::into_inner);
        let inside = asked
            .entry(folder.to_string())
            .or_insert_with(|| stamps(folder).ok());
        if let Some(stamp) = inside.as_ref().and_then(|i| i.get(&archive.address)) {
            return *stamp == archive.stamp;
        }
    }
    // It may have moved to another folder.
    match of_file(&archive.address).map(|file| stamps(&file)) {
        Some(Ok(one)) => one.values().any(|stamp| *stamp == archive.stamp),
        Some(Err(e)) => !matches!(e.base(), CliError::NotFound(_)),
        None => false,
    }
}

/// The folder an address names, by its id.
pub fn folder(address: &str) -> Result<String, CliError> {
    let item = ask(&["stat", address, "--json"])?;
    let profile = address
        .strip_prefix(SCHEME)
        .and_then(|a| a.split_once('/'))
        .map(|(profile, _)| profile);
    match (profile, item["type"].as_str(), item["id"].as_str()) {
        (Some(profile), Some("folder"), Some(id)) => Ok(format!("{SCHEME}{profile}/{id}")),
        _ => Err(CliError::Usage(format!("{address} is not a folder"))),
    }
}

/// The names in a folder.
pub fn names(folder: &str) -> Result<HashSet<String>, CliError> {
    let inside = ask(&["ls", folder, "--json"])?;
    Ok(output::rows_of(&inside, "items")
        .iter()
        .filter_map(|f| f["path"].as_str().map(str::to_string))
        .collect())
}

/// Upload a file, in place of one that is there. gdrv compares the md5 that
/// Drive reports afterwards, and fails when it differs.
pub fn put(file: &Path, address: &str) -> Result<(), CliError> {
    let file = file
        .to_str()
        .ok_or_else(|| CliError::Usage("the library is not in a UTF-8 path".into()))?;
    ask_within(&["cp", file, address, "--force", "--json"], MOST_UPLOAD).map(|_| ())
}

/// The file's address for gdrv: the folder in ours is only for `tps`.
fn of_file(address: &str) -> Option<String> {
    let (profile, rest) = address.strip_prefix(SCHEME)?.split_once('/')?;
    let (_, id) = rest.rsplit_once('/')?;
    Some(format!("{SCHEME}{profile}/{id}"))
}

/// Whether two addresses are of one Drive file, wherever it is now.
pub fn same_file(a: &str, b: &str) -> bool {
    of_file(a).is_some_and(|a| of_file(b).is_some_and(|b| a == b))
}

/// Set once gdrv could not get at the sign-in. Asking again could raise a
/// dialog of the system each time, so nothing more is asked in this run.
static REFUSED: OnceLock<String> = OnceLock::new();
/// After so many questions in a row that Drive did not answer, no more are
/// asked either: each can take minutes. A read that broke off after it brought
/// something is an answer.
const MOST_UNANSWERED: u32 = 2;
static UNANSWERED: AtomicU32 = AtomicU32::new(0);

/// Whether Drive is not asked any more in this run.
pub fn is_off() -> bool {
    REFUSED.get().is_some() || UNANSWERED.load(Ordering::Relaxed) >= MOST_UNANSWERED
}

/// Ask Drive something, unless it is off.
fn asking<T>(question: impl FnOnce() -> Result<T, CliError>) -> Result<T, CliError> {
    if let Some(why) = REFUSED.get() {
        return Err(sign_in(why));
    }
    if is_off() {
        let why = "Google Drive did not answer, and is not asked again in this run";
        return Err(CliError::Upstream(why.into()));
    }
    let answer = question();
    match &answer {
        Err(e) if matches!(e.base(), CliError::Upstream(_)) => {
            UNANSWERED.fetch_add(1, Ordering::Relaxed);
        }
        _ => UNANSWERED.store(0, Ordering::Relaxed),
    }
    answer
}

fn sign_in(why: &str) -> CliError {
    CliError::Auth(why.to_string()).with_remedy(format!(
        "run `{PROGRAM} auth key --profile <NAME>` once and answer its dialog, or sign in with \
         `{PROGRAM} login --profile <NAME>`; then run this again"
    ))
}

fn cannot_run(e: &io::Error) -> CliError {
    match e.kind() {
        io::ErrorKind::NotFound => CliError::Other(format!(
            "Google Drive is read with `{PROGRAM}`, which is not installed"
        ))
        .with_remedy("install it from https://github.com/piekstra/drive-cli"),
        io::ErrorKind::TimedOut => CliError::Upstream(e.to_string()),
        _ => CliError::Other(format!("cannot run {PROGRAM}: {e}")),
    }
}

/// Why gdrv ended without success.
fn failure(code: Option<i32>, said: &str) -> CliError {
    let last = said.lines().rfind(|l| !l.trim().is_empty());
    let why = format!("{PROGRAM}: {}", last.unwrap_or("it failed"));
    if said.contains("unexpected argument '--ranges-from'") {
        return CliError::Other(format!("this {PROGRAM} cannot read a part of a file"))
            .with_remedy(format!("`{PROGRAM} self-update`; 0.5.0 or newer is needed"));
    }
    match code {
        Some(2) => CliError::Usage(why),
        Some(3) => sign_in(REFUSED.get_or_init(|| why)),
        Some(4) => CliError::NotFound(why),
        Some(5) => CliError::Upstream(why),
        _ => CliError::Other(why),
    }
}

/// One JSON document.
fn ask(args: &[&str]) -> Result<Value, CliError> {
    ask_within(args, MOST_TIME)
}

fn ask_within(args: &[&str], most: Duration) -> Result<Value, CliError> {
    asking(|| ask_now(args, most))
}

fn ask_now(args: &[&str], most: Duration) -> Result<Value, CliError> {
    let out = tool::output(PROGRAM, args, most).map_err(|e| cannot_run(&e))?;
    if !out.status.success() {
        // With --json the error is a document on standard output.
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        let said = match v["error"]["message"].as_str() {
            Some(m) => m.to_string(),
            None => String::from_utf8_lossy(&out.stderr).into_owned(),
        };
        return Err(failure(out.status.code(), &said));
    }
    serde_json::from_slice(&out.stdout)
        .map_err(|e| CliError::Upstream(format!("{PROGRAM} printed no JSON: {e}")))
}

/// The ranges to ask for: spans that lie close together as one.
fn requests(spans: &[Span]) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    for s in spans.iter().filter(|s| s.len() > 0) {
        match out.last_mut() {
            Some(r) if s.start >= r.end && s.start - r.end <= GAP => r.end = s.end,
            _ => out.push(*s),
        }
    }
    out
}

pub fn read_each(
    archive: &Archive,
    spans: &[Span],
    each: &mut dyn FnMut(usize, &mut dyn Read) -> Result<(), CliError>,
) -> Result<(), CliError> {
    let brought = AtomicBool::new(false);
    let result = asking(|| read_now(archive, spans, each, &brought));
    if brought.into_inner() {
        UNANSWERED.store(0, Ordering::Relaxed);
    }
    result
}

fn read_now(
    archive: &Archive,
    spans: &[Span],
    each: &mut dyn FnMut(usize, &mut dyn Read) -> Result<(), CliError>,
    brought: &AtomicBool,
) -> Result<(), CliError> {
    let address = of_file(&archive.address)
        .ok_or_else(|| CliError::Other(format!("{} is no address in Drive", archive.address)))?;
    let requests = requests(spans);
    // gdrv refuses to be asked for nothing, as of a zip that holds only the
    // export's own index page.
    if requests.is_empty() {
        return hand_out(&mut io::empty(), spans, &requests, each).map(|_| ());
    }
    let lines: String = requests
        .iter()
        .map(|r| format!("{}-{}\n", r.start, r.end - 1))
        .collect();
    let mut child = Command::new(PROGRAM)
        .args(["cat", &address, "--ranges-from", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| cannot_run(&e))?;
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (Some(stdin), Some(stdout), Some(mut stderr)) = (stdin, stdout, stderr) else {
        return Err(CliError::Other(format!("cannot talk to {PROGRAM}")));
    };
    let most_silence_s = std::env::var(SILENCE)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(MOST_SILENCE_S);
    let child = Mutex::new(child);
    let kill = || {
        let _ = child.lock().unwrap_or_else(PoisonError::into_inner).kill();
    };
    // Since when a read waits, and whether that took too long.
    let (since, silent) = (Mutex::new(None), AtomicBool::new(false));
    std::thread::scope(|s| {
        let (done, is_done) = mpsc::channel::<()>();
        let (since, silent, kill) = (&since, &silent, &kill);
        s.spawn(move || {
            while is_done.recv_timeout(Duration::from_secs(1)) == Err(RecvTimeoutError::Timeout) {
                let waits: Option<Instant> = *since.lock().unwrap_or_else(PoisonError::into_inner);
                if waits.is_some_and(|w| w.elapsed().as_secs() >= most_silence_s) {
                    silent.store(true, Ordering::Relaxed);
                    kill();
                    return;
                }
            }
        });
        let mut stdout = Waiting {
            from: stdout,
            since,
            brought,
        };
        // An error of this means gdrv ended; its exit code says why.
        tool::feed(stdin, lines.into_bytes());
        let said = s.spawn(move || {
            let mut said = Vec::new();
            let _ = stderr.read_to_end(&mut said);
            String::from_utf8_lossy(&said).into_owned()
        });
        let handed = hand_out(&mut stdout, spans, &requests, each);
        // What is not wanted is not waited for.
        if !matches!(handed, Ok(true)) && !ends_by_itself(&child) {
            kill();
        }
        // Closed, so that gdrv cannot wait for its output to be read.
        drop(stdout);
        drop(done);
        let status = child.lock().unwrap_or_else(PoisonError::into_inner).wait();
        if status.is_err() {
            kill();
        }
        let said = said.join().unwrap_or_default();
        let status = status.map_err(|e| CliError::Other(format!("cannot run {PROGRAM}: {e}")))?;
        if silent.load(Ordering::Relaxed) {
            brought.store(false, Ordering::Relaxed);
            return Err(CliError::Upstream(format!(
                "{PROGRAM} brought nothing for {most_silence_s} s"
            )));
        }
        match handed {
            Err(e) => Err(e),
            Ok(whole) if status.success() && whole => Ok(()),
            Ok(_) if status.success() => Err(CliError::Upstream(format!(
                "{PROGRAM} ended before all of {} was read",
                archive.name
            ))),
            Ok(_) => Err(failure(status.code(), &said)),
        }
    })
}

/// Whether gdrv ends within a moment, so that its exit code says why.
fn ends_by_itself(child: &Mutex<Child>) -> bool {
    for _ in 0..50 {
        let mut child = child.lock().unwrap_or_else(PoisonError::into_inner);
        if !matches!(child.try_wait(), Ok(None)) {
            return true;
        }
        drop(child);
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Notes since when a read waits.
struct Waiting<'a, R> {
    from: R,
    since: &'a Mutex<Option<Instant>>,
    /// Whether anything came.
    brought: &'a AtomicBool,
}

impl<R: Read> Read for Waiting<'_, R> {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        let set = |to| *self.since.lock().unwrap_or_else(PoisonError::into_inner) = to;
        set(Some(Instant::now()));
        let n = self.from.read(to);
        set(None);
        if matches!(n, Ok(n) if n > 0) {
            self.brought.store(true, Ordering::Relaxed);
        }
        n
    }
}

/// Split the bytes of `requests`, which follow each other without a mark,
/// into the spans. False when they end too early.
fn hand_out(
    from: &mut dyn Read,
    spans: &[Span],
    requests: &[Span],
    each: &mut dyn FnMut(usize, &mut dyn Read) -> Result<(), CliError>,
) -> Result<bool, CliError> {
    let mut requests = requests.iter();
    let mut within = Span { start: 0, end: 0 };
    // Where in the archive the next byte is from.
    let mut at = 0;
    let skip = |from: &mut dyn Read, n: u64| -> bool {
        io::copy(&mut from.take(n), &mut io::sink()).is_ok_and(|got| got == n)
    };
    for (i, span) in spans.iter().enumerate() {
        if span.len() == 0 {
            each(i, &mut io::empty())?;
            continue;
        }
        if span.start < at || span.start >= within.end {
            let Some(next) = requests.next() else {
                return Ok(false);
            };
            within = *next;
            at = within.start;
        }
        if !skip(from, span.start - at) {
            return Ok(false);
        }
        let mut part = Counted {
            from: from.take(span.len()),
            ended_at: None,
        };
        let result = each(i, &mut part);
        let left = part.from.limit();
        if part.ended_at.is_some_and(|left| left > 0) {
            return Ok(false);
        }
        result?;
        if !skip(from, left) {
            return Ok(false);
        }
        at = span.end;
    }
    Ok(true)
}

/// Notes when the bytes end, and how many were still to come.
struct Counted<R> {
    from: io::Take<R>,
    ended_at: Option<u64>,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        let n = self.from.read(to)?;
        if n == 0 && !to.is_empty() {
            self.ended_at = Some(self.from.limit());
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(start: u64, end: u64) -> Span {
        Span { start, end }
    }

    #[test]
    fn neighbours_are_one_request_and_come_apart_again() {
        let far = 10 + GAP;
        let spans = [
            span(0, 4),
            span(4, 6),
            span(8, 9),
            span(9, 9),
            span(far, far + 2),
            span(2, 5),
        ];
        let asked = requests(&spans);
        assert_eq!(asked, [span(0, 9), span(far, far + 2), span(2, 5)]);

        let bytes = b"abcdef--iXYcde";
        let mut got = Vec::new();
        let mut each = |i: usize, from: &mut dyn Read| {
            let mut text = String::new();
            // Not every reader reads to the end.
            let most = if i == 0 { 2 } else { 100 };
            from.take(most).read_to_string(&mut text).unwrap();
            got.push(text);
            Ok(())
        };
        let whole = hand_out(&mut &bytes[..], &spans, &asked, &mut each).unwrap();
        assert!(whole);
        assert_eq!(got, ["ab", "ef", "i", "", "XY", "cde"]);
    }

    #[test]
    fn bytes_that_end_early_are_noticed() {
        let spans = [span(0, 4), span(4, 8)];
        let asked = requests(&spans);
        let mut each = |_: usize, from: &mut dyn Read| {
            let _ = io::copy(from, &mut io::sink());
            Ok(())
        };
        assert!(!hand_out(&mut &b"abcdef"[..], &spans, &asked, &mut each).unwrap());
        assert!(!hand_out(&mut &b""[..], &spans, &asked, &mut each).unwrap());
    }

    #[test]
    fn why_gdrv_failed_is_told_by_its_exit_code() {
        let base = |code, said| failure(code, said).base().to_string();
        assert!(matches!(failure(Some(2), "x").base(), CliError::Usage(_)));
        assert!(matches!(
            failure(Some(4), "x").base(),
            CliError::NotFound(_)
        ));
        assert!(matches!(
            failure(Some(5), "x").base(),
            CliError::Upstream(_)
        ));
        assert!(matches!(failure(None, "x").base(), CliError::Other(_)));
        assert!(base(Some(5), "first\nlast\n\n").contains("gdrv: last"));
        let old = failure(Some(2), "error: unexpected argument '--ranges-from' found");
        assert!(old.remedy().unwrap().contains("0.5.0"));
    }

    #[test]
    fn a_drive_file_is_known_by_its_id() {
        assert_eq!(of_file("gdrive:me/F1/Z1").as_deref(), Some("gdrive:me/Z1"));
        assert!(same_file("gdrive:me/F1/Z1", "gdrive:me/F2/Z1"));
        assert!(!same_file("gdrive:me/F1/Z1", "gdrive:other/F1/Z1"));
        assert!(!same_file("/disk/Z1", "/disk/Z1"));
    }
}
