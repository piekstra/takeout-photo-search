//! `describe` with invented commands, and `import`.
#![cfg(unix)]

mod support;

use std::fs;
use std::io::Cursor;

use image::{ImageFormat, Rgb, RgbImage};
use support::{Env, YEAR};

fn env() -> Env {
    let e = Env::new();
    let photo = |shade: u8| {
        let mut out = Cursor::new(Vec::new());
        RgbImage::from_pixel(64, 48, Rgb([shade; 3]))
            .write_to(&mut out, ImageFormat::Png)
            .unwrap();
        out.into_inner()
    };
    let files: Vec<_> = (0..4u8)
        .map(|i| (format!("{YEAR}/IMG_20210203_12000{i}.png"), photo(i * 50)))
        .collect();
    e.zip("takeout-001.zip", &files);
    e.index();
    e
}

fn scanned() -> Env {
    let e = env();
    e.tps(&["--json", "scan"]).json();
    e
}

#[test]
fn what_the_command_says_is_found() {
    let e = scanned();
    let command = "python3 -c 'import json,sys,os
r = json.load(sys.stdin)
assert r[\"schema\"] == \"describe-request/v1\" and \"visible\" in r[\"prompt\"]
print(\"Two geese on a frozen pond\", os.path.getsize(r[\"images\"][0][\"path\"]))'";
    let args = [
        "--json",
        "describe",
        "--command",
        command,
        "--model",
        "invented-1",
    ];
    let v = e.tps(&[&args[..], &["--limit", "3"]].concat()).json();
    assert_eq!((&v["described"], &v["left"]), (&3.into(), &1.into()));
    assert_eq!(e.tps(&args).json()["described"], 1);
    assert_eq!(e.tps(&args).json()["described"], 0);

    let v = e
        .tps(&["--json", "search", "--seen", "frozen ponds"])
        .json();
    assert_eq!(v["total"], 4);
    assert_eq!(v["items"][0]["matches"][0]["source"], "seen");
    let id = v["items"][0]["id"].as_str().unwrap();
    let v = e.tps(&["--json", "show", id]).json();
    assert_eq!(v["seen"][0]["model"], "invented-1");
    assert_eq!(e.tps(&["--json", "status"]).json()["done_describe"], 4);
}

#[test]
fn a_command_that_does_not_work_is_not_run_for_every_photo() {
    let e = scanned();
    let ran = e.tps(&[
        "--json",
        "describe",
        "--command",
        "exit 7",
        "--give-up",
        "2",
    ]);
    assert_eq!(ran.code, 1);
    let v: serde_json::Value = serde_json::from_str(&ran.stdout).unwrap();
    assert_eq!((&v["failed"], &v["left"]), (&0.into(), &4.into()));

    let works = ["--json", "describe", "--command", "echo A pond."];
    // None of it was the photos' fault.
    assert_eq!(e.tps(&works).json()["described"], 4);
}

#[test]
fn what_failed_is_left_until_asked_for_and_loses_nothing() {
    let e = scanned();
    let ids: Vec<String> = e
        .tps(&["search", "--ids"])
        .stdout
        .lines()
        .map(Into::into)
        .collect();
    let but_first = format!("if grep -q {}; then exit 7; fi; echo A pond.", ids[0]);
    let run = |command: &str, more: &[&str]| {
        e.tps(&[&["--json", "describe", "--command", command], more].concat())
    };
    let v = run(&but_first, &["--jobs", "2"]).partial();
    assert_eq!((&v["described"], &v["failed"]), (&3.into(), &1.into()));
    assert_eq!(run("echo A lake.", &[]).json()["described"], 0);
    let v = run("echo A lake.", &["--retry-failed"]).json();
    assert_eq!(v["described"], 1);
    // One that ends at once, with more input than a pipe holds.
    let prompt = e.root.path().join("long.txt");
    fs::write(&prompt, "x".repeat(1 << 20)).unwrap();
    let long = [
        "--again",
        "--limit",
        "1",
        "--prompt-file",
        prompt.to_str().unwrap(),
    ];
    assert_eq!(run("exit 7", &long).partial()["left"], 3);
    // A failure keeps what an earlier run said.
    run("sleep 30", &["--again", "--limit", "1", "--timeout", "1"]).partial();
    let seen = |words: &str| e.tps(&["--json", "search", "--seen", words]).json()["total"].clone();
    assert_eq!((seen("pond"), seen("lake")), (3.into(), 1.into()));
}

#[test]
fn a_plan_runs_nothing_and_shows_the_prompt() {
    let e = scanned();
    e.tps(&[
        "--json",
        "moments",
        "--seconds",
        "60",
        "--look-distance",
        "64",
    ])
    .json();
    let prompt = e.root.path().join("prompt.txt");
    fs::write(&prompt, "Name the birds.").unwrap();
    let marker = e.root.path().join("ran");
    let v = e
        .tps(&[
            "--json",
            "describe",
            "--dry-run",
            "--one-per-moment",
            "--command",
            &format!("touch {}", marker.display()),
            "--prompt-file",
            prompt.to_str().unwrap(),
        ])
        .json();
    assert_eq!(v["items"], 1);
    assert_eq!(v["first"]["prompt"], "Name the birds.");
    assert!(!marker.exists());
}

#[test]
fn without_small_copies_there_is_nothing_to_describe() {
    let e = env();
    let v = e.tps(&["--json", "describe", "--command", "false"]).json();
    assert_eq!(
        (&v["failed"], &v["without_picture"]),
        (&0.into(), &4.into())
    );
}

#[test]
fn texts_made_elsewhere_are_taken_in_and_replace_the_earlier() {
    let e = env();
    let file = e.root.path().join("texts.jsonl");
    let line = |text: &str, path: &str| {
        serde_json::json!({
            "archive": "takeout-001.zip", "path": path, "source": "said",
            "text": text, "start_s": 2.5, "end_s": 4.0,
        })
        .to_string()
    };
    let first = format!("{YEAR}/IMG_20210203_120000.png");
    let import = |lines: &[String]| {
        fs::write(&file, lines.join("\n")).unwrap();
        e.tps(&["--json", "import", file.to_str().unwrap()])
    };
    let v = import(&[line("mind the step", &first), line("x", "no/such.png")]).json();
    assert_eq!((&v["items"], &v["unknown"]), (&1.into(), &1.into()));
    let v = e
        .tps(&["--json", "search", "--said", "mind the step"])
        .json();
    assert_eq!(v["items"][0]["matches"][0]["start_s"], 2.5);

    import(&[line("welcome aboard", &first)]).json();
    let total = |words: &str| e.tps(&["--json", "search", "--said", words]).json()["total"].clone();
    assert_eq!((total("step"), total("aboard")), (0.into(), 1.into()));
    assert_eq!(import(&["{\"source\": \"smelt\"}".into()]).code, 2);
    let nowhere = "{\"source\": \"said\", \"text\": \"x\"}";
    assert_eq!(import(&[nowhere.into()]).code, 2);

    // By id, from standard input, and first only to see.
    let id = e.tps(&["search", "--ids", "--said", "aboard"]).stdout;
    let by_id = serde_json::json!({"id": id.trim(), "source": "said", "text": "all ashore"});
    for (args, now) in [
        (&["--json", "import", "-", "--dry-run"][..], 0),
        (&["--json", "import", "-"], 1),
    ] {
        let v = e.tps_reading(&by_id.to_string(), args).json();
        assert_eq!(
            (&v["items"], &v["replaced"]["said"]),
            (&1.into(), &1.into())
        );
        assert_eq!(total("ashore"), now);
    }
}

#[test]
fn texts_that_are_there_can_be_kept() {
    let e = scanned();
    let run = ["--json", "describe", "--command", "echo a gull"];
    e.tps(&run).json();
    let ids = e.tps(&["search", "--ids"]).stdout;
    let line = format!(
        "{{\"id\": \"{}\", \"source\": \"seen\", \"text\": \"a kite\"}}",
        ids.lines().next().unwrap()
    );
    let import = |more: &[&str]| {
        let args = [&["--json", "import", "-"], more].concat();
        e.tps_reading(&line, &args).json()
    };
    let v = import(&["--keep-existing"]);
    assert_eq!((&v["items"], &v["kept"]), (&0.into(), &1.into()));
    assert_eq!(v["replaced"]["seen"], 0);
    let v = import(&[]);
    assert_eq!(
        (&v["items"], &v["replaced"]["seen"]),
        (&1.into(), &1.into())
    );
}

#[test]
fn an_interrupt_ends_the_command_too() {
    let e = scanned();
    let pid = e.root.path().join("pid");
    let command = format!(
        "echo $$ > '{0}.part'; mv '{0}.part' '{0}'; sleep 60",
        pid.display()
    );
    let mut tps = std::process::Command::new(env!("CARGO_BIN_EXE_tps"))
        .env("TPS_LIBRARY", e.root.path().join("library"))
        .args(["describe", "--command", &command])
        .spawn()
        .unwrap();
    let within_10_s = |done: &dyn Fn() -> bool| {
        (0..200).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            done()
        })
    };
    assert!(within_10_s(&|| pid.exists()));
    let group: i32 = fs::read_to_string(&pid).unwrap().trim().parse().unwrap();
    let of_tps = i32::try_from(tps.id()).unwrap();
    // SAFETY: signals to processes this test started.
    unsafe { libc::kill(of_tps, libc::SIGINT) };
    let status = tps.wait().unwrap();
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(libc::SIGINT)
    );
    assert!(within_10_s(&|| unsafe { libc::killpg(group, 0) } != 0));
}

#[test]
fn a_limit_of_nothing_is_refused() {
    let e = env();
    for flag in ["--jobs", "--give-up", "--timeout"] {
        assert_eq!(e.tps(&["describe", "--command", "true", flag, "0"]).code, 2);
    }
}
