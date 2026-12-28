//! Running a command the user plugged in, with a time limit.

use std::io::Read;
use std::process::{Child, Command, Stdio};
#[cfg(unix)]
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, Receiver};
#[cfg(unix)]
use std::sync::Once;
use std::time::{Duration, Instant};

use crate::tool;

/// How many commands can run at a time.
pub const MOST_AT_ONCE: u16 = 64;
/// The most that is taken of what a command prints.
const MOST_OUTPUT: u64 = 4 << 20;
/// How long after its end a command's output may stay open.
const LINGER: Duration = Duration::from_secs(1);

/// Run `command` in a shell with `input` on its standard input, and return
/// what it printed. Its standard error is shown only as the reason it failed.
pub fn run(command: &str, input: &[u8], limit: Duration) -> Result<Vec<u8>, String> {
    let mut shell = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.arg("/C");
        c
    } else {
        let mut c = Command::new("sh");
        c.arg("-c");
        c
    };
    shell
        .arg(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        // A group of its own, so that what the shell starts is stopped too.
        use std::os::unix::process::CommandExt;
        shell.process_group(0);
    }
    let mut child = shell.spawn().map_err(|e| format!("cannot run it: {e}"))?;
    let (Some(to), Some(out), Some(err)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err("cannot talk to it".into());
    };
    let _running = Running::new(&child);
    tool::feed(to, input.to_vec());
    let printed = read_all(out);
    let said = read_all(err);
    let from = Instant::now();
    let status = wait(&mut child, limit)?;
    // Something it started and left running can hold its output open. That
    // is stopped as well.
    let printed = printed.recv_timeout(LINGER).or_else(|_| {
        stop_group(&child);
        printed.recv_timeout(limit.saturating_sub(from.elapsed()).max(LINGER))
    });
    let said = said.recv_timeout(LINGER).unwrap_or_default();
    let printed = printed.map_err(|_| "something it started keeps its output open")?;
    if printed.len() as u64 > MOST_OUTPUT {
        return Err(format!("it printed more than {MOST_OUTPUT} bytes"));
    }
    if !status.success() {
        let said = String::from_utf8_lossy(&said);
        let last = said.lines().rfind(|l| !l.trim().is_empty());
        return Err(match last {
            Some(l) => format!("{status}: {}", l.trim()),
            None => status.to_string(),
        });
    }
    Ok(printed)
}

/// The groups of the commands that run now, 0 where there is none.
#[cfg(unix)]
static GROUPS: [AtomicI32; MOST_AT_ONCE as usize] =
    [const { AtomicI32::new(0) }; MOST_AT_ONCE as usize];

/// While this lives, a signal that ends `tps` ends the command too. Ctrl-C
/// reaches only `tps` itself, since the command has a group of its own.
struct Running(Option<usize>);

impl Running {
    #[cfg(unix)]
    fn new(child: &Child) -> Self {
        static HANDLED: Once = Once::new();
        HANDLED.call_once(|| {
            for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                let to = end_all as extern "C" fn(libc::c_int) as libc::sighandler_t;
                // SAFETY: `end_all` calls only what a signal handler may.
                unsafe {
                    // Under `nohup` a hangup stays ignored.
                    if libc::signal(signal, to) == libc::SIG_IGN {
                        libc::signal(signal, libc::SIG_IGN);
                    }
                }
            }
        });
        let group = i32::try_from(child.id()).unwrap_or(0);
        let free = |g: &AtomicI32| {
            g.compare_exchange(0, group, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        };
        Running(GROUPS.iter().position(free))
    }

    #[cfg(not(unix))]
    fn new(_: &Child) -> Self {
        Running(None)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(i) = self.0 {
            GROUPS[i].store(0, Ordering::SeqCst);
        }
    }
}

#[cfg(unix)]
extern "C" fn end_all(signal: libc::c_int) {
    for g in &GROUPS {
        let group = g.load(Ordering::SeqCst);
        if group > 0 {
            // SAFETY: a group made in `run`, whose command has not ended.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
    }
    // SAFETY: both may be called here. `tps` then ends as it would have.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

/// Read a pipe to its end, or to just past the most that is taken.
fn read_all(from: impl Read + Send + 'static) -> Receiver<Vec<u8>> {
    let (send, received) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = from.take(MOST_OUTPUT + 1).read_to_end(&mut bytes);
        let _ = send.send(bytes);
    });
    received
}

fn wait(child: &mut Child, limit: Duration) -> Result<std::process::ExitStatus, String> {
    let from = Instant::now();
    let mut pause = Duration::from_millis(2);
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok(status);
        }
        if from.elapsed() > limit {
            stop(child);
            return Err(format!("stopped after {} seconds", limit.as_secs()));
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(100));
    }
}

fn stop(child: &mut Child) {
    stop_group(child);
    let _ = child.kill();
    let _ = child.wait();
}

fn stop_group(child: &Child) {
    #[cfg(unix)]
    if let Ok(group) = i32::try_from(child.id()) {
        // SAFETY: the group is the child's own, made in `run`. Its number is
        // not given out again while the child is not waited for, or while
        // something of the group still runs, which is when this is called.
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }
    #[cfg(not(unix))]
    let _ = child;
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn input_goes_in_and_output_comes_out() {
        let limit = Duration::from_secs(20);
        assert_eq!(run("tr a-z A-Z", b"boat", limit).unwrap(), b"BOAT");
        let large = vec![b'x'; 1 << 20];
        assert_eq!(run("cat", &large, limit).unwrap().len(), large.len());
        assert_eq!(run("echo ok", &large, limit).unwrap(), b"ok\n");
        let e = run("echo no model >&2; exit 3", b"", limit).unwrap_err();
        assert!(e.contains('3') && e.contains("no model"), "{e}");
    }

    #[test]
    fn what_takes_too_long_is_stopped_with_all_it_started() {
        let from = Instant::now();
        let e = run("sleep 30 | cat", b"", Duration::from_millis(200)).unwrap_err();
        assert!(e.contains("stopped"), "{e}");
        assert!(from.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn what_it_leaves_running_does_not_hold_it_up() {
        let from = Instant::now();
        let limit = Duration::from_secs(20);
        assert_eq!(run("sleep 30 & echo ok", b"", limit).unwrap(), b"ok\n");
        assert!(from.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn output_without_end_is_an_error() {
        let e = run("yes", b"", Duration::from_secs(20)).unwrap_err();
        assert!(e.contains("printed more"), "{e}");
    }
}
