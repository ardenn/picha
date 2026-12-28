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
  sha1  BLOB PRIMARY KEY CHECK (length(sha1) = 20)
) STRICT, WITHOUT ROWID;
