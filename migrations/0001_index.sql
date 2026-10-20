CREATE TABLE index_config (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    fingerprint TEXT NOT NULL,
    config_json TEXT NOT NULL,
    source_kind TEXT NOT NULL CHECK (source_kind IN ('worktree', 'staged')),
    source_revision TEXT,
    generation INTEGER NOT NULL
);

CREATE TABLE files (
    id INTEGER PRIMARY KEY,
    path TEXT NOT NULL UNIQUE,
    source_hash TEXT NOT NULL CHECK (length(source_hash) = 64),
    splitter TEXT NOT NULL
);

CREATE TABLE chunks (
    id INTEGER PRIMARY KEY,
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    start_byte INTEGER NOT NULL CHECK (start_byte >= 0),
    end_byte INTEGER NOT NULL CHECK (end_byte > start_byte),
    start_line INTEGER NOT NULL CHECK (start_line > 0),
    start_column INTEGER NOT NULL CHECK (start_column > 0),
    end_line INTEGER NOT NULL CHECK (end_line > 0),
    end_column INTEGER NOT NULL CHECK (end_column > 0),
    source_hash TEXT NOT NULL CHECK (length(source_hash) = 64),
    UNIQUE(file_id, start_byte, end_byte)
);
CREATE INDEX chunks_source_hash ON chunks(source_hash);
CREATE INDEX chunks_file_id ON chunks(file_id);

CREATE VIRTUAL TABLE chunk_vectors USING vec0(
    chunk_id INTEGER PRIMARY KEY,
    embedding FLOAT[384] distance_metric=cosine
);
