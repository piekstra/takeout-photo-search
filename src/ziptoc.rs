//! A zip's own table of contents, read from the file's end by byte range, and
//! one member's bytes. Handles zip64, which every export part over 4 GB uses.

use std::io::{self, Read, Write};

use flate2::read::DeflateDecoder;
use pk_cli_core::CliError;

use crate::source::{Archive, Span};

/// The end record is 22 bytes plus a comment of up to 64 KB; the zip64
/// locator and record sit just before it.
const TAIL: u64 = 22 + 65_535 + 20 + 56;
const LOCAL_HEADER: usize = 30;
/// A directory larger than this is not a photo export's.
const MAX_DIRECTORY: u64 = 1 << 30;

pub const STORED: u16 = 0;
pub const DEFLATED: u16 = 8;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub path: String,
    pub crc: u32,
    pub size: u64,
    pub packed: u64,
    pub method: u16,
    pub encrypted: bool,
    /// From this member's local header up to whatever follows its data.
    pub span: Span,
}

fn bad(archive: &Archive, why: &str) -> CliError {
    CliError::Other(format!("{} is not a readable zip: {why}", archive.name))
}

fn u16_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?).into())
}
fn u32_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?).into())
}
fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Every file in the archive, in the order their data lies.
pub fn entries(archive: &Archive) -> Result<Vec<Entry>, CliError> {
    let tail_from = archive.size.saturating_sub(TAIL);
    let tail = archive.read(Span {
        start: tail_from,
        end: archive.size,
    })?;
    let (start, len, count) = locate(archive, &tail, tail_from)?;
    let end = start.checked_add(len).filter(|e| *e <= archive.size);
    let Some(end) = end.filter(|_| len <= MAX_DIRECTORY) else {
        return Err(bad(archive, "its directory lies outside the file"));
    };
    let directory = if start >= tail_from {
        tail[(start - tail_from) as usize..(end - tail_from) as usize].to_vec()
    } else {
        archive.read(Span { start, end })?
    };
    parse(&directory, start, count).ok_or_else(|| bad(archive, "its directory is damaged"))
}

/// The directory's offset, length and number of entries.
fn locate(archive: &Archive, tail: &[u8], tail_from: u64) -> Result<(u64, u64, u64), CliError> {
    let at = (0..=tail.len().saturating_sub(22))
        .rev()
        .find(|&i| {
            tail[i..].starts_with(b"PK\x05\x06")
                && u16_at(tail, i + 20).is_some_and(|n| i + 22 + n as usize == tail.len())
        })
        .ok_or_else(|| bad(archive, "it has no end record; the file may be cut short"))?;
    let damaged = || bad(archive, "its end record is damaged");
    let count = u16_at(tail, at + 10).ok_or_else(damaged)?;
    let len = u32_at(tail, at + 12).ok_or_else(damaged)?;
    let start = u32_at(tail, at + 16).ok_or_else(damaged)?;
    let locator = at
        .checked_sub(20)
        .filter(|&l| tail[l..].starts_with(b"PK\x06\x07"));
    let Some(locator) = locator else {
        return Ok((start, len, count));
    };
    let record = u64_at(tail, locator + 8).ok_or_else(damaged)?;
    let record = match record.checked_sub(tail_from) {
        Some(i) => tail.get(i as usize..).unwrap_or_default().to_vec(),
        None => archive.read(Span {
            start: record,
            end: record.checked_add(56).ok_or_else(damaged)?,
        })?,
    };
    if !record.starts_with(b"PK\x06\x06") {
        return Err(damaged());
    }
    let field = |at| u64_at(&record, at).ok_or_else(damaged);
    Ok((field(48)?, field(40)?, field(32)?))
}

