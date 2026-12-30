-- Photos and videos in a source that the user doesn't want to import. One that was imported after all stays in here, but
-- `imports` counts for more.
CREATE TABLE declined (
  sha1  BLOB PRIMARY KEY CHECK (length(sha1) = 20)
) STRICT, WITHOUT ROWID;
