# takeout-photo-search

`tps` turns a [Google Photos Takeout](https://takeout.google.com/) export into
a local index of your photos and videos that you can search by words, date,
place, person and album, and by what is seen, said and heard.

The export stays where it is, on disk or in Google Drive. `tps` only reads it.
Nothing leaves your machine unless you plug in a command that sends it.

Unofficial; not affiliated with or endorsed by Google.

**Status:** being built. [docs/DESIGN.md](docs/DESIGN.md) has the design and
the order of work.

## Build

```sh
cargo install --git https://github.com/piekstra/takeout-photo-search --locked
```

## License

Copyright (C) 2026 [piekstra](https://github.com/piekstra). Licensed under the
GNU Affero General Public License, version 3 only (AGPL-3.0-only); see
[LICENSE](LICENSE).
