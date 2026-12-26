# den Handoff

**Scope** — The tracked-file requirement, commit hook and manual indexing
instructions below describe the original design through 0.2.0. For 0.3.0,
follow [D-018](decisions.md#d-018-on-demand-indexing-and-embedding-reuse)
and the [indexing roadmap](DOCUMENT_MAINTENANCE.md#on-demand-indexing).
See the [agent guide](../AGENTS.md) for the current CLI. The historical
model store and ONNX deployment sections below are superseded by the
[single-file build](MODEL_STORAGE.md).

## 1. Purpose

`den` is a local-first semantic search and Git integration tool for repository
knowledge. It is intended to let an agent or a user search the repository's
existing Markdown and other tracked documents with high recall and useful
ranking, while keeping Git files as the source of truth.

The immediate problem is search efficiency and retrieval accuracy. The system
must not require the repository to migrate to a new document format before old
documents become searchable. It must also fit a normal Git workflow: files are
edited normally, and the index is updated from the exact staged content when a
commit is prepared.

This project is independent of `quantor-master` and must not modify the
engineering repository `../quantor`.

## 2. Confirmed design decisions

### 2.0 Warm daemon for search

The embedding model and ONNX Runtime are too expensive to initialize for each
one-off query. A [per-repository daemon](DAEMON.md) owns one SQLite pool
and one Bekko model. Clients exchange newline-delimited JSON over a Unix
socket or a Windows named pipe. `den search` and `den index` start the
worker on demand. `den daemon start` starts it in the background and
verifies its response. Use `--foreground` for process supervision.
Git files and the SQLite index retain the roles defined below.

### 2.1 Git remains authoritative

- Git-tracked source files are the canonical knowledge source.
- The semantic index is a rebuildable local derivative.
- The index must never become the only copy of a document.
- The index must not be committed to the repository.
- A checkout on another machine can rebuild the index from Git files.

### 2.2 No metadata gate

Do not require YAML frontmatter, document IDs, status fields, or a new naming
scheme for a file to enter the index. Existing documents must be searchable
without editing them first.

Metadata may be added later as optional ranking or display information, but it
must never be a prerequisite for indexing. Path, extension, Git status, and
the tracking rules are sufficient for the first version.

### 2.3 Tracking is configured like `.gitattributes`

The repository owner chooses which files are knowledge inputs through a Git
attribute. The exact attribute name is an implementation choice, but the
intended usage is:

```gitattributes
AGENTS.md den-knowledge
docs/*.md den-knowledge
model/**/*.md den-knowledge
artifacts/**/*.md den-knowledge

*.csv -den-knowledge
*.parquet -den-knowledge
*.bin -den-knowledge
model/**/*.txt -den-knowledge
```

The rule answers only one question: should this path be indexed? It does not
encode document status, authority, lifecycle, or a document type taxonomy.

The implementation must use Git's attribute resolution rather than a second
unrelated glob configuration wherever practical. It must handle negated
patterns and repository-relative paths consistently with Git.

### 2.4 Commit-time indexing is mandatory

The main automatic workflow is a Git `pre-commit` hook:

```text
git commit
  -> inspect staged paths
  -> resolve the den tracking attribute
  -> read the staged blob content, not the worktree content
  -> incrementally update the local index
  -> verify the index update succeeded
  -> allow the commit only on success
```

If a tracked knowledge file is staged, the hook must make the index reflect
the exact staged version before Git completes the commit. It must not index
unstaged edits that are still only in the worktree.

If indexing or index validation fails, the hook exits non-zero and blocks the
commit. A user may use the normal Git `--no-verify` escape hatch for recovery,
but den should print that the index update was bypassed. The first version
does not need to invent a second bypass mechanism.

The hook should be idempotent. Running it repeatedly for the same staged tree
must not duplicate documents or corrupt the index.

### 2.5 CLI is the manual interface

The same executable used by the hook must expose explicit commands for users
and agents. The initial command surface is:

```text
den install-hook
den index
den index --staged
den search <query>
den status
```

The exact CLI syntax may change during implementation, but the following
semantics are fixed:

- `index --staged` processes the staged Git snapshot.
- `index` processes tracked knowledge files from the current checkout.
- `index --all` discards the existing file/chunk decisions and recreates the
  selected derivative content.
- `search` works without requiring metadata.
- `status` reports whether the index is present, its source revision, and
  whether it is stale relative to the current Git state.

### 2.6 Local-first operation

The normal path must work without a hosted service, remote vector database, or
network connection after dependencies and embedding models are installed.

The search layer should use a local hybrid index:

- lexical search for exact identifiers, paths, numbers, formulas, and code;
- vector search for conceptual and Chinese/English paraphrase queries;
- rank fusion or local reranking when both signals are available.

QMD was an initial candidate, but den now uses SQLx-managed SQLite with the
statically linked sqlite-vec extension. The approved embedding experiment is
Bekko a8m with ONNX Runtime. QMD is not a dependency.

### 2.7 Index storage

The local index and its operational state belong under a repository-local
ignored directory, for example:

```text
.den/
  model.json
  index.sqlite
  index.lock
```

The directory name and schema are implementation details, but these properties
are required:

- ignored by Git;
- index state is safe to delete and rebuild; preserve `model.json` when the
  exact model version must be retained;
- keyed to the repository and source snapshot;
- protected against concurrent CLI and hook writers;
- no source document is lost if the index is deleted.

`den index` automatically runs SQLx migrations. It freezes the selected
worktree or staged Git snapshot, splits files with `text-splitter`, embeds them
with the pinned Bekko tokenizer/model, and publishes changes in one SQLite
transaction. The database stores paths, full file hashes, byte and line/column
spans, chunk hashes, and vectors; it does not store document text. Interactive
progress is suppressed by `--json`. The source snapshot and pipeline
fingerprint prevent changed model, tokenizer, splitter, grammar, or chunk
settings from silently sharing an old vector space. Unchanged chunks reuse
existing vectors.

## 3. Search result contract

`den search` should return enough context for an agent to use a result without
opening many files manually:

- repository-relative path;
- heading or nearest structural anchor when available;
- line number or line span;
- matched excerpt;
- lexical/vector/hybrid score when available;
- whether the result comes from staged content or the current checkout.

The result format should support both human-readable terminal output and a
machine-readable JSON mode. Search must preserve exact path and line
references because quant research decisions often depend on a particular
formula, threshold, date range, or artifact.

## 4. Commit and staged-content correctness

This is the highest-risk part of the implementation.

The hook must not simply run a search indexer over the filesystem. That would
index changes the user did not stage. Instead, for every staged knowledge path:

1. resolve whether the path has the den tracking attribute;
2. read the staged blob through Git (`git show :path` or an equivalent Git
   plumbing operation);
3. pass that content and its repository-relative path to the indexer;
4. remove the indexed document if the staged version is a deletion;
5. validate that the index update completed before returning success.

The implementation should first support ordinary files and deletions. Rename
handling can be derived from the staged path set: remove old paths and index
new paths.

Do not let a failed index update leave a partially committed in-memory state
that is silently treated as current. Use a transaction, temporary index, or
recoverable journal appropriate to the chosen backend.

## 5. What den must not decide

Den is an indexing and retrieval tool. It must not become an autonomous
knowledge curator.

The following decisions belong to the agent or user:

- whether two documents contradict each other;
- which document is obsolete;
- whether a document should be archived or deleted;
- whether a newer result supersedes an older research conclusion;
- whether a search result is authoritative enough to guide an action.

Den may show documents, timestamps, paths, revisions, and search statistics,
but it must not automatically classify, delete, supersede, or hide documents
because of those signals.

Do not implement a family of fine-grained `audit conflicts`, `audit stale`,
`unused`, or automatic cleanup commands in the first version. If a future
version records query or result usage, that data is for human/agent review and
does not drive automatic lifecycle decisions.

## 6. Suggested implementation phases

### Phase 1: repository and Git integration

- initialize the Rust CLI with `clap` or an equivalent argument parser;
- discover the repository root;
- resolve the den Git attribute for paths;
- enumerate staged paths and read staged blobs;
- install and run a `pre-commit` hook;
- provide a no-op or simple lexical index to validate the lifecycle.

### Phase 2: local hybrid search backend

- query sqlite-vec for vector candidates;
- read current source files and reject candidates whose full file or chunk hash
  no longer matches;
- return source text and exact position with an explicit stale-index warning;
- add lexical FTS5 search and reciprocal-rank hybrid ranking.

### Phase 3: correctness and recovery

- test additions, edits, deletions, renames, partial staging, and repeated
  hook execution;
- verify unstaged worktree content never enters a staged index update;
- make update failures block the commit;
- make interrupted updates recoverable or safely rebuildable;
- document local model/backend prerequisites.

### Phase 4: agent integration

- expose a stable JSON search contract;
- optionally expose an MCP adapter later;
- keep CLI behavior usable without an agent framework;
- add examples for searching research decisions, model cards, parity assets,
  and experiment reports.

## 7. Acceptance criteria

The implementation is acceptable when all of the following are true:

1. A legacy Markdown file with no frontmatter is indexed and searchable.
2. A file selected by the Git tracking attribute is indexed; an excluded file
   is not.
3. A staged edit is visible after the hook, while an unstaged edit is not.
4. A staged deletion removes the document from the index.
5. A failed index update prevents `git commit` from completing.
6. Re-running the hook for the same staged tree is idempotent.
7. Deleting the local index and running `den index --all` restores search.
8. Search returns exact path and line context as well as semantic matches.
9. The tool never automatically decides that a document is contradictory,
   obsolete, or safe to delete.
10. The repository remains usable when den's local derivative directory is
    absent.

## 8. Non-goals for the first version

- migrating existing documents to frontmatter;
- creating a new decision-document taxonomy;
- building a hosted knowledge service;
- committing vector indexes or embedding caches;
- automatic conflict resolution or stale-document deletion;
- changing `quantor-master` or `../quantor`;
- implementing a custom vector database;
- making search statistics a gate for document lifecycle changes.

## 9. Development handoff

The next agent owns implementation of this handoff in `workspace/den`. It
should inspect the current directory before changing files, validate the
chosen QMD integration rather than assuming it, and keep the first patch
small enough to test end to end. The agent should report implementation
decisions that differ from this document and update this handoff only when a
user-confirmed requirement changes.
