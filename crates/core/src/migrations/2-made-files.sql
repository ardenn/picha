-- Photos and videos that Picha made from another file, which are left out of uploads until the user includes them. Goes
-- by contents. A change to the metadata of either file adds a row, as the change may not get as far as replacing the
-- file.
CREATE TABLE made_files (
  sha1         BLOB NOT NULL CHECK (length(sha1) = 20),
  source_sha1  BLOB NOT NULL CHECK (length(source_sha1) = 20),  -- the file it was made from
  recipe       TEXT NOT NULL,                 -- how it was made, in JSON
  PRIMARY KEY (sha1, source_sha1)
) STRICT, WITHOUT ROWID;

CREATE INDEX made_files_by_source ON made_files (source_sha1);

-- Allows jobs of the kind `make`. SQLite can't change a `CHECK`, so the table is made again, and with it the one that
-- refers to it, as rows that are referred to can't be deleted.
CREATE TABLE new_jobs (
  id           INTEGER PRIMARY KEY,
  kind         TEXT NOT NULL CHECK (kind IN ('import', 'upload', 'edit', 'make')),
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

CREATE TABLE new_job_files (
  id      INTEGER PRIMARY KEY,
  job     INTEGER NOT NULL REFERENCES new_jobs (id),  -- renaming that table below changes this too
  path    TEXT,                               -- NULL if an error doesn't say which file it is about
  sha1    BLOB CHECK (length(sha1) = 20),     -- NULL if it couldn't be read. After the change, for metadata.
  size    INTEGER,                            -- in bytes
  result  TEXT NOT NULL CHECK (result IN ('done', 'left_out', 'failed')),
  reason  TEXT,                               -- a word for why it was left out, or the error
  UNIQUE (job, path)
) STRICT;

INSERT INTO new_jobs (id, kind, name, folder, started_at, ended_at, paused_s, outcome, error, known, not_reached,
                      edit_batch)
SELECT id, kind, name, folder, started_at, ended_at, paused_s, outcome, error, known, not_reached, edit_batch FROM jobs;
INSERT INTO new_job_files (id, job, path, sha1, size, result, reason)
SELECT id, job, path, sha1, size, result, reason FROM job_files;

DROP TABLE job_files;
DROP TABLE jobs;
ALTER TABLE new_jobs RENAME TO jobs;
ALTER TABLE new_job_files RENAME TO job_files;
