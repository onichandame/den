# den Decisions

For current behavior, see [worktree refresh](#d-018-on-demand-indexing-and-embedding-reuse),
[the embedded encoder](#d-022-embed-one-encoder-in-the-executable) and
[output modes](../README.md#reading-search-results). Retired decisions keep
their numbers so older references remain traceable.

## D-001: Git is authoritative

Saved files in the current Git worktree are the source of truth, including
eligible untracked drafts. The local index under `.den/` is rebuildable.
Never commit it.

## D-002: Tracking uses a Git attribute

Use Git's resolution of `den-knowledge` in [.gitattributes](../.gitattributes)
to select files. Existing documents need no frontmatter, IDs or review dates.
Selection says nothing about authority or freshness.

## D-003: Retired pre-commit indexing

The pre-commit integration was removed in 0.3.0. Search reads the saved
worktree file and leaves the staged blob untouched. A failed refresh
cannot block a Git commit. See [D-018](#d-018-on-demand-indexing-and-embedding-reuse).

## D-004: CLI flags are the configuration interface

Use explicit command-line flags for den configuration. There is no
application configuration through environment variables. D-014 covers
the terminal's standard color convention.

## D-005: Human judgment controls document lifecycle

Den may return search results and operational information. It does not
automatically classify contradictions, mark documents obsolete, supersede
documents, or delete documents. The user or agent makes those decisions.

## D-006: Self-verification requirement

The den implementation must verify its own document workflow using this file:

- no metadata is required to index it;
- the den tracking rule can select it;
- search returns its path and relevant line context;
- search sees an edit saved after staging and leaves the staged blob intact.

This requirement exists so the tool's design cannot drift away from the
workflow it is meant to support.

## D-007: File reading is outside den's scope

Den discovers relevant documents through search and returns paths, excerpts,
and line context. It does not provide an `open` or `read` command. Users and
agents already have tools to inspect and edit files.

## D-008: Evaluate Bekko with ONNX Runtime

The [ONNX experiment](BEKKO_EXPERIMENT.md) established that Bekko can
run locally. It remains an optional comparison tool. The shipped CLI
uses Candle (D-022).

## D-009: Retired runtime downloads and project model pins

D-022 moved revision selection to build time. Search ignores legacy
`.den/model.json` files and user model stores. See [upgrades](MODEL_STORAGE.md#upgrades).

## D-010: SQLx and library-backed indexing

The worker opens `.den/index.sqlite` through SQLx migrations and loads
the statically linked sqlite-vec extension on every connection. SQLite
stores vectors, hashes and source coordinates. Read excerpts from the
verified document bytes.

Use `text-splitter` with the embedded tokenizer for token budgets and
Tree-sitter for supported code languages. Publish changes in one transaction
after encoding succeeds. D-019 covers concurrent edits and deferred reads.

## D-011: Search ranks files and groups matching passages

Rank each file by its best valid chunk distance so repeated hits cannot
inflate its rank. Count files toward the result limit. Select passages by
relevance and merge overlapping or touching byte ranges without filling
gaps. Expand candidate retrieval when filtering or repeated files leave
too few results. Report incomplete coverage at the 4,096-candidate limit.
Ranking is semantic. D-013 and D-015 specify output order and limits.

## D-012: Markdown headings provide optional search context

At search time, parse the hash-validated source to attach its first H1 title
and section paths to each passage. A passage crossing headings reports each
covered section. Standard Markdown parsing excludes code-block pseudo-headings
and recognizes Setext headings and inline formatting. Missing titles or heading
levels require no document changes. Do not infer freshness or copy introductory
notices into excerpts. No database migration or index rebuild is needed.

## D-013: Text previews and JSON evidence

Default text output shows up to five files and one preview per file.
Explicit limits take precedence. Present multiple previews strongest first, with a title,
source path and first displayed line, section context and up to four body
lines. Keep distances and storage details in JSON.

For previews, retain the best original chunk inside each merged range.
A lower-ranked neighbor can otherwise move the beginning of an excerpt away
from the match. Within that chunk prefer the section with the most query
word overlap, breaking ties by source order. File ranking remains semantic.

JSON defaults to ten files and three passages per file. Return complete merged
text in source order, distances, hashes and exact locations. Both formats
validate source hashes before extracting any text. The existing index works
with either output format.

## D-014: Terminal presentation stays in the search client

The client formats Markdown for an interactive terminal after retrieving
the D-013 previews. Wrap by display width before applying styles. Literal
query highlights do not change semantic ranking, source positions or JSON.
Only local repository paths become terminal hyperlinks. Display Markdown
link labels and sanitize control characters from both queries and documents.

Use terminal color support, including the standard `NO_COLOR` convention,
to control styling and hyperlinks. Piped output keeps the plain D-013 text
layout with Markdown syntax. This change needs no index or daemon migration.

## D-015: Search reading modes

The default preview and JSON contracts from D-013 remain unchanged.
Choose at most one of `--compact`, `--full`, `--debug` and `--json`. Explicit
file and passage limits take precedence. Compact requests ten files and one
preview per file by default. Show only the best preview location with each
rank and title.

Full and debug request the same complete merged ranges as JSON. Full defaults
to five files and debug to ten, both with up to three passages per file.
Show the strongest passage first in these text modes. Preserve Markdown
source, whitespace and all covered section paths without the preview's line
cap. Debug also reports file and passage distances, hashes and exact half-open
byte and line/column ranges. The client handles presentation. These flags
require no changes to retrieval, the index or the daemon protocol.

## D-016: Context for short previews

For a heading-only hit, read a bounded excerpt from the same hash-validated
source after the heading. Stop at the next heading of any level. If there
is no body, keep just the heading in the title or section path. The location
and excerpt hash follow the displayed source range.

For a hit inside a Markdown table, the worker can supply the original header
and the missing start of a row as optional layout context. Only the terminal
preview uses this context. Keep the hit's location and hash independent of
the added header. Preserve semantic ranking and the original merged ranges
for full, debug and JSON output. No reindexing is needed.

In compact terminal output, shorten long paths to keep titles and line
numbers visible. Use the full path for OSC 8 links and piped output.

## D-017: Retired staged line ending conversion

Under D-018, byte offsets and hashes always refer to the saved worktree
bytes, including CRLF, even when Git normalizes the staged file to LF.

## D-018: On-demand indexing and embedding reuse

**Accepted for 0.3.0.** Each Git worktree has its own worker and one
active index. Search refreshes this index from saved files before retrieval.
There is no file watcher, background scan or separate embedding cache.
Reuse compatible vectors from the current index during incremental updates.

This extends D-001 and D-002. Apply `den-knowledge` to tracked paths and
to untracked paths that pass Git's standard ignore rules. Never stage a
draft. An edit to an already staged file is searchable immediately. The
worktree bytes, including CRLF, determine hashes and positions.

Version 0.3.0 removed `den index` and `den install-hook`. See the
[legacy hook cleanup instructions](DOCUMENT_MAINTENANCE.md#on-demand-indexing).

## D-019: Single-pass refresh and deferred document reads

**Accepted for 0.3.1.** Store file identity, link status and a refresh
start time in SQLite.
Reconcile Git paths every search, including after a worker restart.
Reuse a regular file's indexed hash only when its identity matches and
its write and change times are old enough. A directory swap can preserve
all document timestamps.
An edit during encoding may appear on the next request. This replaces
the pre-publication rescan and retry rule. Retain atomic SQLite publication.

Use each document's captured text, a bounded worker cache or a deferred
read verified against the indexed hash. Keep source coordinates tied to
the returned bytes. See [incremental reads](DAEMON.md#incremental-reads)
for timestamp assumptions and recovery.

## D-020: Offline search

Since 0.3.2, complete releases can search offline from the first query.
D-022 replaced the separate model and runtime files with one executable.

## D-021: Quantize the Bekko token table

Use signed INT4 weights in groups of 32. This reduced download size
while retaining the tokenizer, transformer layers and 384-dimensional
output. Larger groups scored lower on SciFact in the
[candidate study](EMBEDDING_CANDIDATES.md#decision). Include the actual
weight digest in the index fingerprint to prevent reuse across conversions
of the same upstream revision.

## D-022: Embed one encoder in the executable

Since 0.3.5, pin one full Bekko commit at build time. Embed its compressed INT4
weights, tokenizer and notice with the Candle CPU implementation.
This supersedes the writable model store and project pins in D-009
and the adjacent runtime and model directory in D-020. Keep the
block-32 quantization from D-021. Users switch models by upgrading den.
Leave existing pins and caches untouched. The worker checks compatibility
on connection and the index records the actual encoder identity.

See [model packaging](MODEL_STORAGE.md) and the [runtime study](RUNTIME_COST.md).
