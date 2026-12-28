# Design

`tps` turns a Google Photos Takeout export into a local index of photos and
videos that can be searched, and fetches single originals back out of the
export. The export stays where it is, on disk or in Google Drive. Nothing in it
is ever written, moved or deleted.

## Decisions

| Question | Choice | Why |
|---|---|---|
| Language | Rust, one binary | No Python environment to install for a tool that people share; the member of a family of CLIs with a common output contract (`piekstra-cli/1`) |
| Repository, crate | `takeout-photo-search` | Says what it does; free on GitHub, crates.io, PyPI, npm and Homebrew when it was chosen |
| Binary | `tps` | Short |
| Store | One SQLite file with FTS5 | Portable, readable by anything, searched without a server |
| Drive access | The `gdrv` command | It owns the Google sign-in, so `tps` holds no credential |
| Video and sound | The `ffmpeg` and `ffprobe` commands | Every codec, no linking and no licence question for the binary |
| Models | Commands the user plugs in, and local models with open licences | Nothing is sent anywhere unless the user configures it. `tps models get` downloads the two for sound, from a fixed revision, against a known checksum, into `models/` in the library |

## Reading a zip without downloading it

A zip ends with a directory: every member's name, size, CRC-32 and offset.
That is a few MB at the end of a 10 GB file. `tps` reads it with a byte range,
records where each member lies, and from then on reads only the members it
needs. A 2 MB video in a 10 GB zip costs 2 MB.

Both kinds of source go through one operation, "these byte ranges of this
archive": a seek on disk, `gdrv cat --ranges-from` (0.5.0) for Drive. So there is no download
step and no unpacking step, and the most a run holds on disk is the batch of
members it is working on (`--scratch-limit`).

**Ids.** An item's id is `<crc32>-<size>`, both in hexadecimal and both from
the directory. It is the same in every export and every zip, copies of one file
in several albums share it, and it is known before a byte of the file is read. Two different files with the same size and the same CRC-32 would be taken
for one. In a library of 200,000 files the chance of one such pair is under one
in 100,000. CRC-32 is not a defence against files made to collide.

## Two passes

| Pass | Reads | Gives |
|---|---|---|
| `tps index` | Each zip's directory and the JSON sidecars | Time, place, people, albums, descriptions, offsets. Minutes, for a library of any size |
| `tps scan` | The photos and videos themselves | Size in pixels, camera, perceptual hash, small copies, video facts, contact sheets. Hours for a large library; can be limited to what a search finds |

Later passes (`describe`, `listen`) work on what `scan` kept or
fetch what they need, and take the same filters as `search`. Every pass records
each item as it finishes, so it can be stopped at any time and carries on where
it was.

## Schema

| Table | One row per | Holds |
|---|---|---|
| `settings` | setting | The home zone; whether `items` is behind the rest; what they were derived with (this code and the table of places), so that another `tps` derives them again and says so; how `tps moments` groups, after which every later `index` and `scan` groups anew. Only `--one-per-moment` acts on the groups, so nothing turns them off |
| `archives` | zip | Address, name, size, a stamp that changes when the file does, when it was read |
| `members` | photo or video in a zip | Folder, name, item id, kind, CRC-32, size, compressed size, method, where it starts and ends |
| `sidecars` | JSON sidecar | Folder, name, the title it is for, the JSON itself |
| `album_folders` | album folder | Its title |
| `items` | photo or video | Everything derived: kind, name, time, zone, position, place, caption, link, favorite, archived, trashed, the photo a motion video belongs to |
| `item_albums`, `item_people` | membership, label | |
| `facts` | scanned item | What only the file itself says; kept apart so `items` can be rebuilt from `sidecars` and `facts` at any time |
| `frames` | video frame kept | Time, why (`first`, `scene` or `interval`), file |
| `moments` | photo in a group of one moment | The id of the group's first photo. Derived with `items`, once `tps moments` has said how to group. In an item's JSON it is `moment`, an id for `show` and `get`; without it the photo is in no group |
| `texts` | piece of text | Item, source, text, start and end second, model, confidence |
| `texts_fts` | | FTS5 over `texts` |
| `loud` | stretch of sound in a video | Start, end and the loudest level |
| `done` | item and pass | When, with which model, and the error if it failed |
| `mirrored` | file at a destination | Its stamp and the zip that has it |

An archive's address is a path, or `gdrive:<profile>/<folder id>/<file id>`. Its
stamp is `<size>-<time changed>` on disk and `<size>-<md5>` in Drive. An archive
is unchanged while address and stamp are the same. In Drive the file id and the
stamp say so wherever the file is now; on disk a zip with the same name and stamp
counts as moved once the old one is gone. After a refused sign-in, or two
questions in a row without an answer, Drive is not asked again in that run, no item is marked, and no archive is forgotten.

Beside the index, a library has the files `small/` (small copies), `frames/`,
`models/` and, after `scan --keep-sound`, `sound/`: the sound of each video, which
is as private as the video. `listen` uses it in place of the video, and reads the
video when it is missing or damaged, so it can be deleted.

