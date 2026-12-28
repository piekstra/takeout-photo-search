//! What the names inside an export say: which files are photos and videos,
//! which sidecar belongs to which file, and the time in a camera's file name.

use std::collections::HashMap;
use std::sync::OnceLock;

use jiff::civil::DateTime;
use regex::Regex;

const PHOTO: &[&str] = &[
    "jpg", "jpeg", "jpe", "png", "heic", "heif", "avif", "webp", "gif", "bmp", "tif", "tiff",
    "dng", "cr2", "cr3", "crw", "nef", "nrw", "arw", "srf", "sr2", "orf", "raf", "rw2", "raw",
    "pef", "srw",
];
const VIDEO: &[&str] = &[
    "mp4", "mov", "m4v", "3gp", "3g2", "avi", "mkv", "webm", "mts", "m2ts", "mpg", "mpeg", "wmv",
    "mp",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Photo,
    Video,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Photo => "photo",
            Kind::Video => "video",
        }
    }
}

/// `photo.JPG` is `("photo", "jpg")`. Takeout adds `~2` after some
/// extensions (`x.MP~2`), which is not part of them.
pub fn split(name: &str) -> (&str, String) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => {
            let ext = ext.split('~').next().unwrap_or(ext);
            (stem, ext.to_ascii_lowercase())
        }
        _ => (name, String::new()),
    }
}

pub fn kind(name: &str) -> Option<Kind> {
    let (_, ext) = split(name);
    if PHOTO.contains(&ext.as_str()) {
        Some(Kind::Photo)
    } else if VIDEO.contains(&ext.as_str()) {
        Some(Kind::Video)
    } else {
        None
    }
}

fn regex(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("the pattern compiles"))
}

/// The number Takeout gives a second file of one name: `a(1)` is `("a", 1)`.
fn numbered(stem: &str) -> (&str, u32) {
    static R: OnceLock<Regex> = OnceLock::new();
    match regex(&R, r"^(.+)\((\d{1,4})\)$").captures(stem) {
        Some(c) => (
            c.get(1).map_or(stem, |m| m.as_str()),
            c[2].parse().unwrap_or(0),
        ),
        None => (stem, 0),
    }
}

/// The word Google Photos adds to the name of an edited copy, by language.
const EDITED: &[&str] = &[
    "-edited",
    "-bearbeitet",
    "-modifié",
    "-editado",
    "-editada",
    "-modificato",
    "-bewerkt",
    "-edytowane",
    "-redigerad",
    "-redigeret",
    "-redigert",
    "-muokattu",
    "-編集済み",
    "-수정됨",
];

/// The original's stem, when this names an edited copy.
pub fn edited_from(stem: &str) -> Option<&str> {
    let (stem, _) = numbered(stem);
    EDITED.iter().find_map(|e| stem.strip_suffix(e))
}

/// The media name a sidecar is for, as far as the sidecar's own name says,
/// and its number: `a.jpg.supplemental-metadata(1).json` is `("a.jpg", 1)`.
/// Older exports have `a.jpg.json`, `a.jpg(1).json` and `a(1).jpg.json`, and
/// long names are cut anywhere, also inside `.supplemental-metadata`.
pub fn sidecar_for(name: &str) -> (String, u32) {
    let stem = name.strip_suffix(".json").unwrap_or(name);
    let (stem, n) = numbered(stem);
    let whole = "supplemental-metadata";
    let base = match stem.rsplit_once('.') {
        Some((base, tail))
            if base.contains('.') && whole.starts_with(tail) && kind(stem).is_none() =>
        {
            base
        }
        _ => stem,
    };
    (base.to_string(), n)
}

/// One folder's sidecars, ready to be looked up by media name.
#[derive(Debug, Default)]
pub struct Sidecars {
    by_name: HashMap<(String, u32), usize>,
    by_title: HashMap<String, Vec<usize>>,
    /// Names cut short, longest first.
    cut: Vec<(String, u32, usize)>,
}

/// No name is cut shorter than this.
const SHORTEST_CUT: usize = 40;

