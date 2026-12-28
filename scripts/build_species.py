#!/usr/bin/env python3
"""Build assets/species.tsv.gz: the classes of the Perch v2 bird model, in the
model's order, each with its English name from Wikidata (CC0).

    python3 scripts/build_species.py labels.csv assets/species.tsv.gz

labels.csv is assets/labels.csv of huggingface.co/cgeorgiaw/Perch: a header,
then one class a line. A class without an English name gets an empty one.
"""
import gzip
import json
import sys
import time
import urllib.parse
import urllib.request

BATCH = 300
QUERY = """SELECT ?name ?label ?common WHERE {
  VALUES ?name { %s }
  ?taxon wdt:P225 ?name.
  OPTIONAL { ?taxon rdfs:label ?label. FILTER(LANG(?label) = "en") }
  OPTIONAL { ?taxon wdt:P1843 ?common. FILTER(LANG(?common) = "en") }
}"""


def ask(names):
    values = " ".join(json.dumps(n) for n in names)
    request = urllib.request.Request(
        "https://query.wikidata.org/sparql",
        urllib.parse.urlencode({"query": QUERY % values}).encode(),
        {"Accept": "application/sparql-results+json", "User-Agent": "build-species/1.0"},
    )
    for wait in (5, 20, 60, None):
        try:
            with urllib.request.urlopen(request, timeout=90) as r:
                return json.load(r)["results"]["bindings"]
        except OSError:
            if wait is None:
                raise
            time.sleep(wait)


def main(labels, out):
    with open(labels, encoding="utf-8") as f:
        classes = f.read().split("\n")[1:]
    while classes and not classes[-1]:
        classes.pop()
    species = [c for c in classes if " " in c]
    english = {}
    for i in range(0, len(species), BATCH):
        for row in ask(species[i : i + BATCH]):
            name = row["name"]["value"]
            for key in ("label", "common"):
                text = row.get(key, {}).get("value", "").strip()
                if text and text.lower() != name.lower():
                    # The label comes first; of the other names, the first
                    # in the alphabet, so that a rebuild gives the same.
                    rank = (key != "label", text)
                    english[name] = min(english.get(name, rank), rank)
        print(f"{min(i + BATCH, len(species))} of {len(species)}", flush=True)
        time.sleep(1)
    lines = [f"{c}\t{english.get(c, ('', ''))[1]}" for c in classes]
    with open(out, "wb") as f:
        f.write(gzip.compress("\n".join(lines).encode(), 9, mtime=0))
    print(f"{len(classes)} classes, {len(english)} with an English name")


if __name__ == "__main__":
    main(*sys.argv[1:])
