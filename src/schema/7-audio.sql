-- Where in a video there is sound at all, and how loud it gets there.
CREATE TABLE loud(
  item TEXT NOT NULL,
  start_s REAL NOT NULL,
  end_s REAL NOT NULL,
  -- Of full scale: 0 is the loudest there can be.
  peak_db REAL NOT NULL,
  PRIMARY KEY(item, start_s)
) WITHOUT ROWID;
