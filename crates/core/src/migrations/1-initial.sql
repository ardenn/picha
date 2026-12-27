-- Folders to import from.
CREATE TABLE sources (
  id    INTEGER PRIMARY KEY,
  path  TEXT NOT NULL UNIQUE,
  name  TEXT NOT NULL                        -- shown on screen; two sources can have the same one
) STRICT;

-- What has been imported. A row outlives its file, so that deleting the file doesn't bring it back.
CREATE TABLE imports (
  sha1         BLOB PRIMARY KEY CHECK (length(sha1) = 20),
  source_path  TEXT NOT NULL,                -- where it came from
  import_path  TEXT NOT NULL,                -- within the import folder
  imported_at  TEXT NOT NULL CHECK (imported_at GLOB '????-??-??T??:??:??Z')
) STRICT, WITHOUT ROWID;                     -- stores each checksum once instead of twice

-- Checksums of files that were read, so that they aren't read again while they look the same. Only saves time: emptying
-- it is safe. Rows don't say which folder they are about, as many cards can't be told apart.
CREATE TABLE file_checksums (
  path         TEXT NOT NULL,                -- within the source or the import folder
  size         INTEGER NOT NULL,             -- in bytes
  modified_ns  INTEGER NOT NULL,             -- nanoseconds since 1970
  sha1         BLOB NOT NULL CHECK (length(sha1) = 20),
  PRIMARY KEY (path, size, modified_ns)
) STRICT, WITHOUT ROWID;

-- What each server is known to have, as of the last sync with it. Goes by contents, so a new file with the name of an
-- old one doesn't count as uploaded.
CREATE TABLE uploads (
  server       TEXT NOT NULL,                -- its ID in the settings
  sha1         BLOB NOT NULL CHECK (length(sha1) = 20),
  asset_id     TEXT NOT NULL,                -- what the server calls the file
  recorded_at  TEXT NOT NULL CHECK (recorded_at GLOB '????-??-??T??:??:??Z'),
  PRIMARY KEY (server, sha1)
) STRICT, WITHOUT ROWID;
