//! An invented export in a temporary folder, and `tps` run on it with its own
//! library.
#![allow(dead_code)] // each test file uses its own part

use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

pub const YEAR: &str = "Takeout/Google Photos/Photos from 2021";
pub const ALBUM: &str = "Takeout/Google Photos/Harbour_ a day out";

pub struct Env {
    pub root: TempDir,
}

pub struct Ran {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Ran {
    /// The one JSON document of a run that succeeded.
    pub fn json(&self) -> Value {
        assert_eq!(self.code, 0, "{}\n{}", self.stdout, self.stderr);
        self.document()
    }

    /// The same of a run that did only a part, which is exit 1.
    pub fn partial(&self) -> Value {
        assert_eq!(self.code, 1, "{}\n{}", self.stdout, self.stderr);
        self.document()
    }

    pub fn document(&self) -> Value {
        serde_json::from_str(&self.stdout).expect("one JSON document")
    }
}

pub fn fixture(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    fs::read(path).expect("the fixture is there")
}

impl Env {
    pub fn new() -> Self {
        let root = tempfile::tempdir().expect("a temporary folder");
        fs::create_dir(root.path().join("export")).unwrap();
        Env { root }
    }

    pub fn export(&self) -> PathBuf {
        self.root.path().join("export")
    }

    /// Write one zip of the export. Photos are stored and JSON is compressed,
    /// so both ways are read.
    pub fn zip(&self, name: &str, files: &[(String, Vec<u8>)]) {
        let mut z = ZipWriter::new(File::create(self.export().join(name)).unwrap());
        for (path, bytes) in files {
            let method = if path.ends_with(".json") {
                CompressionMethod::Deflated
            } else {
                CompressionMethod::Stored
            };
            z.start_file(
                path.as_str(),
                SimpleFileOptions::default().compression_method(method),
            )
            .unwrap();
            z.write_all(bytes).unwrap();
        }
        z.finish().unwrap();
    }

    pub fn tps(&self, args: &[&str]) -> Ran {
        self.tps_with(&[], args)
    }

    pub fn tps_with(&self, env: &[(&str, &str)], args: &[&str]) -> Ran {
        let out = Command::cargo_bin("tps")
            .expect("the binary builds")
            .env("HOME", self.root.path())
            .env_remove("XDG_DATA_HOME")
            .env("TPS_LIBRARY", self.root.path().join("library"))
            .envs(env.iter().copied())
            .args(args)
            .output()
            .expect("the binary runs");
        Ran {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// With `input` on standard input.
    pub fn tps_reading(&self, input: &str, args: &[&str]) -> Ran {
        let out = Command::cargo_bin("tps")
            .expect("the binary builds")
            .env("TPS_LIBRARY", self.root.path().join("library"))
            .args(args)
            .write_stdin(input)
            .output()
            .expect("the binary runs");
        Ran {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    pub fn index(&self) -> Value {
        let export = self.export();
        self.tps(&["--json", "index", export.to_str().unwrap()])
            .json()
    }
}

/// A sidecar like the fixture, with fields replaced: `(JSON pointer, value)`.
pub fn sidecar(changes: &[(&str, Value)]) -> Vec<u8> {
    let mut v: Value = serde_json::from_slice(&fixture("photo-with-position.json")).unwrap();
    for (pointer, value) in changes {
        *v.pointer_mut(pointer).expect("the fixture has the field") = value.clone();
    }
    serde_json::to_vec(&v).unwrap()
}
