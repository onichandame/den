# den Decisions

This file is deliberately ordinary Markdown. It has no required frontmatter;
den must be able to index and retrieve it as an existing document.

## D-001: Git is authoritative

Git-tracked source documents are the canonical knowledge source. The semantic
index is a local, rebuildable derivative and is never committed.

## D-002: Tracking uses a Git attribute

The repository owner selects knowledge files with a den-specific Git attribute
similar to `.gitattributes`. The rule answers only whether a path is indexed.
It does not require document metadata or impose a document taxonomy.

## D-003: The commit hook indexes staged content

The pre-commit integration must read the exact staged blob for each selected
path. It must not index unstaged worktree edits. A failed index update blocks
the commit; repeated updates for the same staged tree are idempotent.

## D-004: CLI flags are the configuration interface

The first version exposes configuration through explicit command-line flags.
It does not parse application configuration from environment variables. D-009
adds the standard XDG storage location as a scoped exception, overridable by a
CLI flag. Manual CLI commands and the pre-commit hook use the same executable.

## D-005: Human judgment controls document lifecycle

Den may return search results and operational information. It does not
automatically classify contradictions, mark documents obsolete, supersede
documents, or delete documents. The user or agent makes those decisions.

## D-006: Self-verification requirement

The den implementation must verify its own document workflow using this file:

- no metadata is required to index it;
- the den tracking rule can select it;
- search returns its path and relevant line context;
- staged indexing uses the staged version.

This requirement exists so the tool's design cannot drift away from the
workflow it is meant to support.

## D-007: File reading is outside den's scope

Den discovers relevant documents through search and returns paths, excerpts,
and line context. It does not provide an `open` or `read` command. Users and
agents already have tools to inspect and edit files.

## D-008: Evaluate Bekko with ONNX Runtime

The first embedding prototype uses `hotchpotch/bekko-embedding-v1-a8m`
with ONNX Runtime through the Rust `ort` binding. This is a feasibility
experiment, not final approval of the model or distribution format.

Keep model files outside Git. D-009 defines runtime downloads; explicit local
model/tokenizer overrides remain available in the prototype. Supply the runtime
path through a CLI flag. Encode raw text without query/document prefixes. Apply
attention-mask mean pooling, optional Matryoshka truncation, then L2
normalization.

The original sub-100-MB distribution objective remains unresolved: the
author-recommended ONNX model alone exceeds that limit. Report measured asset
sizes and actual retrieval behavior rather than assuming compliance.

## D-009: Pin model revisions and retain downloaded assets

Resolve the model repository's current Hugging Face commit on first use and
record its full SHA with the model name in `.den/model.json`. This pin refers
to the model, independently of the `hf-hub` crate version. Do not silently
follow remote updates. An explicit revision may replace the project pin.

Store downloaded assets under the user's persistent XDG data directory, with
`--data-dir` as an explicit override. These are retained application data, not
evictable cache. Project state must not contain machine-specific model paths.
Verify complete downloads before publishing references. See `MODEL_STORAGE.md`.

## D-010: SQLx and library-backed indexing

`den index` manages `.den/index.sqlite` through SQLx migrations and loads the
statically linked sqlite-vec extension on every connection. The index stores
vectors and source references, not source text. `text-splitter` uses the pinned
Bekko tokenizer for token budgets; Markdown, code, and text routes are selected
by filename type, with compiled Tree-sitter grammars for supported languages.

Indexing freezes the selected worktree or staged Git snapshot before chunking,
revalidates it before commit, and publishes changes in one transaction. A
failed encode or changed source leaves the prior index queryable. Progress is
interactive for humans and disabled for JSON output.

## D-011: Search ranks files and groups matching passages

Chunk embeddings remain the retrieval unit, but result limits count files.
A file ranks by its best valid chunk distance, never the sum of its hits.
The default is ten files and up to three passages per file. Select passages
by relevance, merge overlapping or touching byte ranges, and display them in
source order with exact positions and hashes. Do not include text across gaps.
JSON and terminal output use the same grouping. Expand candidate retrieval
when filtering or repeated files leave too few results; warn if the 4096-hit
ceiling prevents filling the requested file count. Search is semantic only;
lexical and hybrid placeholders are not exposed.

