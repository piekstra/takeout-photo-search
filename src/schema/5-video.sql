ALTER TABLE facts ADD COLUMN duration_s REAL;
ALTER TABLE facts ADD COLUMN fps REAL;
ALTER TABLE facts ADD COLUMN video_codec TEXT;
-- NULL when a video has no sound.
ALTER TABLE facts ADD COLUMN audio_codec TEXT;
-- The frames kept of a video, as frames/<xx>/<item>/<milliseconds>.jpg.
CREATE TABLE frames(
  item TEXT NOT NULL,
  at_ms INTEGER NOT NULL,
  -- first, scene or interval
  why TEXT NOT NULL,
  PRIMARY KEY(item, at_ms)
) WITHOUT ROWID;
