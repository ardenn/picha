-- Whether the server no longer had the file at the last sync, although it once did. It was then deleted there, so it
-- isn't uploaded again.
ALTER TABLE uploads ADD COLUMN is_deleted INTEGER NOT NULL DEFAULT 0 CHECK (is_deleted IN (0, 1));
