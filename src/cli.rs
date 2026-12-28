//! The command line.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use pk_cli_core::CommonArgs;
use pk_cli_selfupdate::SelfUpdateArgs;

use crate::plug::MOST_AT_ONCE;
use crate::BIN;

/// A searchable local index of a Google Photos Takeout export. Reads only:
/// nothing in Google Photos or in the export is changed. Unofficial; not
/// affiliated with Google.
#[derive(Parser, Debug)]
#[command(name = BIN, version, long_version = pk_cli_core::version!(), about, long_about = None)]
pub struct Cli {
    #[command(flatten)]
    pub common: CommonArgs,

    /// The folder that holds the index. Default: takeout-photo-search in the
    /// user's data folder.
    #[arg(long, env = "TPS_LIBRARY", global = true, value_name = "FOLDER")]
    pub library: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Read an export's zips into the index: names, times, places, people and
    /// albums, not yet the photos themselves. Run it again when zips are
    /// added; those already read are skipped. Exit 1 when a zip could not be
    /// read, with the others in the index.
    Index(IndexArgs),
    /// Find photos and videos. Every word or quoted phrase must appear
    /// somewhere in what is known about one: its names, caption, albums,
    /// people and places, what is seen, said or heard.
    Search(SearchArgs),
    /// Runs of photos and videos close together in time and place.
    Events(EventsArgs),
    /// Copy originals out of the export. Only their own bytes are read, not
    /// the whole zip.
    Get(GetArgs),
    /// Read the photos and videos themselves: camera, size, length, how they
    /// look, small copies, and frames of videos.
    /// Can be stopped at any time; the next run goes on where it was.
    Scan(ScanArgs),
    /// Group scanned photos of the same moment: bursts, retakes, edited copies.
    /// `search --one-per-moment` then shows one of each group.
    Moments(MomentsArgs),
    /// Describe photos and videos with a command you plug in, such as a script
    /// that asks a vision model.
    ///
    /// The command runs in a shell once for each item. It gets one JSON
    /// document on standard input: `prompt`, `kind`, `id` and `images`, each
    /// with the `path` of a small picture and, for a video's frames, `at_s`.
    /// It prints the description, as plain text or as JSON:
    /// {"text": "…", "scenes": [{"start_s": 4, "end_s": 9, "text": "…"}]}.
    #[command(verbatim_doc_comment)]
    Describe(DescribeArgs),
    /// Listen to the videos: where there is sound at all, with --speech-model
    /// what is said, with --kinds and --species what is heard. All of it on
    /// this machine.
    Listen(ListenArgs),
    /// Keep a second copy of the index and of the small copies, frames and
    /// sounds, in a folder on disk or in Google Drive. Each run adds zips with
    /// what is new and replaces the index; nothing is deleted. Unpacked over
    /// each other in the order of their names, they are the library again.
    ///
    /// Exit code 1 means that it stopped early, for lack of space: run it again
    /// to go on. The report has `destination`, `files`, `bytes`, `left`, `index`
    /// (whether that was sent) and, after a stop, `stopped`.
    Mirror(MirrorArgs),
    /// The models for kinds of sound and for species, and which are downloaded;
    /// `get` downloads one.
    Models {
        #[command(subcommand)]
        command: Option<ModelsCommand>,
    },
    /// Take the sound out of a video, whole or a part of it.
    Audio(AudioArgs),
    /// Take in descriptions, speech or sounds made elsewhere, one JSON object
    /// a line: `id` (or `archive` and `path` in it), `source` (seen, said or
    /// heard), `text`, and if known `start_s`, `end_s`, `score`, `model`.
    /// They replace what the index had from that source for the item, which
    /// then counts as done for that pass.
    Import(ImportArgs),
    /// The face labels in the index, with how many items each has.
    People,
    /// The albums in the index, with how many items each has.
    Albums,
    /// What the index holds.
    Status,
    /// Everything known about one photo or video.
    Show {
        /// Its id, or the first characters of it.
        id: String,
    },
    /// Update to the latest release from GitHub.
    SelfUpdate(SelfUpdateArgs),
    /// Print a shell completion script.
    Completions { shell: Shell },
    /// Machine-readable capability discovery (cli-info/v1).
    Info,
}

