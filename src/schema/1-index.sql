CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE archives(
  id INTEGER PRIMARY KEY,
  address TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  size INTEGER NOT NULL,
  stamp TEXT NOT NULL,
  indexed_at TEXT NOT NULL
);
-- Photos and videos as they lie in the zips. One item can be in several.
CREATE TABLE members(
  archive INTEGER NOT NULL REFERENCES archives(id) ON DELETE CASCADE,
  folder TEXT NOT NULL,
  name TEXT NOT NULL,
  item TEXT NOT NULL,
  kind TEXT NOT NULL,
  crc INTEGER NOT NULL,
  size INTEGER NOT NULL,
  packed INTEGER NOT NULL,
  method INTEGER NOT NULL,
  span_start INTEGER NOT NULL,
  span_end INTEGER NOT NULL
);
CREATE INDEX members_item ON members(item);
CREATE INDEX members_archive ON members(archive);
CREATE TABLE sidecars(
  archive INTEGER NOT NULL REFERENCES archives(id) ON DELETE CASCADE,
  folder TEXT NOT NULL,
  name TEXT NOT NULL,
  title TEXT NOT NULL,
  json TEXT NOT NULL
);
CREATE INDEX sidecars_archive ON sidecars(archive);
-- An album folder's own metadata file. A folder without one is one of
-- Google's year folders, or an album whose file is in a zip not read yet.
CREATE TABLE album_folders(
  archive INTEGER NOT NULL REFERENCES archives(id) ON DELETE CASCADE,
  folder TEXT NOT NULL,
  title TEXT NOT NULL
);
CREATE INDEX album_folders_archive ON album_folders(archive);

-- Everything below is derived from the tables above and can be rebuilt.
CREATE TABLE items(
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  name TEXT NOT NULL,
  bytes INTEGER NOT NULL,
  taken_utc INTEGER,
  taken_local TEXT,
  offset_minutes INTEGER,
  zone TEXT,
  time_source TEXT,
  zone_source TEXT,
  uploaded_utc INTEGER,
  lat REAL,
  lon REAL,
  position_source TEXT,
  place TEXT,
  region TEXT,
  country TEXT,
  country_code TEXT,
  caption TEXT,
  url TEXT,
  favorite INTEGER NOT NULL DEFAULT 0,
  archived INTEGER NOT NULL DEFAULT 0,
  trashed INTEGER NOT NULL DEFAULT 0,
  has_sidecar INTEGER NOT NULL DEFAULT 0,
  -- The photo a live or motion photo's video belongs to.
  motion_of TEXT
);
CREATE INDEX items_taken ON items(taken_local);
CREATE TABLE item_albums(item TEXT NOT NULL, album TEXT NOT NULL, PRIMARY KEY(item, album)) WITHOUT ROWID;
CREATE TABLE item_people(item TEXT NOT NULL, person TEXT NOT NULL, PRIMARY KEY(item, person)) WITHOUT ROWID;
