# Document maintenance roadmap

**Status** — [D-018](decisions.md#d-018-on-demand-indexing-and-embedding-reuse)
records the 0.3.0 indexing decision. See the [agent guide](../AGENTS.md)
for the CLI. On-demand search is implemented. The [search skill](../skills/den/SKILL.md)
has an [optional Codex installer](SKILL_PLAN.md#sp3--codex-installation).
Feedback and usage reporting remain deferred.

| Priority | When | What den supplies | What the user or agent decides |
| --- | --- | --- | --- |
| P0.1 · On demand | Starting a search | A fresh view of eligible documents, including new drafts | Which paths to select with `den-knowledge` |
| P0.2 · Search skill | Asking about a project's decisions or conventions | A short route from a question to the source passage | Which evidence supports the answer |
| P1 · Feedback | Using search results | Better ranking for similar questions | Whether a result helped with this task |
| P2 · Frequency | Reviewing documents deliberately | How often and how recently files appeared in results | Which files deserve a closer look |

## Boundaries

- Source files remain authoritative. Keep the existing `den-knowledge`
  attribute. Require no frontmatter, document IDs or review dates.
- Follow [D-005 and D-007](decisions.md). Den returns evidence. A user or
  agent reads the surrounding material, resolves conflicting claims and
  decides whether to edit, archive or delete anything. Review the smallest
  relevant passage and preserve historical context.
- Keep inference and storage local. The optional agent skill works with the
  user's existing agent and editing tools. Den needs no hosted service,
  generative model or API key.
- Review never blocks a commit. This roadmap adds neither a general fact
  checker nor recurring whole-repository audits.

## On-demand indexing

The target workflow has two steps. Select knowledge paths in
`.gitattributes`, then search. For example, with `docs/*.md den-knowledge`,
save a new `docs/auth.md` and run `den search "how do I log in?"`. The first
query can find the draft immediately. No `git add`, `den index` or hook
installation is required. Editing the draft changes what the next query
can find. Deleting it removes it from the next result set.

**Search triggers automatic refresh.** The daemon can keep the model warm
between requests. Starting the daemon, checking status and saving files leave the index
untouched. There is no file watcher, debounce queue, timer or background
refresh. The first request after a change pays the cost of preparing the
current snapshot.

### P0.1 · Prepare the current worktree

Each worktree has an independent daemon and active index. Search reads
saved files and applies that worktree's attributes.

For a working-tree request, enumerate tracked paths plus untracked paths
that survive Git's standard ignore rules. Apply Git's `den-knowledge`
attribute resolution to both sets. A matching untracked file participates
by default. Ignore rules do not exclude already tracked files. Exclude
`.git/`, `.den/` and paths escaping the repository. For a selected file
symlink, follow the target within the worktree and retain the link path
in results. This includes Git link placeholders on systems without native
symlinks. Skip broken links, cycles and ignored untracked targets. Keep the
existing regular-file and text validation. Never stage a file on the user's
behalf. Local drafts remain local and disappear from the view when removed
or excluded. If Git cannot enumerate the files or read the rules reliably,
abort the refresh and report the problem.

For each request, the worker prepares one consistent view before vector
retrieval.

1. Capture the target file list, rules and content versions. Compare them
   with the last compatible indexed state. A clean Git diff can still follow
   a branch switch, and a new file has no previous search hit to validate.
2. Reconcile additions, edits, renames, deletions and rule changes. File
   metadata can accelerate detection. Validate uncertain content by hash,
   including same-size edits with preserved timestamps. Skip unchanged
   files and avoid index writes on an unchanged snapshot.
3. Split changed files, reuse matching chunk vectors from the compatible
   active index and encode the remaining inputs. Revalidate the snapshot
   before opening the SQLite write transaction. If the selected paths or
   hashes changed, prepare a fresh view once and reuse matching vectors
   computed during this request. Abort on a second mismatch or a read
   error. Publish changes atomically.
4. Retrieve and extract from that same view. Preserve exact hashes, lines
   and byte offsets. Prioritize concurrent throughput, then single-file
   latency, then freshness. Keep worktree scans outside the write lock.
   Edits after validation can appear on the next search. On failure keep
   the last consistent index intact. Return only validated evidence
   and disclose incomplete coverage in text and JSON,
   or fail if no trustworthy view is available. The next request retries.

For a partially staged file with a timeout of 10 in HEAD, 20 staged and 30
on disk, search sees 30. The staged copy remains unchanged.

### Storage and upgrades

Keep one active index under `.den/` per worktree. A branch switch reconciles
the differences on the next search. Accept re-encoding content that left the
active index. Defer an independent historical embedding cache until evidence
shows that repeated encoding warrants it.

Version 0.3.0 removes manual indexing and Git hook installation. For existing
installations, follow the [upgrade instructions](../README.md#upgrading-to-030)
before replacing the executable. Den leaves existing hooks untouched.

## P0.2 · Help agents search project documents

Follow the [skill design and release plan](SKILL_PLAN.md). The first
skill retrieves evidence with the existing search CLI and points back to
the saved source. It makes no automatic judgments about document freshness.

The change-review prototype was retired before release. Across four
projects, 17 of 23 withheld edits appeared in the first five results.
Demoting passages that mentioned newly added identifiers reduced this to
16 and left the same 21 of 115 slots overlapping applied edits. Even using
the actual patch to exclude those passages recovered only one extra
target. These historical cases do not establish general performance.
Do not recreate automatic change review in the skill.

## P1 · Improve search ranking with binary feedback

### One question per result

**Did this passage help with this query?** Use `good` when it did and `bad`
when it was irrelevant, misleading or unusable for the task. Skip anything
unread or uncertain. Silence has no score. No reason, rating scale or
per-search confirmation is required.

A future feedback workflow could reuse judgments an agent made while working.
Batch them at a natural stopping point. A human can use the same interface.
The following IDs are illustrative.

```sh
den feedback a12 good
den feedback b34 bad
den feedback --good a12 c56 --bad b34
```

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

### Where feedback enters search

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

### First ranking experiment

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

## P2 · Show retrieval frequency during maintenance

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

## Local state and failure handling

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

## Delivery and verification

| Stage | First deliverable | What to verify before expanding |
| --- | --- | --- |
| P0.1 | On-demand refresh | Search a new untracked draft before staging. Test ignored files, attribute changes, same-size edits, deletions, clean branch switches and partial staging. Verify that Git staging and existing hooks are untouched. |
| P0.2 | Search skill | Test discovery, source verification, fallback, installation and upgrade on clean projects. Compare answers with and without the skill. |
| P1 | Binary feedback capture, then offline reranking experiments | Verify retry and correction behavior, version isolation, unchanged rankings without votes, and promotion across the display cutoff. Measure held-out ranking and latency. |
| P2 | Local counters, then an on-demand usage view | Verify one count per returned file, maintenance exclusions, new files, history resets and idle repositories. Check that counts never change search or source files. |

For P0.1, run the [worker verification tests](DAEMON.md#verification).
For P0.2, run the [skill evaluation](SKILL_PLAN.md#sp2--evaluate-real-tasks).

For feedback, compare semantic and adjusted rankings on the same candidate
pool using the [retrieval benchmark](decision-retrieval-benchmark.md).
Keep evaluation votes out of ranking inputs. Separate repeated intents from
new ones, report Hit@5, MRR@10 and warm latency, and inspect regressions.
The benchmark's graded judgments stay separate from the two user-facing
feedback choices.

For any indexing or search implementation, repeat the
[repository verification](../AGENTS.md#document-verification). Check
`den-knowledge` selection for `docs/decisions.md`, index it without metadata,
retrieve a decision with its path and lines, and prove that search sees
saved worktree edits while leaving a different staged blob untouched.