#[derive(Args, Debug)]
pub struct IndexArgs {
    /// A zip, or a folder of zips, on disk or in Google Drive as
    /// gdrive:<profile>/<folder id> of the `gdrv` command, 0.5.0 or newer. Sign
    /// in first with `gdrv login --profile <NAME>`.
    #[arg(required = true, value_name = "SOURCE")]
    pub sources: Vec<String>,

    /// The time zone for photos that say nothing about theirs, such as
    /// Europe/Paris. Remembered for later runs; `tps status` shows it, and
    /// another one replaces it for everything already read.
    #[arg(long, value_name = "ZONE")]
    pub home_zone: Option<String>,

    /// Also take out of the index the zips that are gone from the folders
    /// given here. Those from other folders stay: their disk may only not be
    /// connected. Nothing is taken out when Google Drive could not be read.
    #[arg(long)]
    pub forget_missing: bool,
}

/// Which items a command is about. Different filters must all hold.
#[derive(Args, Debug, Default, Clone)]
pub struct FilterArgs {
    /// Words or quoted phrases, all of which must be found. A star at the end
    /// matches the start of a word: `boat*`. Nothing else is special.
    #[arg(value_name = "WORDS")]
    pub words: Vec<String>,

    /// Taken on or after: 2021, 2021-07 or 2021-07-10.
    #[arg(long, value_name = "DATE", help_heading = "Filters")]
    pub from: Option<String>,

    /// Taken on or before; 2021 means to its last day.
    #[arg(long, value_name = "DATE", help_heading = "Filters")]
    pub to: Option<String>,

    /// Taken in this town, region or country: "St. Louis, Missouri", Bavaria,
    /// Japan. Repeat for any of several.
    #[arg(long, value_name = "NAME", help_heading = "Filters")]
    pub place: Vec<String>,

    /// Taken near this position.
    #[arg(
        long,
        value_name = "LAT,LON",
        allow_hyphen_values = true,
        help_heading = "Filters"
    )]
    pub near: Option<String>,

    /// How far from a town's centre, or from --near, still counts.
    #[arg(
        long,
        value_name = "KM",
        default_value_t = 10.0,
        help_heading = "Filters"
    )]
    pub within: f64,

    /// A face label, or a word of one. Repeat for all of several together.
    #[arg(long, value_name = "NAME", help_heading = "Filters")]
    pub person: Vec<String>,

    /// An album's title, or words of it.
    #[arg(long, value_name = "TITLE", help_heading = "Filters")]
    pub album: Vec<String>,

    /// Only photos, or only videos.
    #[arg(long, value_enum, help_heading = "Filters")]
    pub kind: Option<KindArg>,

    /// Videos of at least this many seconds. Known after `tps scan`, so there
    /// it works only with --again.
    #[arg(long, value_name = "SECONDS", value_parser = seconds, help_heading = "Filters")]
    pub longer: Option<f64>,

    /// Videos of at most this many seconds. In `tps scan`, only with --again
    /// too.
    #[arg(long, value_name = "SECONDS", value_parser = seconds, help_heading = "Filters")]
    pub shorter: Option<f64>,

    /// Videos with any sound in them. None before `tps listen`, which itself
    /// takes it only with --again.
    #[arg(long, help_heading = "Filters")]
    pub with_sound: bool,

    /// A phrase in a description of what is seen.
    #[arg(long, value_name = "PHRASE", help_heading = "Filters")]
    pub seen: Vec<String>,

    /// A phrase in what is said.
    #[arg(long, value_name = "PHRASE", help_heading = "Filters")]
    pub said: Vec<String>,

    /// A kind of sound that is heard.
    #[arg(long, value_name = "PHRASE", help_heading = "Filters")]
    pub heard: Vec<String>,

    /// Only favorites.
    #[arg(long, help_heading = "Filters")]
    pub favorite: bool,

    /// Also what was in the trash when the export was made.
    #[arg(long, help_heading = "Filters")]
    pub trashed: bool,
}

#[derive(clap::ValueEnum, Debug, Clone, Copy)]
pub enum KindArg {
    Photo,
    Video,
}

#[derive(Args, Debug)]
pub struct SearchArgs {
    #[command(flatten)]
    pub filter: FilterArgs,

    /// The most to print; 0 for all. Default: 50, or all with --ids.
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,

    /// Newest first instead of oldest first.
    #[arg(long)]
    pub newest: bool,