impl Sidecars {
    /// `all` yields each sidecar's file name, its `title` and a number the
    /// caller knows it by.
    pub fn new<'a>(all: impl Iterator<Item = (&'a str, &'a str, usize)>) -> Self {
        let mut s = Sidecars::default();
        for (name, title, i) in all {
            let (base, n) = sidecar_for(name);
            s.by_title.entry(title.to_string()).or_default().push(i);
            if base.chars().count() >= SHORTEST_CUT {
                s.cut.push((base.clone(), n, i));
            }
            s.by_name.insert((base, n), i);
        }
        s.cut
            .sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.cmp(b)));
        s
    }

    /// The sidecar for a photo or video, or for the photo it was made from
    /// or belongs to: an edited copy, or the moving part of a live photo.
    pub fn find(&self, media: &str) -> Option<usize> {
        let (stem, _) = split(media);
        self.own(media)
            .or_else(|| {
                let original = edited_from(stem)?;
                let (_, n) = numbered(stem);
                let ext = &media[stem.len()..];
                self.lookup(&format!("{original}{ext}"), n)
            })
            .or_else(|| {
                if kind(media) != Some(Kind::Video) {
                    return None;
                }
                let (stem, n) = numbered(stem);
                ["HEIC", "heic", "JPG", "jpg", "JPEG", "jpeg", "MP.jpg"]
                    .iter()
                    .find_map(|e| self.lookup(&format!("{stem}.{e}"), n))
            })
    }

    fn own(&self, media: &str) -> Option<usize> {
        let (stem, _) = split(media);
        let ext = &media[stem.len()..];
        let (plain, n) = numbered(stem);
        self.lookup(&format!("{plain}{ext}"), n)
            .or_else(|| self.lookup(media, 0))
    }

    fn lookup(&self, name: &str, n: u32) -> Option<usize> {
        if let Some(i) = self.by_name.get(&(name.to_string(), n)) {
            return Some(*i);
        }
        // Both names can be cut, the sidecar's more than the photo's.
        if name.chars().count() >= SHORTEST_CUT {
            let cut = self
                .cut
                .iter()
                .find(|(base, m, _)| *m == n && name.starts_with(base.as_str()));
            if let Some((_, _, i)) = cut {
                return Some(*i);
            }
        }
        match self.by_title.get(name).map(Vec::as_slice) {
            Some([only]) if n == 0 => Some(*only),
            _ => None,
        }
    }
}

/// A time read from a file name.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NameTime {
    pub at: DateTime,
    /// Pixel phones write UTC in `PXL_` names; other cameras local time.
    pub utc: bool,
    /// Some names carry only a day.
    pub day_only: bool,
}

