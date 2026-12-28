-- Whether photos have a location, so that they aren't read again while they look the same. Only saves time: emptying it
-- is safe.
CREATE TABLE photo_locations (
  path          TEXT NOT NULL,                -- within the import folder
  size          INTEGER NOT NULL,             -- in bytes
  modified_ns   INTEGER NOT NULL,             -- nanoseconds since 1970
  has_location  INTEGER NOT NULL CHECK (has_location IN (0, 1)),
  PRIMARY KEY (path, size, modified_ns)
) STRICT, WITHOUT ROWID;