## D-012: Markdown headings provide optional search context

At search time, parse the hash-validated source to attach its first H1 title
and section paths to each passage. A passage crossing headings reports each
covered section. Standard Markdown parsing excludes code-block pseudo-headings
and recognizes Setext headings and inline formatting. Missing titles or heading
levels require no document changes. Do not infer freshness or copy introductory
notices into excerpts. No database migration or index rebuild is needed.

## D-013: Text previews and JSON evidence

The text defaults and display order in D-011 change for interactive and piped
text output. Show up to five files and one preview per file. Explicit limits
take precedence. Present multiple previews strongest first, with a title,
source path and first displayed line, section context and up to four body
lines. Keep distances and storage details in JSON.

For previews, retain the best original chunk inside each merged range.
A lower-ranked neighbor can otherwise move the beginning of an excerpt away
from the match. Within that chunk prefer the section with the most query
word overlap, breaking ties by source order. File ranking remains semantic.

JSON retains D-011's defaults of ten files and three passages, complete merged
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

## D-017: Git line ending conversion

For text files that Git normalizes to LF on staging, a CRLF checkout
is valid if removing the extra carriage returns reproduces the indexed
file hash. Verify chunk hashes and interpret JSON byte offsets in that
LF representation. Worktree indexing and files marked `-text` require
byte-for-byte matches. Refresh the conversion rule even when a change
to Git attributes leaves the file contents and vectors unchanged.

## D-018: On-demand indexing and embedding reuse

**Accepted for 0.3.0.** Each Git worktree has its own worker and one
active index. Search refreshes this index from saved files before retrieval.
There is no file watcher, background scan or separate embedding cache.
Reuse compatible vectors from the current index during incremental updates.

This extends D-001 and D-002. Apply `den-knowledge` to tracked paths and
to untracked paths that pass Git's standard ignore rules. Never stage a
draft. An edit to an already staged file is searchable immediately. The
worktree bytes, including CRLF, determine hashes and positions.

This replaces the staged indexing and hook requirements in D-003, D-006,
D-010 and D-017. Retain atomic publication and verify that search leaves
staged blobs untouched. Version 0.3.0 removes `den index` and
`den install-hook`. See the [upgrade instructions](../README.md#upgrading-to-030)
and [maintenance roadmap](DOCUMENT_MAINTENANCE.md#on-demand-indexing).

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

## D-020: Ship offline search assets with den

**Accepted for 0.3.2.** Distribute the pinned Bekko weights, tokenizer
and platform ONNX Runtime with the executable in each release archive.
Verify them and use them in place. This supersedes first-use downloads
in D-008 and D-009 and accepts a compressed distribution above 100 MB.

Search and worker startup only read local assets. Honor the full project
revision even if it differs from the bundle. Preserve explicit model
fetches and the persistent store for other revisions and source builds.
See [model storage](MODEL_STORAGE.md) for release preparation.

## D-021: Quantize the bundled Bekko token table

**Accepted for 0.3.4.** Use signed INT4 weights in groups of 32 for the
default offline bundle.
Keep the transformer layers, tokenizer and 384-dimensional output unchanged.
Perform the conversion at packaging time and verify the derived model
before shipping and loading it. See the [candidate results](EMBEDDING_CANDIDATES.md).

Keep the full upstream commit in the project pin. Include the actual
ONNX file digest in the index fingerprint so switching weights at the
same revision rebuilds the vectors on the next search by the new worker.

## D-022: Embed one encoder in the executable

Select one Bekko revision at build time. Embed its compressed INT4
weights, tokenizer and notice with the Candle CPU implementation.
This supersedes the writable model store and project pins in D-009
and the adjacent runtime and model directory in D-020. Keep the
block-32 quantization from D-021. Users switch models by upgrading den.
Leave existing pins and caches untouched. The worker checks compatibility
on connection and the index records the actual encoder identity.

See [model packaging](MODEL_STORAGE.md) and the [runtime study](RUNTIME_COST.md).