pub fn time(name: &str) -> Option<NameTime> {
    static FULL: OnceLock<Regex> = OnceLock::new();
    static DAY: OnceLock<Regex> = OnceLock::new();
    let number = |c: &regex::Captures, i: usize| c[i].parse::<i16>().ok();
    let civil = |y, mo: i16, d: i16, h: i16, mi: i16, s: i16| {
        DateTime::new(y, mo as i8, d as i8, h as i8, mi as i8, s as i8, 0).ok()
    };
    let full = regex(
        &FULL,
        r"(?:^|\D)((?:19|20)\d\d)[-_.]?(\d\d)[-_.]?(\d\d)(?:[-_. T]|[-_ ]at[-_ ])?(\d\d)[-_.]?(\d\d)[-_.]?(\d\d)",
    );
    if let Some(c) = full.captures(name) {
        let at = civil(
            number(&c, 1)?,
            number(&c, 2)?,
            number(&c, 3)?,
            number(&c, 4)?,
            number(&c, 5)?,
            number(&c, 6)?,
        );
        if let Some(at) = at {
            return Some(NameTime {
                at,
                utc: name.starts_with("PXL_"),
                day_only: false,
            });
        }
    }
    let day = regex(
        &DAY,
        r"(?:^|\D)((?:19|20)\d\d)[-_.]?(\d\d)[-_.]?(\d\d)(?:\D|$)",
    );
    let c = day.captures(name)?;
    Some(NameTime {
        at: civil(number(&c, 1)?, number(&c, 2)?, number(&c, 3)?, 0, 0, 0)?,
        utc: false,
        day_only: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(sidecars: &[(&str, &str)], media: &str) -> Option<usize> {
        let all = sidecars.iter().enumerate().map(|(i, (n, t))| (*n, *t, i));
        Sidecars::new(all).find(media)
    }

    #[test]
    fn sidecars_match_by_name_and_number() {
        let folder = [
            ("a.jpg.supplemental-metadata.json", "a.jpg"),
            ("a.jpg.supplemental-metadata(1).json", "a.jpg"),
            ("b.jpg.json", "b.jpg"),
            ("b.jpg(2).json", "b.jpg"),
            ("c(1).png.json", "c(1).png"),
        ];
        assert_eq!(found(&folder, "a.jpg"), Some(0));
        assert_eq!(found(&folder, "a(1).jpg"), Some(1));
        assert_eq!(found(&folder, "a(2).jpg"), None);
        assert_eq!(found(&folder, "b.jpg"), Some(2));
        assert_eq!(found(&folder, "b(2).jpg"), Some(3));
        assert_eq!(found(&folder, "c(1).png"), Some(4));
        assert_eq!(found(&folder, "z.jpg"), None);
    }

    #[test]
    fn names_cut_short_still_match() {
        let long = "an-invented-name-that-goes-on-well-past-the-limit-of-old-exports.jpg";
        let cut = format!("{}.json", &long[..46]);
        assert_eq!(found(&[(&cut, long)], long), Some(0));
        let inside = "holiday-picture-0001.jpg.supplemental-met.json";
        assert_eq!(
            found(
                &[(inside, "holiday-picture-0001.jpg")],
                "holiday-picture-0001.jpg"
            ),
            Some(0)
        );
    }

    #[test]
    fn edited_copies_and_moving_parts_use_the_photos_sidecar() {
        let folder = [
            ("a.jpg.supplemental-metadata.json", "a.jpg"),
            ("a.jpg.supplemental-metadata(1).json", "a.jpg"),
            ("live.HEIC.supplemental-metadata.json", "live.HEIC"),
        ];
        assert_eq!(found(&folder, "a-edited.jpg"), Some(0));
        assert_eq!(found(&folder, "a-edited(1).jpg"), Some(1));
        assert_eq!(found(&folder, "a-bearbeitet.jpg"), Some(0));
        assert_eq!(found(&folder, "live.MP4"), Some(2));
        assert_eq!(found(&folder, "live.png"), None);
    }

    #[test]
    fn a_title_shared_by_two_sidecars_decides_nothing() {
        let folder = [("x1.json", "same.jpg"), ("x2.json", "same.jpg")];
        assert_eq!(found(&folder, "same.jpg"), None);
    }

    #[test]
    fn kinds_come_from_the_extension() {
        assert_eq!(kind("A.JPG"), Some(Kind::Photo));
        assert_eq!(kind("a.MP~2"), Some(Kind::Video));
        assert_eq!(kind("a.jpg.json"), None);
        assert_eq!(kind("noextension"), None);
    }

    #[test]
    fn times_in_names() {
        let at = |name: &str| time(name).map(|t| (t.at.to_string(), t.utc, t.day_only));
        let full = "2021-02-03T04:05:06".to_string();
        assert_eq!(
            at("IMG_20210203_040506.jpg"),
            Some((full.clone(), false, false))
        );
        assert_eq!(
            at("PXL_20210203_040506000.MP.jpg"),
            Some((full.clone(), true, false))
        );
        assert_eq!(
            at("Screenshot_2021-02-03-04-05-06.png"),
            Some((full, false, false))
        );
        assert_eq!(
            at("IMG-20210203-WA0001.jpg"),
            Some(("2021-02-03T00:00:00".into(), false, true))
        );
        assert_eq!(at("IMG_2021-13-03_040506.jpg"), None);
        assert_eq!(at("DSC00012.JPG"), None);
    }
}
