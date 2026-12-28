//! Kinds of sound and species by their calls, with models that run on this
//! machine. Both listen to pieces of five seconds.

use std::io::Read;
use std::path::Path;

use flate2::read::GzDecoder;
use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;

use crate::models;
use crate::sound::{Loud, Wav};
use crate::texts::Piece;

/// The kinds model's classes, in its order: the names of AudioSet, from the
/// model's own configuration.
static KINDS: &str = include_str!("../assets/sounds.txt");
/// The species model's classes with their English names
/// (`scripts/build_species.py`).
static SPECIES: &[u8] = include_bytes!("../assets/species.tsv.gz");

const PIECE_S: f64 = 5.0;
/// A last piece shorter than this says little.
const LEAST_S: f64 = 0.5;
pub const KINDS_RATE: u32 = 16_000;
pub const SPECIES_RATE: u32 = 32_000;

/// Kinds that may be a call the species model knows. It always names some
/// species, so it is asked only where one of these is likely.
const CALLS: &[&str] = &[
    "Bird",
    "Bird vocalization",
    "Chirp",
    "Squawk",
    "Pigeon",
    "Coo",
    "Crow",
    "Caw",
    "Owl",
    "Hoot",
    "Chicken",
    "Cluck",
    "Crowing",
    "Turkey",
    "Gobble",
    "Duck",
    "Quack",
    "Goose",
    "Honk",
    "Fowl",
    "Frog",
    "Croak",
    "Wild animals",
];
const LIKELY: f32 = 0.15;

/// Classes that say there is nothing to say.
const LEFT_OUT: &[&str] = &["Silence"];

fn species() -> Result<Vec<String>, String> {
    let mut text = String::new();
    GzDecoder::new(SPECIES)
        .read_to_string(&mut text)
        .map_err(|e| format!("the table of species in this tps is damaged: {e}"))?;
    Ok(text.lines().map(species_name).collect())
}

/// `Antigone canadensis<TAB>sandhill crane` as `Sandhill crane (Antigone
/// canadensis)`; a class that is no species as it is.
fn species_name(line: &str) -> String {
    let (latin, english) = line.split_once('\t').unwrap_or((line, ""));
    let mut letters = english.chars();
    match letters.next() {
        Some(first) => format!("{}{} ({latin})", first.to_uppercase(), letters.as_str()),
        None => latin.replace('_', " "),
    }
}

/// A model that scores each of its classes for a piece of sound.
struct Ear {
    session: Session,
}

impl Ear {
    fn new(on: &Environment, model: &Path, threads: usize) -> Result<Self, String> {
        let session = Session::builder(on)
            .map_err(|e| e.to_string())?
            .with_intra_threads(threads)
            .map_err(|e| e.to_string())?
            .commit_from_file(model)
            .map_err(|e| {
                format!(
                    "{}: {e}; `tps models get` replaces a damaged file",
                    model.display()
                )
            })?;
        Ok(Ear { session })
    }

    /// The model's output that has one number for each of `classes`.
    fn hear(&mut self, piece: Vec<f32>, classes: usize) -> Result<Vec<f32>, String> {
        let input =
            Tensor::from_array(([1usize, piece.len()], piece)).map_err(|e| e.to_string())?;
        let out = self
            .session
            .run(ort::inputs![input])
            .map_err(|e| e.to_string())?;
        out.iter()
            .filter_map(|(_, v)| v.try_extract_tensor::<f32>().ok().map(|(_, d)| d.to_vec()))
            .find(|d| d.len() == classes)
            .ok_or_else(|| format!("the model has no output of {classes} classes"))
    }
}

/// What each model heard in a video. One can fail without the other.
pub struct Heard {
    pub kinds: Vec<Piece>,
    pub species: Result<Vec<Piece>, String>,
}

pub struct Ears {
    kinds: Ear,
    /// With the names of its classes.
    species: Option<(Ear, Vec<String>)>,
    /// From which score on something counts as heard.
    kind_score: f32,
    species_score: f32,
}

