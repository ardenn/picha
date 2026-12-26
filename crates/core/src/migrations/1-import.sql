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
