# Document maintenance

Search refreshes saved documents on demand. A user or agent reviews the
source and decides which claims are outdated. Feedback and usage reports
are proposals only.

## On-demand indexing

Save a Markdown file directly under `docs/` and run `den search "your question"`.
The [repository rules](../.gitattributes) also select the root README,
agent guide and search skill. An eligible draft is searchable before
`git add`. No frontmatter or background watcher is required. If a file
contains 10 in HEAD, 20 in the Git staging area and 30 on disk, search
sees 30 and leaves 20 staged.

See the [quick start](../README.md#quick-start) for selection, ignore rules
and symlinks, [D-018 and D-019](decisions.md#d-018-on-demand-indexing-and-embedding-reuse)
for design rationale and [incremental reads](DAEMON.md#incremental-reads)
for cache invalidation. Run the [document checks](../AGENTS.md#document-verification)
when changing indexing or search.

Version 0.3.0 removed manual indexing and Git hook installation. Den leaves
existing hooks untouched. Remove calls to `den index` from old pre-commit
hooks while preserving any unrelated checks.

## Reviewing a document

Use the [search skill](../skills/den/SKILL.md) to find evidence and read
its surrounding section. Check the version and later decisions before
changing a claim. Keep useful measurements tied to the build that produced
them. Users and agents decide whether to edit, archive or delete a document
([D-005](decisions.md#d-005-human-judgment-controls-document-lifecycle)).
Den never blocks commits for document review.

The change-review prototype was retired before release. Across four
projects, 17 of 23 withheld edits appeared in the first five results.
Demoting passages that mentioned newly added identifiers reduced this to
16 and left the same 21 of 115 slots overlapping applied edits. Even using
the actual patch to exclude those passages recovered only one extra
target. These historical cases do not establish general performance.
Do not recreate automatic change review in the skill.

## Deferred proposals

Feedback, reranking and usage counters below are design notes. The CLI
does not collect votes or usage statistics. Neither proposal authorizes
automatic deletion or a recurring repository audit.

### P1 · Proposed binary feedback

#### One question per result

**Did this passage help with this query?** Use `good` when it did and `bad`
when it was irrelevant, misleading or unusable for the task. Skip anything
unread or uncertain. Silence has no score. No reason, rating scale or
per-search confirmation is required.

A future feedback workflow could reuse judgments an agent made while working.
Batch them at a natural stopping point. A human can use the same interface.
The proposed interface would accept one or more ID and vote pairs.

Give each eligible search result a short, repository-local feedback ID in
JSON and make it available in text output for manual feedback. Resolve the
ID to the query vector, embedding pipeline, original indexed chunk and source
version. A vote on one result can be corrected. Retrying it must not add
another vote. Reject expired or ambiguous IDs with a clear explanation.

The same historical paragraph may help answer “Why did v1 use JWT?” and
mislead someone asking “How do I log in today?”. Apply feedback to related
queries and the specific content version. A `good` vote cannot certify a
claim. A `bad` vote cannot distinguish a poor match from a factual error.
Neither vote authorizes a lifecycle decision.

#### Where feedback enters search

In [the current search pipeline](../src/search.rs), vector retrieval starts
with up to eight times the file limit in candidate chunks, capped at 4,096.
Selection can discard passages before the final file sort. Apply feedback
to validated original chunks **before** passage selection and file truncation.

```text
semantic candidates → path and source validation → feedback reranking
  → select and merge passages → rank files by best result → limit → render
```

Use the adjusted score consistently for the winning chunk, preview focus
and file order. Keep the original distance available in JSON and debug
output alongside the adjustment. Preserve source order in JSON, exact
locations, hashes and existing limits. Feedback can promote a candidate
outside the displayed results but cannot recover one outside the candidate
pool.

Bind the feedback ID to the original winning chunk before expanding a
preview or merging ranges. The displayed excerpt hash varies by mode.
For a first implementation, key the source by path, file hash, original
chunk range and chunk hash. Invalidate incompatible entries on content or
pipeline changes. This conservative choice loses some useful feedback when
unrelated parts of a file change. It prevents old votes following new text.

#### First ranking experiment

For query `q` and candidate chunk `c`, consider compatible votes for that
chunk. Let `y_i` be +1 for good and −1 for bad. Use a nonnegative weight
`w_i` based on similarity between the current and historical query vectors.
Give unrelated queries zero weight.

```text
feedback(q, c) = sum(w_i * y_i) / (k + sum(w_i))
rank_distance  = semantic_distance - alpha * feedback(q, c)
```

Lower distances rank first. Positive `k` dampens sparse evidence. Positive
`alpha` bounds the adjustment. Equal opposing votes cancel. With no
applicable votes, preserve the original order, including ties. Calibrate
the similarity cutoff, smoothing and maximum adjustment on replay data
before enabling reranking by default. Keep a semantic-only comparison path.

### P2 · Proposed retrieval frequency report

Count a file once per ordinary search that actually returns it, regardless
of how many passages it contributes. Exclude internal candidates, retries of
the same request, benchmarks and maintenance queries. Count
only completed output. A returned file may never have been read.

Maintain a repository search counter and per-file first observed time,
counter at first observation, return count, last return time and counter at
last return. For a never-returned file, measure from first observation and
display “never returned”. Count only searches in which the file was eligible.
For the first version, exclude path-restricted searches from both counters
so searches scoped elsewhere cannot inflate a file's inactivity.

An optional usage view under `den status` could show these counts during a
requested review. Keep existing readiness output and exit codes unchanged.
These examples compare files across repositories with different activity.

| Illustrative file | Last returned | Eligible searches since | Total returns |
| --- | --- | ---: | ---: |
| `active/docs/legacy-api.md` | 180 days ago | 3,000 | 12 |
| `quiet/docs/recovery.md` | 180 days ago | 3 | 2 |
| `active/docs/new-guide.md` | Never returned | 4 | 0 |

The first file has had many more opportunities to appear. Check whether
it is hard to retrieve, historical, rarely needed or worth consolidating.
Show the observation window and resets. A quiet repository, a new clone
and a rarely needed recovery guide all call for caution. Frequency alone
never changes ranking, hides a result or triggers deletion.

### Proposed local state and failure handling

Keep optional feedback and counters in ignored, repository-local storage
under `.den/`, separate from the rebuildable index. Git cannot reconstruct
past interactions. Reindexing should preserve compatible observations.
Clearing history must restore ordinary semantic search and start a fresh
observation window. Provide explicit CLI controls to disable collection
and clear history when these features ship.

Avoid storing raw queries, source text, agent conversations or user identity.
Keep pending ID mappings short-lived and bound retained feedback history.
Query embeddings can carry sensitive information. Keep them local and
discard pending vectors that receive no vote. Make writes idempotent across
concurrent clients. If history is unavailable, search should fall back to
semantic ranking and explicit feedback submissions should report failure.
No history failure should prevent indexing or committing.

## Verification for future work

Test feedback retry, correction, version isolation and promotion across
the display cutoff. With no votes, rankings must stay identical.
For counters, test exclusions, resets and idle repositories. Verify
that usage never changes ranking or source files.

For feedback, compare semantic and adjusted rankings on the same candidate
pool using the [retrieval benchmark](decision-retrieval-benchmark.md).
Keep evaluation votes out of ranking inputs. Separate repeated intents from
new ones, report Hit@5, MRR@10 and warm latency, and inspect regressions.
The benchmark's graded judgments stay separate from the two user-facing
feedback choices.
