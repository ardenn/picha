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