fn parse(directory: &[u8], directory_start: u64, count: u64) -> Option<Vec<Entry>> {
    let mut found = Vec::new();
    let mut at = 0;
    while directory[at..].starts_with(b"PK\x01\x02") {
        let d = &directory[at..];
        let (name, extra, comment) = (
            u16_at(d, 28)? as usize,
            u16_at(d, 30)? as usize,
            u16_at(d, 32)? as usize,
        );
        let path = String::from_utf8_lossy(d.get(46..46 + name)?).into_owned();
        let mut size = u32_at(d, 24)?;
        let mut packed = u32_at(d, 20)?;
        let mut offset = u32_at(d, 42)?;
        wide_fields(
            d.get(46 + name..46 + name + extra)?,
            [&mut size, &mut packed, &mut offset],
        )?;
        found.push(Entry {
            path,
            crc: u32_at(d, 16)? as u32,
            size,
            packed,
            method: u16_at(d, 10)? as u16,
            encrypted: u16_at(d, 8)? & 1 == 1,
            span: Span {
                start: offset,
                end: 0,
            },
        });
        at += 46 + name + extra + comment;
        if at > directory.len() {
            return None;
        }
    }
    if found.len() as u64 != count {
        return None;
    }
    found.sort_by_key(|e| e.span.start);
    let ends: Vec<u64> = found
        .iter()
        .skip(1)
        .map(|e| e.span.start)
        .chain([directory_start])
        .collect();
    for (e, end) in found.iter_mut().zip(ends) {
        e.span.end = end;
        let least = e.packed.checked_add(LOCAL_HEADER as u64)?;
        if end.checked_sub(e.span.start)? < least {
            return None;
        }
    }
    found.retain(|e| !e.path.ends_with('/'));
    Some(found)
}

const WIDE: u64 = u32::MAX as u64;

/// Zip64: a 32-bit field that is all ones has its value in extra field 1.
fn wide_fields(mut extra: &[u8], fields: [&mut u64; 3]) -> Option<()> {
    if fields.iter().all(|f| **f != WIDE) {
        return Some(());
    }
    while extra.len() >= 4 {
        let (id, len) = (u16_at(extra, 0)?, u16_at(extra, 2)? as usize);
        let body = extra.get(4..4 + len)?;
        if id == 1 {
            let mut at = 0;
            for f in fields {
                if *f == WIDE {
                    *f = u64_at(body, at)?;
                    at += 8;
                }
            }
            return Some(());
        }
        extra = &extra[4 + len..];
    }
    None
}

/// What unpacking one member needs to know.
#[derive(Debug, Clone, Copy)]
pub struct Packed {
    pub crc: u32,
    pub size: u64,
    pub packed: u64,
    pub method: u16,
}

/// Unpack one member from a reader placed at its local header, checking its
/// size and CRC-32. On an error, what was written so far is not to be used.
pub fn unpack(from: &mut dyn Read, member: Packed, to: &mut dyn Write) -> io::Result<()> {
    let wrong = |why: &str| io::Error::new(io::ErrorKind::InvalidData, why.to_string());
    let mut header = [0u8; LOCAL_HEADER];
    from.read_exact(&mut header)?;
    if !header.starts_with(b"PK\x03\x04") {
        return Err(wrong("no file starts at the recorded offset"));
    }
    let skip = u16_at(&header, 26).unwrap_or(0) + u16_at(&header, 28).unwrap_or(0);
    io::copy(&mut from.take(skip), &mut io::sink())?;
    let data = from.take(member.packed);
    let mut data: Box<dyn Read + '_> = match member.method {
        STORED => Box::new(data),
        DEFLATED => Box::new(DeflateDecoder::new(data)),
        m => return Err(wrong(&format!("compression method {m} is not supported"))),
    };
    let mut crc = flate2::Crc::new();
    let mut left = member.size;
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        let n = data.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        left = left
            .checked_sub(n as u64)
            .ok_or_else(|| wrong("it is longer than the zip says"))?;
        crc.update(&buffer[..n]);
        to.write_all(&buffer[..n])?;
    }
    if left != 0 {
        return Err(wrong("it is shorter than the zip says"));
    }
    if crc.sum() != member.crc {
        return Err(wrong("its checksum does not match"));
    }
    Ok(())
}

