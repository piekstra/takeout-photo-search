# Security policy

Report a vulnerability privately through GitHub's
[private vulnerability reporting](https://github.com/piekstra/takeout-photo-search/security/advisories/new),
not in a public issue. Please do not attach photos or sidecar files from your
own library.

`tps` holds no credential. Google Drive is read through the `gdrv` command,
which owns the sign-in. The index holds where and when your photos were taken
and who is in them: keep it as private as the photos. It is written readable by
your user only.

Only the latest release gets fixes.
