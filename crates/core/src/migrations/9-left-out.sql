-- Whether the user left it out by hand, and not because a comparison with Immich took it as passed over.
ALTER TABLE passed_over ADD COLUMN by_user INTEGER NOT NULL DEFAULT 0 CHECK (by_user IN (0, 1));
