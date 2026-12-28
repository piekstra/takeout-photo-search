#!/usr/bin/env python3
"""Build assets/places.tsv.gz from GeoNames (https://www.geonames.org, CC BY 4.0).

Usage: build_gazetteer.py <folder>

The folder holds cities1000.txt, admin1CodesASCII.txt and countryInfo.txt from
https://download.geonames.org/export/dump/. Standard library only. The output
is the same for the same input, so a rebuild shows only what GeoNames changed.
"""
import csv
import gzip
import io
import sys
from pathlib import Path

# Parts of a town would hide the town's own name; the others are gone.
SKIP = {"PPLX", "PPLQ", "PPLH", "PPLW", "PPLCH"}


def rows(path):
    with open(path, encoding="utf-8", newline="") as f:
        for r in csv.reader(f, delimiter="\t", quoting=csv.QUOTE_NONE):
            if r and not r[0].startswith("#"):
                yield r


def main():
    src = Path(sys.argv[1])
    out = io.StringIO()
    for r in sorted(rows(src / "countryInfo.txt")):
        out.write(f"C\t{r[0]}\t{r[4]}\n")
    regions = {}
    for r in sorted(rows(src / "admin1CodesASCII.txt")):
        regions[r[0]] = len(regions)
        cc, code = r[0].split(".", 1)
        out.write(f"R\t{cc}\t{code}\t{r[1]}\n")
    towns = [r for r in rows(src / "cities1000.txt") if r[7] not in SKIP]
    zones = {z: i for i, z in enumerate(sorted({r[17] for r in towns}))}
    for z in zones:
        out.write(f"Z\t{z}\n")
    for r in sorted(towns, key=lambda r: (float(r[4]), float(r[5]), int(r[0]))):
        region = regions.get(f"{r[8]}.{r[10]}", "")
        out.write(
            f"T\t{r[1]}\t{float(r[4]):.4f}\t{float(r[5]):.4f}\t{r[8]}\t{region}\t{zones[r[17]]}\n"
        )
    dest = Path(__file__).resolve().parent.parent / "assets" / "places.tsv.gz"
    with open(dest, "wb") as f, gzip.GzipFile("", "wb", 9, f, mtime=0) as z:
        z.write(out.getvalue().encode("utf-8"))
    print(f"{len(towns)} towns, {dest.stat().st_size / 1e6:.1f} MB")


if __name__ == "__main__":
    main()
