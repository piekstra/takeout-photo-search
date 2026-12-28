-- What only the file itself says, from `tps scan`. A row is there once an item
-- was scanned, also when that failed.
CREATE TABLE facts(
  item TEXT PRIMARY KEY,
  scanned_at TEXT NOT NULL,
  error TEXT,
  width INTEGER,
  height INTEGER,
  make TEXT,
  model TEXT,
  camera_time TEXT,
  camera_offset INTEGER,
  lat REAL,
  lon REAL,
  -- A 64-bit perceptual hash: pictures that look alike differ in few bits.
  look INTEGER,
  -- The longest side asked for the small copy; 0 when none was.
  small INTEGER NOT NULL
);
