//! `tps models`: the models for kinds of sound, downloaded on request, each
//! from a fixed revision and checked against its known checksum.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use pk_cli_core::{output, CliError};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::cli::ModelName;

pub struct Model {
    pub name: &'static str,
    pub what: &'static str,
    /// Kept with what it finds.
    pub label: &'static str,
    pub license: &'static str,
    url: &'static str,
    bytes: u64,
    sha256: &'static str,
}

pub const KINDS: Model = Model {
    name: "kinds",
    what: "527 kinds of sound: speech, laughter, music, barking, birds, …",
    label: "ced-mini",
    license: "Apache-2.0",
    url: "https://huggingface.co/mispeech/ced-mini/resolve/26c3ebcae85d4330f4fc26763f029539a3afcda0/model.onnx",
    bytes: 10_890_069,
    sha256: "2a86374dbe1fa03e96b0acf6a02618ac71852d12aa3d72a030b062ff1e5c5434",
};

pub const SPECIES: Model = Model {
    name: "species",
    what: "about 14,600 species, most of them birds, by their calls",
    label: "perch-v2",
    license: "Apache-2.0",
    url: "https://huggingface.co/RobertEcker/earshot-perch-v2/resolve/f40fad73009abe7af8cf89fb06366b44515d6e04/perch_v2_fp16.onnx",
    bytes: 206_872_186,
    sha256: "50fc2b2d0cabc4653999e81e2d69857fd369becad32e3f7d54d453b9279a618b",
};

const ALL: [&Model; 2] = [&KINDS, &SPECIES];

impl Model {
    pub fn path(&self, library: &Path) -> PathBuf {
        library.join("models").join(format!("{}.onnx", self.label))
    }

    /// Its file, or how to get it.
    pub fn there(&self, library: &Path) -> Result<PathBuf, CliError> {
        let path = self.path(library);
        if path.is_file() {
            return Ok(path);
        }
        Err(
            CliError::NotFound(format!("the model for {} is not downloaded", self.name))
                .with_remedy(format!(
                    "get it with `tps models get {}` ({} MB)",
                    self.name,
                    self.bytes / 1_000_000
                )),
        )
    }
}

pub fn list(library: &Path, json: bool) {
    let rows: Vec<Value> = ALL
        .iter()
        .map(|m| {
            json!({
                "name": m.name,
                "what": m.what,
                "model": m.label,
                "license": m.license,
                "megabytes": m.bytes / 1_000_000,
                "downloaded": m.path(library).is_file(),
            })
        })
        .collect();
    let columns = ["name", "megabytes", "downloaded", "license", "what"];
    output::emit_list(json, "model", rows, &columns);
}

pub fn get(library: &Path, which: ModelName, json: bool, quiet: bool) -> Result<(), CliError> {
    let model = match which {
        ModelName::Kinds => &KINDS,
        ModelName::Species => &SPECIES,
    };
    let to = model.path(library);
    let new = !to.is_file();
    if new {
        if !quiet {
            eprintln!(
                "downloading {} MB from huggingface.co",
                model.bytes / 1_000_000
            );
        }
        download(model, &to)?;
    }
    output::emit(
        json,
        "model-file",
        json!({"name": model.name, "path": to.display().to_string(), "new": new}),
        |v| println!("{}", output::scalar(&v["path"])),
    );
    Ok(())
}

fn download(model: &Model, to: &Path) -> Result<(), CliError> {
    let failed = |e: &dyn std::fmt::Display| {
        CliError::Upstream(format!("downloading the model for {}: {e}", model.name))
    };
    let mut from = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        // For each read, not for all of it: a download that stalls ends.
        .timeout(Duration::from_secs(60))
        .build()
        .and_then(|c| c.get(model.url).send())
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|e| failed(&e))?;
    let folder = to.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(folder).map_err(|e| failed(&e))?;
    // A file of its own, also when two runs download at once.
    let mut part = tempfile::NamedTempFile::new_in(folder).map_err(|e| failed(&e))?;
    checked(&mut from, part.as_file_mut(), model.sha256).map_err(|e| failed(&e))?;
    part.persist(to).map(|_| ()).map_err(|e| failed(&e))
}

/// Copy, and fail when the bytes are not the ones expected.
fn checked(from: &mut dyn Read, mut to: impl Write, sha256: &str) -> Result<(), String> {
    let mut sum = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        match from.read(&mut buffer).map_err(|e| e.to_string())? {
            0 => break,
            n => {
                sum.update(&buffer[..n]);
                to.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
            }
        }
    }
    to.flush().map_err(|e| e.to_string())?;
    let sum: String = sum.finalize().iter().map(|b| format!("{b:02x}")).collect();
    match sum == sha256 {
        true => Ok(()),
        false => Err(format!("its checksum is {sum}, not {sha256}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_must_be_what_was_expected() {
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let mut out = Vec::new();
        assert!(checked(&mut &b"abc"[..], &mut out, abc).is_ok());
        assert_eq!(out, b"abc");
        assert!(checked(&mut &b"abd"[..], &mut Vec::new(), abc).is_err());
        for m in ALL {
            assert_eq!(m.sha256.len(), 64);
            assert!(m.url.contains("/resolve/") && !m.url.contains("/main/"));
        }
    }
}