impl Ears {
    pub fn new(
        kinds: &Path,
        species: Option<&Path>,
        scores: (f32, f32),
        threads: usize,
    ) -> Result<Self, String> {
        let on = ort::init()
            .with_name("tps")
            .with_telemetry(false)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Ears {
            kinds: Ear::new(&on, kinds, threads)?,
            species: species
                .map(|p| Ok::<_, String>((Ear::new(&on, p, threads)?, self::species()?)))
                .transpose()?,
            kind_score: scores.0,
            species_score: scores.1,
        })
    }

    /// What is heard in the loud parts of a video. `wav` is at `KINDS_RATE`;
    /// `finer` gives a part of it at `SPECIES_RATE`, by its start and length.
    pub fn listen(
        &mut self,
        wav: &mut Wav,
        loud: &[Loud],
        with_species: bool,
        finer: impl Fn(f64, f64) -> Result<Vec<f32>, String>,
    ) -> Result<Heard, String> {
        let names: Vec<&str> = KINDS.lines().collect();
        let mut kinds = Vec::new();
        let mut calls = Vec::new();
        for start_s in starts(wav.length_s(), loud) {
            let mut piece = wav.part(start_s, PIECE_S)?;
            let end_s = start_s + piece.len() as f64 / f64::from(KINDS_RATE);
            piece.resize((PIECE_S * f64::from(KINDS_RATE)) as usize, 0.0);
            let scores = self.kinds.hear(piece, names.len())?;
            let call = names.iter().zip(&scores);
            if call
                .into_iter()
                .any(|(n, s)| *s >= LIKELY && CALLS.contains(n))
            {
                calls.push((start_s, end_s));
            }
            for (i, score) in scores.into_iter().enumerate() {
                if score >= self.kind_score && !LEFT_OUT.contains(&names[i]) {
                    kinds.push((i, start_s, end_s, score));
                }
            }
        }
        Ok(Heard {
            kinds: joined(kinds, |i| names[i].to_string(), models::KINDS.label),
            species: match with_species {
                true => self.name_calls(&calls, finer),
                false => Ok(Vec::new()),
            },
        })
    }

    fn name_calls(
        &mut self,
        calls: &[(f64, f64)],
        finer: impl Fn(f64, f64) -> Result<Vec<f32>, String>,
    ) -> Result<Vec<Piece>, String> {
        let Some((ear, names)) = &mut self.species else {
            return Ok(Vec::new());
        };
        let mut found = Vec::new();
        for &(start_s, end_s) in calls {
            let mut piece = finer(start_s, PIECE_S)?;
            piece.resize((PIECE_S * f64::from(SPECIES_RATE)) as usize, 0.0);
            let scores = shares(&ear.hear(piece, names.len())?);
            for (i, score) in scores.into_iter().enumerate() {
                if score >= self.species_score {
                    found.push((i, start_s, end_s, score));
                }
            }
        }
        let label = models::SPECIES.label;
        Ok(joined(found, |i| names[i].clone(), label))
    }
}

/// Where pieces start that have something loud in them.
fn starts(length_s: f64, loud: &[Loud]) -> Vec<f64> {
    (0..)
        .map(|i| f64::from(i) * PIECE_S)
        .take_while(|s| *s == 0.0 || length_s - s >= LEAST_S)
        .filter(|s| loud.iter().any(|l| l.start_s < s + PIECE_S && l.end_s > *s))
        .collect()
}

/// Scores that add up to 1 over all classes.
fn shares(raw: &[f32]) -> Vec<f32> {
    let most = raw.iter().copied().fold(f32::MIN, f32::max);
    let all: Vec<f32> = raw.iter().map(|r| (r - most).exp()).collect();
    let sum: f32 = all.iter().sum();
    all.into_iter().map(|a| a / sum).collect()
}

/// One text for each stretch in which a class is heard on and on, with its
/// highest score.
fn joined(
    mut heard: Vec<(usize, f64, f64, f32)>,
    name: impl Fn(usize) -> String,
    model: &str,
) -> Vec<Piece> {
    heard.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut out: Vec<(usize, f64, f64, f32)> = Vec::new();
    for h in heard {
        match out.last_mut() {
            Some(o) if o.0 == h.0 && h.1 - o.2 < LEAST_S => {
                o.2 = h.2;
                o.3 = o.3.max(h.3);
            }
            _ => out.push(h),
        }
    }
    out.into_iter()
        .map(|(class, start_s, end_s, score)| Piece {
            text: name(class),
            start_s: Some(start_s),
            end_s: Some((end_s * 100.0).round() / 100.0),
            score: Some((f64::from(score) * 100.0).round() / 100.0),
            model: Some(model.to_string()),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_class_names_are_whole() {
        let kinds: Vec<&str> = KINDS.lines().collect();
        assert_eq!(kinds.len(), 527);
        for known in CALLS.iter().chain(LEFT_OUT) {
            assert!(kinds.contains(known), "{known}");
        }
        let species = species().unwrap();
        assert_eq!(species.len(), 14_795);
        let crane = "Sandhill Crane (Antigone canadensis)";
        assert!(species.iter().any(|n| n == crane));
        assert_eq!(
            species_name("Strix aluco\ttawny owl"),
            "Tawny owl (Strix aluco)"
        );
        assert_eq!(species_name("Water_tap\t"), "Water tap");
    }

    #[test]
    fn only_loud_pieces_are_listened_to() {
        let loud = |start_s, end_s| Loud {
            start_s,
            end_s,
            peak_db: -20.0,
        };
        assert_eq!(
            starts(21.0, &[loud(4.0, 5.5), loud(16.0, 17.0)]),
            [0.0, 5.0, 15.0]
        );
        assert_eq!(starts(10.2, &[loud(0.0, 10.2)]), [0.0, 5.0]);
        assert_eq!(starts(0.3, &[loud(0.0, 0.3)]), [0.0]);
    }

    #[test]
    fn what_goes_on_is_one_text() {
        let heard = vec![
            (1, 0.0, 5.0, 0.4),
            (0, 0.0, 5.0, 0.9),
            (1, 5.0, 10.0, 0.75),
            (1, 15.0, 17.0, 0.5),
        ];
        let found: Vec<_> = joined(heard, |i| ["Bark", "Rain"][i].into(), "m")
            .into_iter()
            .map(|p| (p.text, p.start_s, p.end_s, p.score))
            .collect();
        let some = |t: &str, a, b, s| (t.to_string(), Some(a), Some(b), Some(s));
        assert_eq!(
            found,
            [
                some("Bark", 0.0, 5.0, 0.9),
                some("Rain", 0.0, 10.0, 0.75),
                some("Rain", 15.0, 17.0, 0.5),
            ]
        );
        let s = shares(&[1.0, 1.0, -50.0]);
        assert!((s[0] - 0.5).abs() < 1e-6 && s[2] < 1e-6);
    }
}