/// Whether an error of `unpack` is about what the zip holds, and not about
/// reading or writing it.
pub fn is_damage(e: &io::Error) -> bool {
    use io::ErrorKind::{InvalidData, InvalidInput, UnexpectedEof};
    matches!(e.kind(), InvalidData | InvalidInput | UnexpectedEof)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Cursor;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    /// A zip in a temporary file, listed as a source would list it.
    fn written(bytes: &[u8]) -> (tempfile::TempDir, Archive) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.zip");
        fs::write(&path, bytes).unwrap();
        let archive = crate::source::list(path.to_str().unwrap())
            .unwrap()
            .archives
            .remove(0);
        (dir, archive)
    }

    fn zip(files: &[(&str, &[u8])], large: bool, comment: &str) -> Vec<u8> {
        let mut z = ZipWriter::new(Cursor::new(Vec::new()));
        for (i, (name, bytes)) in files.iter().enumerate() {
            let method = [CompressionMethod::Stored, CompressionMethod::Deflated][i % 2];
            let options = SimpleFileOptions::default()
                .compression_method(method)
                .large_file(large);
            z.start_file(*name, options).unwrap();
            z.write_all(bytes).unwrap();
        }
        z.set_comment(comment.to_string()).unwrap();
        z.finish().unwrap().into_inner()
    }

    fn contents(archive: &Archive, e: &Entry) -> io::Result<Vec<u8>> {
        let bytes = archive.read(e.span).unwrap();
        let mut out = Vec::new();
        let member = Packed {
            crc: e.crc,
            size: e.size,
            packed: e.packed,
            method: e.method,
        };
        unpack(&mut bytes.as_slice(), member, &mut out).map(|()| out)
    }

    const FILES: &[(&str, &[u8])] = &[
        ("a/one.jpg", b"stored bytes"),
        ("a/two.json", b"{\"packed\": \"packed packed packed\"}"),
        ("empty", b""),
    ];

    #[test]
    fn every_member_is_found_and_unpacks() {
        for (large, comment) in [(false, ""), (true, "a comment PK\x05\x06 inside")] {
            let (_dir, archive) = written(&zip(FILES, large, comment));
            let found = entries(&archive).unwrap();
            assert_eq!(found.len(), FILES.len());
            for (e, (name, bytes)) in found.iter().zip(FILES) {
                assert_eq!(e.path, *name);
                assert_eq!(contents(&archive, e).unwrap(), *bytes);
            }
        }
    }

    /// The end of a zip64 archive as Takeout writes one: the 32-bit fields
    /// are all ones and the real values are in the wide records.
    #[test]
    fn a_zip64_directory_is_read() {
        let plain = zip(&[("a.jpg", b"stored bytes")], false, "");
        let end = plain.len() - 22;
        let len = u32_at(&plain, end + 12).unwrap();
        let start = u32_at(&plain, end + 16).unwrap() as usize;
        let mut out = plain[..start].to_vec();
        let mut entry = plain[start..end].to_vec();
        entry[42..46].copy_from_slice(&[0xff; 4]);
        entry[30..32].copy_from_slice(&12u16.to_le_bytes());
        entry.extend([1, 0, 8, 0]);
        entry.extend(0u64.to_le_bytes());
        assert_eq!(len + 12, entry.len() as u64, "the entry had no extra field");
        out.extend(&entry);
        let record = out.len() as u64;
        out.extend(b"PK\x06\x06");
        out.extend([0u8; 20]);
        for v in [1, 1, entry.len() as u64, start as u64] {
            out.extend(v.to_le_bytes());
        }
        out.extend(b"PK\x06\x07\0\0\0\0");
        out.extend(record.to_le_bytes());
        out.extend([1, 0, 0, 0]);
        out.extend(b"PK\x05\x06\0\0\0\0\xff\xff\xff\xff");
        out.extend([0xff; 8]);
        out.extend([0, 0]);
        let (_dir, archive) = written(&out);
        let found = entries(&archive).unwrap();
        assert_eq!(contents(&archive, &found[0]).unwrap(), b"stored bytes");
    }

    /// A directory longer than the tail that is read first.
    #[test]
    fn a_long_directory_is_read_on_its_own() {
        let names: Vec<String> = (0..1500).map(|i| format!("{i:0>60}.jpg")).collect();
        let files: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
        let bytes = zip(&files, false, "");
        assert!(u32_at(&bytes, bytes.len() - 10).unwrap() > TAIL);
        let (_dir, archive) = written(&bytes);
        assert_eq!(entries(&archive).unwrap().len(), names.len());
    }

    #[test]
    fn a_directory_that_does_not_add_up_is_an_error() {
        let good = zip(FILES, false, "");
        let end = good.len() - 22;
        let start = u32_at(&good, end + 16).unwrap() as usize;
        type Edit = (&'static str, usize, &'static [u8]);
        let edits: [Edit; 4] = [
            ("one entry more than there are", end + 10, &[4]),
            (
                "a directory past the end",
                end + 16,
                &[0xff, 0xff, 0xff, 0x7f],
            ),
            ("a wide size without its value", start + 20, &[0xff; 4]),
            ("data longer than its place", start + 20, &[0xff, 0xff]),
        ];
        for (what, at, new) in edits {
            let mut bytes = good.clone();
            bytes[at..at + new.len()].copy_from_slice(new);
            let (_dir, archive) = written(&bytes);
            assert!(entries(&archive).is_err(), "{what}");
        }
        // A zip64 locator that points past every file.
        let mut bytes = good[..end].to_vec();
        bytes.extend(b"PK\x06\x07\0\0\0\0");
        bytes.extend([0xff; 8]);
        bytes.extend([1, 0, 0, 0]);
        bytes.extend(&good[end..]);
        let (_dir, archive) = written(&bytes);
        assert!(entries(&archive).is_err());
    }

    #[test]
    fn a_member_that_is_not_what_the_directory_says_is_an_error() {
        let (_dir, archive) = written(&zip(FILES, false, ""));
        let e = &entries(&archive).unwrap()[0];
        let bytes = archive.read(e.span).unwrap();
        let right = Packed {
            crc: e.crc,
            size: e.size,
            packed: e.packed,
            method: e.method,
        };
        let why = |bytes: &[u8], member| {
            unpack(&mut &bytes[..], member, &mut Vec::new())
                .unwrap_err()
                .to_string()
        };
        assert!(why(
            &bytes,
            Packed {
                method: 99,
                ..right
            }
        )
        .contains("method 99"));
        assert!(why(&bytes, Packed { size: 5, ..right }).contains("longer"));
        assert!(why(&bytes, Packed { size: 50, ..right }).contains("shorter"));
        assert!(why(&bytes[1..], right).contains("offset"));
        assert!(why(&bytes[..40], right).contains("shorter"));
    }

    #[test]
    fn damage_is_an_error() {
        let good = zip(FILES, false, "");
        let (_dir, cut) = written(&good[..good.len() - 30]);
        assert!(entries(&cut).is_err());
        let (_dir, none) = written(b"not a zip");
        assert!(entries(&none).is_err());
        let mut flipped = good.clone();
        let at = good.windows(6).position(|w| w == b"stored").unwrap();
        flipped[at] ^= 1;
        let (_dir, archive) = written(&flipped);
        let first = &entries(&archive).unwrap()[0];
        let e = contents(&archive, first).unwrap_err();
        assert!(e.to_string().contains("checksum"), "{e}");
    }
}