    /// Of photos of one moment, only the first. `tps moments` says once how to
    /// group them; what is scanned later is grouped the same way.
    #[arg(long)]
    pub one_per_moment: bool,

    /// Print only the ids, one per line.
    #[arg(long, conflicts_with = "json")]
    pub ids: bool,
}

#[derive(Args, Debug)]
pub struct EventsArgs {
    #[command(flatten)]
    pub filter: FilterArgs,

    /// A new event starts after this many hours without a photo.
    #[arg(long, value_name = "HOURS", default_value_t = 6.0)]
    pub gap: f64,

    /// A new event starts after a move of this many km.
    #[arg(long, value_name = "KM", default_value_t = 50.0)]
    pub distance: f64,

    /// Leave out events with fewer photos and videos.
    #[arg(long, value_name = "N", default_value_t = 2)]
    pub min: usize,
}

#[derive(Args, Debug)]
pub struct GetArgs {
    /// Ids, or the first characters of them; `-` reads ids from standard
    /// input, as `tps search --ids` prints them.
    #[arg(required = true, value_name = "ID")]
    pub ids: Vec<String>,

    /// The folder to write to.
    #[arg(short, long, value_name = "FOLDER", default_value = ".")]
    pub output: PathBuf,
}

/// How a pass over many files uses the machine.
#[derive(Args, Debug)]
pub struct PassArgs {
    /// Do at most this many items in this run; 0 for all.
    #[arg(long, value_name = "N", default_value_t = 0, help_heading = "Limits")]
    pub limit: usize,

    /// The most disk space for files being worked on. One larger file is
    /// worked on alone.
    #[arg(
        long,
        value_name = "GB",
        value_parser = gigabytes,
        default_value_t = 2.0,
        help_heading = "Limits"
    )]
    pub scratch_limit: f64,

    /// Stop when less than this would stay free on the disk.
    #[arg(
        long,
        value_name = "GB",
        value_parser = gigabytes,
        default_value_t = 20.0,
        help_heading = "Limits"
    )]
    pub keep_free: f64,

    /// How many files to work on at once. Default: half the processor cores.
    #[arg(long, value_name = "N", help_heading = "Limits")]
    pub jobs: Option<usize>,
}

impl PassArgs {
    pub fn scratch_bytes(&self) -> u64 {
        (self.scratch_limit * 1e9) as u64
    }

    pub fn keep_free_bytes(&self) -> u64 {
        (self.keep_free * 1e9) as u64
    }

    pub fn jobs(&self) -> usize {
        self.jobs.map(|j| j.max(1)).unwrap_or_else(|| {
            let cores = std::thread::available_parallelism().map_or(2, usize::from);
            (cores / 2).max(1)
        })
    }
}

#[derive(Args, Debug)]
pub struct ScanArgs {
    #[command(flatten)]
    pub filter: FilterArgs,

    /// The longest side of the small copies kept in the library, in pixels;
    /// 0 keeps none. A video's is a sheet of its frames.
    #[arg(long, value_name = "PIXELS", default_value_t = 1024)]
    pub small: u32,

    /// Also the videos that belong to a live or motion photo. They are left
    /// out otherwise: the photo shows the same.
    #[arg(long)]
    pub motion: bool,

    /// Keep a video's frames this many seconds apart, besides those at scene
    /// changes.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 10.0,
        help_heading = "Videos"
    )]
    pub frame_every: f64,

    /// How much a picture must change to be a new scene, from 0 to 1.
    #[arg(
        long,
        value_name = "SCORE",
        default_value_t = 0.3,
        help_heading = "Videos"
    )]
    pub scene_score: f64,

    /// Keep at most this many frames of one video.
    #[arg(long, value_name = "N", default_value_t = 40, help_heading = "Videos")]
    pub max_frames: usize,

    /// The longest side of the frames, in pixels; 0 keeps none.
    #[arg(
        long,
        value_name = "PIXELS",
        default_value_t = 512,
        help_heading = "Videos"
    )]
    pub frame_size: u32,

    /// Also try again what an earlier run could not read.
    #[arg(long)]
    pub retry_failed: bool,

    /// Keep each video's sound too, about 30 MB an hour, in `sound/` in the
    /// library, so that `tps listen` does not have to read the video again.
    /// Videos that are scanned already need --again.
    #[arg(long, help_heading = "Videos")]
    pub keep_sound: bool,

    /// Also read again what is scanned already or could not be read, such as
    /// for small copies of another size.
    #[arg(long)]
    pub again: bool,

    #[command(flatten)]
    pub pass: PassArgs,
}

