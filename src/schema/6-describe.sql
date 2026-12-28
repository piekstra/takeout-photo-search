-- What the passes after the scan did: describe, transcribe, sounds. Their
-- results are in `texts`; this says that an item was done, also when nothing
-- was found in it or it failed.
CREATE TABLE done(
  item TEXT NOT NULL,
  pass TEXT NOT NULL,
  at TEXT NOT NULL,
  model TEXT,
  error TEXT,
  PRIMARY KEY(item, pass)
) WITHOUT ROWID;
CREATE INDEX members_path ON members(folder, name);
