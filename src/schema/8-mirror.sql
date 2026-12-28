-- What `tps mirror` has put where.
CREATE TABLE mirrored (
  destination TEXT NOT NULL,
  path TEXT NOT NULL,      -- under the library folder
  stamp TEXT NOT NULL,     -- changes when the file does
  bundle TEXT NOT NULL,    -- the zip at the destination that has it
  PRIMARY KEY (destination, path)
) WITHOUT ROWID;
