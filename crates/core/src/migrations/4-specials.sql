-- What is special about videos, so that they aren't read again while they look the same. Only saves time: emptying it is
-- safe, and is needed once there is a new kind to look for.
CREATE TABLE video_specials (
  path          TEXT NOT NULL,                -- within the folder it was found in
  size          INTEGER NOT NULL,             -- in bytes
  modified_ns   INTEGER NOT NULL,             -- nanoseconds since 1970
  specials      TEXT NOT NULL,                -- a JSON list
  PRIMARY KEY (path, size, modified_ns)
) STRICT, WITHOUT ROWID;
