//! Running the programs that read what `tps` cannot read itself.

use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::process::{Child, ChildStdin, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

/// What a program printed. One that takes longer than `most` is stopped: a
/// damaged file can keep a decoder busy for ever.
pub fn run<S: AsRef<OsStr>>(program: &str, args: &[S], most: Duration) -> Result<Vec<u8>, String> {
    let out = output(program, args, most).map_err(|e| match e.kind() {
        io::ErrorKind::TimedOut => e.to_string(),
        _ => format!("cannot run {program}: {e}"),
    })?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let why = said.lines().rfind(|l| !l.trim().is_empty());
    Err(format!("{program}: {}", why.unwrap_or("it failed")))
}

/// How a program ended and what it printed, or `TimedOut` after `most`.
pub fn output<S: AsRef<OsStr>>(program: &str, args: &[S], most: Duration) -> io::Result<Output> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    std::thread::scope(|s| {
        let printed = s.spawn(move || read_all(stdout));
        let said = s.spawn(move || read_all(stderr));
        let status = wait(&mut child, most).map_err(|e| match e.kind() {
            io::ErrorKind::TimedOut => io::Error::new(e.kind(), format!("{program} {e}")),
            _ => e,
        });
        let joined = |r: std::thread::Result<io::Result<Vec<u8>>>| {
            r.unwrap_or_else(|_| Err(io::Error::other("cannot read what it printed")))
        };
        let (stdout, stderr) = (joined(printed.join()), joined(said.join()));
        Ok(Output {
            status: status?,
            stdout: stdout?,
            stderr: stderr.unwrap_or_default(),
        })
    })
}

/// Write a program's input from a thread of its own. A program may end without
/// reading it: that is an error here, and not the signal that ends `tps` when
/// its own output is closed.
pub fn feed(mut to: ChildStdin, input: Vec<u8>) {
    std::thread::spawn(move || {
        // A Mac sends the signal to the process, others to the thread.
        #[cfg(target_vendor = "apple")]
        // SAFETY: it sets a flag of a file this function owns.
        unsafe {
            use std::os::fd::AsRawFd;
            libc::fcntl(to.as_raw_fd(), libc::F_SETNOSIGPIPE, 1);
        }
        #[cfg(all(unix, not(target_vendor = "apple")))]
        // SAFETY: the set is filled before it is used, and only this thread's
        // signals are changed, which ends right after.
        unsafe {
            let mut pipe = std::mem::zeroed();
            libc::sigemptyset(&mut pipe);
            libc::sigaddset(&mut pipe, libc::SIGPIPE);
            libc::pthread_sigmask(libc::SIG_BLOCK, &pipe, std::ptr::null_mut());
        }
        let _ = to.write_all(&input);
    });
}

fn read_all(from: Option<impl Read>) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut from) = from {
        from.read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

fn wait(child: &mut Child, most: Duration) -> io::Result<ExitStatus> {
    let started = Instant::now();
    let mut pause = Duration::from_millis(1);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if started.elapsed() >= most {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("took longer than {} s", most.as_secs()),
            ));
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(50));
    }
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
