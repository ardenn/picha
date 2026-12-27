-- What each server is known to have, as of the last sync with it. Goes by contents, so a new file with the name of an old
-- one doesn't count as uploaded.
CREATE TABLE uploads (
  server       TEXT NOT NULL,                -- its ID in the settings
  sha1         BLOB NOT NULL CHECK (length(sha1) = 20),
  asset_id     TEXT NOT NULL,                -- what the server calls the file
  recorded_at  TEXT NOT NULL CHECK (recorded_at GLOB '????-??-??T??:??:??Z'),
  PRIMARY KEY (server, sha1)
) STRICT, WITHOUT ROWID;
