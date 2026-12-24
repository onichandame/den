-- Existing indexes keep exact-byte verification until the next staged index.
ALTER TABLE files ADD COLUMN allow_crlf INTEGER NOT NULL DEFAULT 0 CHECK (allow_crlf IN (0, 1));
