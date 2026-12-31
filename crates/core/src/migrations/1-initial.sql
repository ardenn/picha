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
  -- Whether the server no longer had the file at the last sync, although it once did. It was then deleted there, so it
  -- isn't uploaded again.
  is_deleted   INTEGER NOT NULL DEFAULT 0 CHECK (is_deleted IN (0, 1)),
  PRIMARY KEY (server, sha1)
) STRICT, WITHOUT ROWID;

-- Files that a server has with other contents, as they were changed before an upload without Picha. They were recognised
-- by their name and time. One that wasn't copied has an empty `import_path` in `imports`.
CREATE TABLE matches (
  server       TEXT NOT NULL,                -- its ID in the settings
  sha1         BLOB NOT NULL CHECK (length(sha1) = 20),
  asset_id     TEXT NOT NULL,                -- what the server calls the changed file
  is_rejected  INTEGER NOT NULL DEFAULT 0 CHECK (is_rejected IN (0, 1)),  -- whether the user said it is another photo
  PRIMARY KEY (server, sha1)
) STRICT, WITHOUT ROWID;

-- Photos and videos that the user had left out of Immich before importing them, so they aren't uploaded by themselves.
CREATE TABLE passed_over (
  sha1     BLOB PRIMARY KEY CHECK (length(sha1) = 20),
  -- Whether the user left it out by hand, and not because a comparison with Immich took it as passed over.
  by_user  INTEGER NOT NULL DEFAULT 0 CHECK (by_user IN (0, 1))
) STRICT, WITHOUT ROWID;

-- Photos and videos in a source that the user doesn't want to import. One that was imported after all stays in here, but
-- `imports` counts for more.
CREATE TABLE declined (
  sha1  BLOB PRIMARY KEY CHECK (length(sha1) = 20)
) STRICT, WITHOUT ROWID;

-- Whether photos have a location, so that they aren't read again while they look the same. Only saves time: emptying it
-- is safe.
CREATE TABLE photo_locations (
  path          TEXT NOT NULL,                -- within the import folder
  size          INTEGER NOT NULL,             -- in bytes
  modified_ns   INTEGER NOT NULL,             -- nanoseconds since 1970
  has_location  INTEGER NOT NULL CHECK (has_location IN (0, 1)),
  PRIMARY KEY (path, size, modified_ns)
) STRICT, WITHOUT ROWID;

-- What is special about videos, so that they aren't read again while they look the same. Only saves time: emptying it is
-- safe, and is needed once there is a new kind to look for.
CREATE TABLE video_specials (
  path          TEXT NOT NULL,                -- within the folder it was found in
  size          INTEGER NOT NULL,             -- in bytes
  modified_ns   INTEGER NOT NULL,             -- nanoseconds since 1970
  specials      TEXT NOT NULL,                -- a JSON list
  PRIMARY KEY (path, size, modified_ns)
) STRICT, WITHOUT ROWID;

-- When photos and videos say they were taken, so that they aren't read again while they look the same. Only saves time:
-- emptying it is safe.
CREATE TABLE recorded_times (
  path          TEXT NOT NULL,                -- within the folder it was found in
  size          INTEGER NOT NULL,             -- in bytes
  modified_ns   INTEGER NOT NULL,             -- nanoseconds since 1970
  taken         TEXT,                         -- what the camera's clock said, NULL if it isn't recorded
  utc_offset    INTEGER,                      -- of that clock, in seconds, NULL if it isn't recorded
  time_zone     TEXT,                         -- of the place, such as 'America/Barbados', NULL if that isn't known
  PRIMARY KEY (path, size, modified_ns)
) STRICT, WITHOUT ROWID;

-- Changes made to metadata, so that they can be undone. Each batch is what was done in one go.
CREATE TABLE edit_batches (
  id           INTEGER PRIMARY KEY,
  description  TEXT NOT NULL,                 -- shown on screen
  created_at   TEXT NOT NULL CHECK (created_at GLOB '????-??-??T??:??:??Z'),
  undoes       INTEGER REFERENCES edit_batches (id)
) STRICT;

-- Saved just before a file is replaced. If that then didn't happen, the file still has its old checksum.
CREATE TABLE edited_files (
  id               INTEGER PRIMARY KEY,
  batch            INTEGER NOT NULL REFERENCES edit_batches (id),
  path             TEXT NOT NULL,             -- within the import folder
  old_sha1         BLOB NOT NULL CHECK (length(old_sha1) = 20),
  new_sha1         BLOB NOT NULL CHECK (length(new_sha1) = 20),
  old_modified_ns  INTEGER NOT NULL,          -- nanoseconds since 1970
  UNIQUE (batch, path)
) STRICT;

CREATE TABLE edited_tags (
  file       INTEGER NOT NULL REFERENCES edited_files (id),
  tag        TEXT NOT NULL,                   -- as exiftool calls it, with its group, such as `ExifIFD:CreateDate`
  old_value  TEXT,                            -- NULL if the file didn't have it
  new_value  TEXT,
  PRIMARY KEY (file, tag)
) STRICT, WITHOUT ROWID;

-- What Picha was asked to do, and how that went. Nothing here is changed once a job has ended.
CREATE TABLE jobs (
  id           INTEGER PRIMARY KEY,
  kind         TEXT NOT NULL CHECK (kind IN ('import', 'upload', 'edit')),
  name         TEXT NOT NULL,                 -- the source's name, the server's ID, or a description of the change
  folder       TEXT,                          -- that `job_files.path` is within, NULL if it isn't known
  started_at   TEXT NOT NULL CHECK (started_at GLOB '????-??-??T??:??:??Z'),
  ended_at     TEXT CHECK (ended_at GLOB '????-??-??T??:??:??Z'),  -- NULL if it hasn't ended, or that isn't known
  paused_s     INTEGER NOT NULL DEFAULT 0,    -- how many seconds of that time it was paused
  outcome      TEXT CHECK (outcome IN ('completed', 'cancelled', 'failed')),  -- NULL if it runs, or was interrupted
  error        TEXT,                          -- why all of it failed
  known        INTEGER NOT NULL DEFAULT 0,    -- how many files were dealt with by earlier jobs, so they aren't listed
  not_reached  INTEGER NOT NULL DEFAULT 0,    -- how many files were left when it ended early
  edit_batch   INTEGER UNIQUE REFERENCES edit_batches (id)
) STRICT;

CREATE TABLE job_files (
  id      INTEGER PRIMARY KEY,
  job     INTEGER NOT NULL REFERENCES jobs (id),
  path    TEXT,                               -- NULL if an error doesn't say which file it is about
  sha1    BLOB CHECK (length(sha1) = 20),     -- NULL if it couldn't be read. After the change, for metadata.
  size    INTEGER,                            -- in bytes
  result  TEXT NOT NULL CHECK (result IN ('done', 'left_out', 'failed')),
  reason  TEXT,                               -- a word for why it was left out, or the error
  UNIQUE (job, path)
) STRICT;