#[derive(Args, Debug)]
pub struct MomentsArgs {
    /// Photos farther apart in time are of different moments, unless others
    /// in between join them. Each is compared with 500 before it at most.
    #[arg(long, value_name = "SECONDS", default_value_t = 10)]
    pub seconds: u32,

    /// How many of the 64 bits of two photos' looks may differ. 0 is the
    /// same picture; unrelated pictures differ in about 32.
    #[arg(long, value_name = "BITS", default_value_t = 10)]
    pub look_distance: u32,
}

fn seconds(typed: &str) -> Result<f64, String> {
    match typed.parse::<f64>() {
        Ok(n) if n >= 0.0 && n.is_finite() => Ok(n),
        _ => Err("it is a number of seconds, 0 or more".into()),
    }
}

#[derive(Args, Debug)]
pub struct DescribeArgs {
    #[command(flatten)]
    pub filter: FilterArgs,

    /// The command to run for each item.
    #[arg(long, value_name = "COMMAND")]
    pub command: String,

    /// The model's name, kept with what it says.
    #[arg(long, value_name = "NAME")]
    pub model: Option<String>,

    /// A file with your own instructions for the model.
    #[arg(long, value_name = "FILE")]
    pub prompt_file: Option<PathBuf>,

    /// Of photos of one moment, only the first (after `tps moments`).
    #[arg(long)]
    pub one_per_moment: bool,

    /// Do at most this many items in this run; 0 for all.
    #[arg(long, value_name = "N", default_value_t = 0, help_heading = "Limits")]
    pub limit: usize,

    /// How many commands to run at once. One, unless you say so: most models
    /// take the whole machine.
    #[arg(
        long,
        value_name = "N",
        value_parser = clap::value_parser!(u16).range(1..=i64::from(MOST_AT_ONCE)),
        default_value_t = 1,
        help_heading = "Limits"
    )]
    pub jobs: u16,

    /// Stop a command that takes longer than this.
    #[arg(
        long,
        value_name = "SECONDS",
        value_parser = clap::value_parser!(u64).range(1..),
        default_value_t = 300,
        help_heading = "Limits"
    )]
    pub timeout: u64,

    /// Stop the run after this many failures in a row. They are not held
    /// against the items.
    #[arg(
        long,
        value_name = "N",
        value_parser = clap::value_parser!(u32).range(1..),
        default_value_t = 5,
        help_heading = "Limits"
    )]
    pub give_up: u32,

    /// Also try again what failed before.
    #[arg(long)]
    pub retry_failed: bool,

    /// Also describe again what is described already.
    #[arg(long)]
    pub again: bool,

    /// Run nothing; say how many there are and show the first request.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Args, Debug)]
pub struct ImportArgs {
    /// The file, or `-` for standard input.
    pub file: PathBuf,

    /// Leave an item alone that has texts from the same source already.
    #[arg(long)]
    pub keep_existing: bool,

    /// Change nothing; say what would be stored and replaced.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Args, Debug)]
pub struct ListenArgs {
    #[command(flatten)]
    pub filter: FilterArgs,

    /// Write down what is said, with this model file for whisper.cpp
    /// (`ggml-….bin`). Needs `whisper-cli`.
    #[arg(long, value_name = "FILE", help_heading = "Speech")]
    pub speech_model: Option<PathBuf>,

