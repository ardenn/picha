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
