-- NULL identities and cutoffs require a content check on the first refresh.
ALTER TABLE files ADD COLUMN file_identity BLOB;
ALTER TABLE files ADD COLUMN is_link INTEGER NOT NULL DEFAULT 0 CHECK (is_link IN (0, 1));
ALTER TABLE index_config ADD COLUMN refresh_started_ns INTEGER;