    /// A voice detection model for whisper.cpp, which keeps it from hearing
    /// words in noise.
    #[arg(
        long,
        value_name = "FILE",
        requires = "speech_model",
        help_heading = "Speech"
    )]
    pub voice_model: Option<PathBuf>,

    /// The language spoken, such as en or nl; auto finds it out for each
    /// video.
    #[arg(long, default_value = "auto", help_heading = "Speech")]
    pub language: String,

    /// Leave out speech the model is less sure of than this, from 0 to 1.
    #[arg(
        long,
        value_name = "SCORE",
        value_parser = share,
        default_value_t = 0.4,
        help_heading = "Speech"
    )]
    pub speech_score: f64,

    /// Find kinds of sound, such as laughter, music or barking. Needs `tps
    /// models get kinds`.
    #[arg(long, help_heading = "Kinds of sound")]
    pub kinds: bool,

    /// Also name birds and other animals by their calls. Needs `tps models
    /// get species` too.
    #[arg(long, requires = "kinds", help_heading = "Kinds of sound")]
    pub species: bool,

    /// Keep a kind of sound from this score on, from 0 to 1.
    #[arg(
        long,
        value_name = "SCORE",
        value_parser = share,
        default_value_t = 0.3,
        help_heading = "Kinds of sound"
    )]
    pub kind_score: f64,

    /// Keep a species from this score on.
    #[arg(
        long,
        value_name = "SCORE",
        value_parser = share,
        default_value_t = 0.5,
        help_heading = "Kinds of sound"
    )]
    pub species_score: f64,

    /// Quieter than this is silence, in decibels below the loudest possible.
    #[arg(
        long,
        value_name = "DB",
        value_parser = decibels,
        default_value_t = -50.0,
        allow_hyphen_values = true
    )]
    pub floor: f64,

    /// Also the videos of live and motion photos.
    #[arg(long)]
    pub motion: bool,

    /// Also try again what failed before.
    #[arg(long)]
    pub retry_failed: bool,

    /// Also listen again to what is done already.
    #[arg(long)]
    pub again: bool,

    #[command(flatten)]
    pub pass: PassArgs,
}

#[derive(Args, Debug)]
pub struct AudioArgs {
    /// A video's id, or the first characters of it. A live or motion photo's
    /// id stands for its video.
    pub id: String,

    /// Where in the video to start, not a date: 1:20, or 80.5 seconds.
    #[arg(long, value_name = "TIME")]
    pub from: Option<String>,

    /// Where in the video to stop.
    #[arg(long, value_name = "TIME")]
    pub to: Option<String>,

    /// m4a is the sound as it is in the video, when all of it is taken.
    #[arg(long, value_enum, default_value_t = SoundFormat::M4a)]
    pub format: SoundFormat,

    /// The folder to write to.
    #[arg(short, long, value_name = "FOLDER", default_value = ".")]
    pub output: PathBuf,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq)]
pub enum SoundFormat {
    M4a,
    Flac,
    Wav,
}

impl SoundFormat {
    pub fn extension(self) -> &'static str {
        match self {
            SoundFormat::M4a => "m4a",
            SoundFormat::Flac => "flac",
            SoundFormat::Wav => "wav",
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum ModelsCommand {
    /// Download one, from huggingface.co. One that is there already is
    /// checked, and replaced when it is damaged.
    Get {
        /// Which one.
        #[arg(value_enum)]
        name: ModelName,
    },
}

fn gigabytes(typed: &str) -> Result<f64, String> {
    match typed.parse::<f64>() {
        Ok(n) if n >= 0.0 && n.is_finite() => Ok(n),
        _ => Err("it is a number of gigabytes, 0 or more".into()),
    }
}

fn megabytes(typed: &str) -> Result<f64, String> {
    match typed.parse::<f64>() {
        Ok(n) if n >= 1.0 && n.is_finite() => Ok(n),
        _ => Err("it is a number of megabytes, 1 or more".into()),
    }
}

/// A number from 0 to 1.
fn share(typed: &str) -> Result<f64, String> {
    match typed.parse() {
        Ok(n) if (0.0..=1.0).contains(&n) => Ok(n),
        _ => Err("it is a number from 0 to 1".into()),
    }
}

fn decibels(typed: &str) -> Result<f64, String> {
    match typed.parse() {
        Ok(n) if (-200.0..=0.0).contains(&n) => Ok(n),
        _ => Err("it is a number from -200 to 0".into()),
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ModelName {
    /// Kinds of sound: laughter, music, barking and hundreds more (10 MB).
    Kinds,
    /// Birds and other animals by their calls (207 MB).
    Species,
}

#[derive(Args, Debug)]
pub struct MirrorArgs {
    /// A folder, or gdrive:<profile>/<folder id>. Not the export's own.
    pub destination: String,

    /// The most in one zip.
    #[arg(
        long,
        value_name = "MB",
        value_parser = megabytes,
        default_value_t = 500.0,
        help_heading = "Limits"
    )]
    pub bundle_size: f64,

    /// Stop when less than this would stay free on the library's disk.
    #[arg(
        long,
        value_name = "GB",
        value_parser = gigabytes,
        default_value_t = 20.0,
        help_heading = "Limits"
    )]
    pub keep_free: f64,
}