`mirrored` says which zip at a destination has each file. The zips are numbered,
and unpacked in that order the newest copy of a file comes last. The name of the
zip under way is in `settings` until its files are in `mirrored`, so the next run
replaces one that a killed run left. `index` refuses a folder with such zips. The
copy of the index there has `unpacked_from_a_mirror` in `settings`. The first
`mirror` of a library made from it takes files of the noted size for the noted
ones, since unpacking changes their times, and removes the setting.

`items` is derived. A sidecar that arrives in a later zip changes the photo in
an earlier one, because matching always runs over everything read so far.

The tables are made in numbered steps, and `user_version` counts those an index
has had. Opening an older index applies the rest. A step may remake what is
derived; to what was read, scanned or described it only adds, so an upgrade
never costs a pass. An index of a newer `tps` is refused with that reason.

The tables of a pass (`facts`, `frames`) come with that pass. `texts` and
`texts_fts` come with search, which fills the sources name, caption, album,
person and place; the passes add the others.

**Sources of text**: `name`, `caption` (typed in Google Photos), `album`,
`person`, `place`, `seen` (a model's description, per scene in a video), `said`
(speech), `heard` (kinds of sound).

## Time and place

- Google's `photoTakenTime` is an instant in UTC. The zone comes from, in
  order: the position; the camera's recorded offset; the local time in the file
  name compared with the instant; `--home-zone`. `zone_source` says which.
- Without a sidecar, the camera's time is used, then the file name's.
  `time_source` says which.
- Places come from the GeoNames table of towns over 1,000 inhabitants, built
  into the binary. `--place` matches a town, region or country in it; for a town
  also everything within `--within` km, so a photo from the next suburb is
  found too. The time zone is
  that of the nearest town, which can be wrong close to a zone's border.

## Commands

```text
tps index <SOURCE>...     a zip, a folder of zips, or gdrive:<profile>/<folder id>
tps status                what is indexed, scanned, described
tps search [WORDS]...     --from --to --place --near --within --person --album
                          --kind --longer --shorter --favorite --trashed --seen --said --heard
                          --with-sound --one-per-moment --newest --limit --ids --json
tps show <ID>             everything known about one item
tps events                runs of photos close in time and place: --gap
                          --distance --min, and the filters of search
tps people, tps albums    the labels, and how many items have each
tps get <ID>...           the original, by its offset
tps scan                  read the files: hashes, small copies, video facts;
                          --motion --frame-every --scene-score --max-frames
                          --frame-size --keep-sound for a later listen
tps moments               group scanned photos of one moment: --seconds
                          --look-distance; then search --one-per-moment
tps describe              run your model command on photos and frames
tps import <FILE>         descriptions, speech or sounds made elsewhere
tps listen                where videos have sound; --speech-model for what is
                          said, --kinds and --species for what is heard;
                          then search --with-sound --said --heard
tps audio <ID>            a video's sound, whole or --from/--to, as wav, flac or m4a
tps models                the models for kinds of sound; get downloads one
tps mirror <DESTINATION>  the index and small copies to a Drive folder or a disk
```

**Search.** Each word or quoted phrase must appear somewhere in what is known
about an item; they need not be in the same text. `--seen`, `--said` and
`--heard` limit a phrase to that source. A match in a video says at which
second. Without words, the filters alone select.

**Model command.** `describe` runs a command of the user's once for each item:
a JSON document on its standard input (`schema`, `id`, `kind`, `prompt`, and
`images` with the `path` of each small picture and `at_s` for a video's frames),
and on its standard output plain text or one JSON object with `text` and
`scenes` (`start_s`, `end_s`, `text`). No name, date, place or label is in the
request. `tps` ships the contract and a neutral example. The rubric, the model
and the cost are the user's.

**Import.** An item's lines replace its texts of the same source and set its row
in `done`, so the pass for that source leaves it alone from then on. `listen` has a row for
each of `listen`, `transcribe`, `sounds` and `species`, and does for a video only
those that it still needs. The model
is kept with each text, when its line names one.

**Kinds of sound.** Two models run in the process, through ONNX Runtime: one for
527 kinds of sound, one for species by their calls. The second always names some
species, so it hears only the pieces where the first finds an animal that calls.
Models are downloaded on request, from a fixed revision, against a known
checksum.

**Drive.** An address is `gdrive:<profile>/<folder id>/<file id>`; the stamp is
size and md5. A pass that cannot read an archive leaves its items for the next
run: only what is wrong with the item itself is recorded as failed. After a
sign-in that did not work, nothing more is asked of Drive in that run.

**Mirror.** Small files travel in zips. Each run adds zips with what is new or
changed and replaces the index; `mirrored` holds what is where. Unpacked in the
order of their names, they are a library again.

## What the first version leaves out

- `.tgz` exports and unpacked folders.
- Recognising faces. Labels come from Google's sidecars only.
- Search by image or by meaning (embeddings).
- A graphical interface.
- Writing metadata back into files.
- Windows.
