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

-- Earlier changes to metadata.
INSERT INTO jobs (kind, name, started_at, outcome, edit_batch)
SELECT 'edit', description, created_at, 'completed', id FROM edit_batches
WHERE EXISTS (SELECT 1 FROM edited_files WHERE batch = edit_batches.id) ORDER BY id;

INSERT INTO job_files (job, path, sha1, result)
SELECT jobs.id, path, new_sha1, 'done' FROM edited_files JOIN jobs ON jobs.edit_batch = edited_files.batch
ORDER BY edited_files.id;
