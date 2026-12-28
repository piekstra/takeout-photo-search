-- Photos of one moment: close in time and alike to look at. `moment` is the
-- id of the first. Derived from `items` and `facts`.
CREATE TABLE moments(item TEXT PRIMARY KEY, moment TEXT NOT NULL) WITHOUT ROWID;
CREATE INDEX moments_moment ON moments(moment);
