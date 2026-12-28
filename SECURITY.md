# Security policy

Report a vulnerability privately through GitHub's
[private vulnerability reporting](https://github.com/piekstra/takeout-photo-search/security/advisories/new),
not in a public issue. Please do not attach photos or sidecar files from your
own library.

`tps` holds no credential. Google Drive is read, and written by `mirror`
only, through the `gdrv` command, which owns the sign-in. The index holds where and when your photos were taken
and who is in them: keep it as private as the photos. It is written readable by
your user only. After `tps listen --speech-model` it also holds what is said in
your videos, word for word. The sound that `listen` and `audio` work on lies in
the library folder, also readable by your user only, and is deleted after each
batch; what a killed run leaves goes with the next run, or after a day.
`scan --keep-sound` keeps the sound of each video in `sound/` in the library until
you delete it.

Only the latest release gets fixes.
