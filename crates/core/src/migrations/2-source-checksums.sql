-- Checksums of files that were read from a source, so that they aren't read again while they look the same. Only saves
-- time: emptying it is safe. Rows don't say which source they came from, as many cards can't be told apart.
CREATE TABLE source_checksums (
  path         TEXT NOT NULL,                -- within the source
  size         INTEGER NOT NULL,             -- in bytes
  modified_ns  INTEGER NOT NULL,             -- nanoseconds since 1970
  sha1         BLOB NOT NULL CHECK (length(sha1) = 20),
  PRIMARY KEY (path, size, modified_ns)
) STRICT, WITHOUT ROWID;
