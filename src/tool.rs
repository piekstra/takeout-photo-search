//! Running the programs that read what `tps` cannot read itself.

use std::ffi::OsStr;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// What a program printed. One that takes longer than `most` is stopped: a
/// damaged file can keep a decoder busy for ever.
pub fn run<S: AsRef<OsStr>>(program: &str, args: &[S], most: Duration) -> Result<Vec<u8>, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    let (Some(mut stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(format!("cannot run {program}"));
    };
    std::thread::scope(|s| {
        let printed = s.spawn(move || {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes).map(|_| bytes)
        });
        let said = s.spawn(move || {
            let mut bytes = Vec::new();
            let _ = stderr.read_to_end(&mut bytes);
            bytes
        });
        let started = Instant::now();
        let mut pause = Duration::from_millis(1);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if started.elapsed() < most => std::thread::sleep(pause),
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(format!("{program} took longer than {} s", most.as_secs()));
                }
                Err(e) => break Err(format!("{program}: {e}")),
            }
            pause = (pause * 2).min(Duration::from_millis(50));
        };
        let printed = printed.join().map_err(|_| format!("{program} failed"))?;
        let said = said.join().unwrap_or_default();
        if status?.success() {
            return printed.map_err(|e| format!("{program}: {e}"));
        }
        let said = String::from_utf8_lossy(&said);
        let why = said.lines().rfind(|l| !l.trim().is_empty());
        Err(format!("{program}: {}", why.unwrap_or("it failed")))
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_program_gets_its_time_and_no_more() {
        let long = Duration::from_secs(60);
        assert_eq!(run("echo", &["hello"], long).unwrap(), b"hello\n");
        let e = run("ls", &["/no/such/folder"], long).unwrap_err();
        assert!(e.starts_with("ls: "), "{e}");
        let started = Instant::now();
        let e = run("sleep", &["30"], Duration::from_millis(50)).unwrap_err();
        assert!(e.contains("took longer"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
