-- Photos and videos that the user had left out of Immich before importing them, so they aren't uploaded by themselves.
CREATE TABLE passed_over (
  sha1  BLOB PRIMARY KEY CHECK (length(sha1) = 20)
) STRICT, WITHOUT ROWID;
