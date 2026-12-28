-- Every word a search can find. The sources name, caption, album, person and
-- place are derived with `items`; the others come from later passes.
CREATE TABLE texts(
  id INTEGER PRIMARY KEY,
  item TEXT NOT NULL,
  source TEXT NOT NULL,
  text TEXT NOT NULL,
  -- Where in a video, in seconds.
  start_s REAL,
  end_s REAL,
  model TEXT,
  score REAL
);
CREATE INDEX texts_item ON texts(item, source);
CREATE INDEX texts_source ON texts(source);
CREATE VIRTUAL TABLE texts_fts USING fts5(
  text, content='texts', content_rowid='id', tokenize='porter unicode61 remove_diacritics 2'
);
CREATE TRIGGER texts_added AFTER INSERT ON texts BEGIN
  INSERT INTO texts_fts(rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER texts_gone AFTER DELETE ON texts BEGIN
  INSERT INTO texts_fts(texts_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;
INSERT OR REPLACE INTO settings VALUES('stale', '1');
