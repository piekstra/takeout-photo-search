# takeout-photo-search

`tps` turns a [Google Photos Takeout](https://takeout.google.com/) export into
a local index of your photos and videos that you can search by words, date,
place, person and album, and by what is seen, said and heard.

The export stays where it is, on disk or in Google Drive. `tps` only reads it.
Nothing leaves your machine unless you plug in a command that sends it.

Unofficial; not affiliated with or endorsed by Google.

**Status:** early. The index may gain tables between versions; an upgrade keeps what
was read, scanned and described. [docs/DESIGN.md](docs/DESIGN.md) says how it works.

## Install

```sh
cargo install --git https://github.com/piekstra/takeout-photo-search --locked
```

Or take `tps` for a Mac with Apple silicon or for Linux (x86_64, glibc 2.39 or
newer) from the [releases](https://github.com/piekstra/takeout-photo-search/releases);
`tps self-update` replaces it with the newest. An Intel Mac needs an ONNX Runtime
of its own to build with: see [CONTRIBUTING.md](CONTRIBUTING.md). Optional
programs, each only for what it does:

| Program | For |
|---|---|
| [`ffmpeg`](https://ffmpeg.org) | Videos and their sound |
| `whisper-cli` of [whisper.cpp](https://github.com/ggml-org/whisper.cpp) and a model for it | What is said |
| [`gdrv`](https://github.com/piekstra/drive-cli) 0.5.0 or newer | Exports in Google Drive |

## Use

```sh
tps index ~/Takeout --home-zone Europe/Paris   # a zip, or a folder of zips
tps status                                     # what the index holds
tps search boat "on the quay" --place "St. Louis, Missouri" --from 2021 --to 2022-06
tps search --person Ann --kind video --newest
tps events --from 2021 --min 20                # runs close in time and place
tps people                                     # face labels; also: tps albums
tps scan --from 2021                           # read the photos themselves
tps moments                                    # then: tps search --one-per-moment
tps describe --command ./describe.sh           # with a model you choose
tps search "brown dog" snow                    # then also finds what is seen
tps listen --speech-model ggml-small.bin       # what is said, on this machine
tps search --said "mind the step"
tps models get kinds                           # once; 10 MB
tps listen --kinds                             # laughter, music, barking, …
tps search --heard "sandhill crane"
tps audio 0a1b --from 1:20 --to 1:35 --format flac
tps show 0a1b                                  # one item, by the start of its id
tps get 0a1b -o ~/Desktop                      # its original
tps search kite --ids | tps get - -o kites     # every original a search finds
```

`index` reads each zip's directory and the small JSON files beside the photos,
not the photos, so a large export takes minutes. Run it again when more zips
arrive: those already read are skipped, and a sidecar in one zip is matched to
its photo in another.

`--home-zone` is for photos that say nothing about their time zone. The place,
the camera's own offset and the time in the file name come first. It is
remembered: `tps status` shows it, and naming another one replaces it.

Zips in Google Drive are read through
[`gdrv`](https://github.com/piekstra/drive-cli) 0.5.0 or newer, which holds the
sign-in: `tps index gdrive:<profile>/<folder id>`. Only the bytes that are needed
are transferred, so a 2 MB video in a 10 GB zip costs 2 MB, and reading
changes nothing in Drive. When the same photo is in a zip on disk too, that one is read.

A zip that cannot be read is named and the others are still read; the exit code
is then 1. Zips moved to another folder are recognized and not read again.
`scan` and `listen` do the same: they leave the zip's files for the next run.
`--forget-missing` takes out zips that are gone from the folders you name.

When the sign-in to Google Drive lapses during a run, or Drive does not answer
twice in a row, nothing more is asked of Drive. `index` still reads the zips on
disk, counts the others as `not_reached` for the next run, and forgets nothing
(`forget_skipped`);
`get` gives what it could not fetch the code `sign_in` or `zip_unreadable`. A
read that brings nothing ends after five minutes (`TPS_GDRV_SILENCE` is that
time in seconds). `search`, `show` and `status` never ask Drive: `status` counts
the zips there as `archives_in_drive`, and only those on disk can be
`archives_missing`.

In a search every word or quoted phrase must appear somewhere in what is known
about a photo: its name, caption, albums, people and place. Words match by stem
(`boats` finds `boat`), and `boat*` by how they start. `--place` takes towns, regions and countries, and for a
town everything within `--within` km of it.

`get` reads only the wanted file's bytes out of its zip, checks them against the
zip's checksum, and never replaces a file that is there. With `--json` each item
has its `id`, `path`, `bytes` and `new`, which is false when the same file was
there already; what was not fetched is in `failed`, with a `code` and a
`message`.

`scan` reads the photos: camera, size, a hash of how each looks, and a small
copy (`--small` pixels, 0 for none). It takes the same filters as `search` (a
video's length, which only a scan finds, just with `--again`), does only what is
not done yet, and can be stopped at any time. It unpacks at most
`--scratch-limit` GB at once and stops while `--keep-free` GB are still free.
A photo that cannot be read, or a run that stopped early, makes the exit code 1.
`--retry-failed` tries those again. `--again` reads everything again, which small
copies of another size need.
`show` then has the photo's `width`, `height`, `make`, `model` and the path of
its `small_copy`, or a `scan_error`; `status` counts `scanned` and `scan_failed`.
HEIC and camera raw files need `ffmpeg`, or on a Mac its own `sips`.

Of a video, `scan` keeps its length, size and codecs, frames at scene changes
and every `--frame-every` seconds, and a sheet of them as its small copy.
`--scene-score`, `--max-frames` and `--frame-size` say which frames and how
large. `show` then has the video's `duration_s`, `fps`, `video_codec`,
`audio_codec` and `frames`, each with its `at_s`, `why` (`first`, `scene` or
`interval`) and `path`. `search --longer` and `--shorter` select by length in
seconds. This needs `ffmpeg` and `ffprobe`; without them videos are left out,
which the run says, and photos are still scanned. The short videos of live and
motion photos are tied to their photo and left out unless you give `--motion`.

`describe` has no model of its own. It runs your command for each photo and
video with a JSON request on standard input: a neutral prompt (or
`--prompt-file`) and the paths of small pictures, for a video its frames with
their times. What the command prints is searchable: plain text, or JSON as
`{"text": …, "scenes": [{"start_s": …, "end_s": …, "text": …}]}`.
[examples/describe-with-ollama.py](examples/describe-with-ollama.py) asks a
model on your own machine. **If your command sends pictures to a service, they
leave your machine**; `tps` itself sends nothing. `--dry-run` shows a request.

`listen` finds where a video has sound at all (`--with-sound` in a search). With
`--speech-model` it also writes down what is said, with times, through
[whisper.cpp](https://github.com/ggml-org/whisper.cpp)'s `whisper-cli`
(`brew install whisper-cpp`) and a
[model](https://huggingface.co/ggerganov/whisper.cpp) you download. `audio`
takes the sound out of one video. Both need `ffmpeg` and `ffprobe`. `show` then
lists the stretches of `sound`, what is `said` and what is `heard`, and `status`
counts the videos listened to.

`listen` reads each video. When that is slow, as from Google Drive, let `scan
--keep-sound` put the sound aside (about 30 MB for an hour of video): `listen`
then uses that. Videos that are scanned already need `--again` for it. One whose
sound cannot be kept is scanned all the same, and `sounds_not_kept` counts it.

With `--kinds`, `listen` names kinds of sound in pieces of five seconds, and with
`--species` also birds and other animals by their calls. Each has a score from 0
to 1, shown in results. It says how sure the model is, not how likely it is to be
right: wind, a crowd or a toy can fool it, so listen before you rely on it
(`tps audio`). Both models run on this machine and are downloaded once, by `tps
models get kinds` (10 MB) and `tps models get species` (207 MB).

`import` takes in descriptions you already have, as lines of JSON. An item's
lines replace what the index had for it from the same `source`, and
`describe` then passes a described item over. `--dry-run` says how many
texts would be replaced, and `--keep-existing` replaces none.

The library is a folder, `~/.local/share/takeout-photo-search` unless
`--library` or `TPS_LIBRARY` names another: the index, which is one SQLite file,
the small copies in `small/`, the frames of videos in `frames/` and, with
`--keep-sound`, their sound in `sound/`, which `listen` can do without. Only one
`index` and one other pass run on a library at a time; reading it is always
possible. `--json` works on every command.

`mirror` keeps a second copy of the index, small copies, frames and sounds in a
folder on disk or in Google Drive: `tps mirror gdrive:<profile>/<folder id>`.
They travel in zips of up to `--bundle-size` MB; each run adds what is new and
replaces the index. It stops when less than `--keep-free` GB would stay free on
this disk; the exit code is then 1, `left` says how many files are not there yet,
and the next run goes on. A run that was cut off may leave a zip that is not
whole, which the next run replaces, so let a last run end before you rely on it.
The index holds places, people and what is said in your videos, so choose a folder
that is not shared. It must be one of its own: `mirror` refuses the folder of your
export or inside the library, and `index` refuses one with a mirror. To get the library back, unpack them in the order of their
names:

```sh
for z in tps-files-*.zip tps-index.zip; do
  unzip -oq "$z" -d ~/.local/share/takeout-photo-search
done
```

`tps mirror` with the same destination then goes on where it was. Under another
path or address it is a new destination, and everything is sent again.

## Data

Place names and time zones come from [GeoNames](https://www.geonames.org)
([CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)), reduced by
`scripts/build_gazetteer.py`.

The kinds of sound are found by [CED](https://huggingface.co/mispeech/ced-mini)
(Apache-2.0) with the class names of
[AudioSet](https://research.google.com/audioset/), the species by Google's Perch
2.0 (Apache-2.0,
[converted](https://huggingface.co/RobertEcker/earshot-perch-v2) to ONNX).
English species names come from [Wikidata](https://www.wikidata.org) (CC0), by
`scripts/build_species.py`.

## License

Copyright (C) 2026 [piekstra](https://github.com/piekstra). Licensed under the
GNU Affero General Public License, version 3 only (AGPL-3.0-only); see
[LICENSE](LICENSE).
