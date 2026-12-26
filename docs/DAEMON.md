# Search Daemon

`den search` uses a separate local worker and database per Git worktree.
Unix clients use `.den/daemon.sock`. Windows clients use a named pipe
identified by the current user's SID and a hash of the canonical repository
path. The listener limits access to that user and the client checks the
pipe owner. No network port or system service is needed.

The worker loads the [embedded encoder and tokenizer](MODEL_STORAGE.md)
and opens its SQLite pool once. It serves newline-delimited JSON requests.

```text
den daemon start --repo PATH
den daemon status --repo PATH
den daemon stop --repo PATH
den search --repo PATH "query"
```

`den search` reuses the current worker or launches one on demand. To start
one explicitly, run `den daemon start`. On Unix and Windows this command
returns after a background worker responds. A second start reuses a
compatible worker, even during a long index update.
If a Windows host terminates every process in a job when the parent exits,
the next client starts a new worker.

For diagnostics and process supervision, use `den daemon start --foreground`.
Unix scripts that relied on the old foreground default need this flag.
If a worker already exists, stop it first to run a new foreground process.

`den status` and `den daemon status` check the running worker without
launching one. A successful reply prints `ready` or `busy` and returns 0.
These states describe the worker's ability to respond. They do not verify
index freshness. Use `den status --json` for `{"status":"ready"}` or
`{"status":"busy"}`. A missing endpoint, invalid response or two-second
probe timeout returns a nonzero exit code. Model initialization has a
separate startup deadline. Older workers may lack this probe.
The internal status reply includes the den version, protocol and encoder
identity. Search and start recheck a mismatch under the startup lock,
gracefully stop the incompatible worker and launch a new one. A CLI
version change can replace the worker while preserving compatible vectors.
A legacy worker that answers status without an identity is incompatible.
If the status probe itself fails, stop the older worker explicitly. Public
status JSON keeps its original shape.

Two file locks in `.den` coordinate cold starts. The launching client holds
`daemon-start.lock` until it connects. It takes `daemon.lock` to recheck
the endpoint and releases it before spawning the worker. The worker
takes `daemon.lock` for its own initialization. The locks are released by closing
their handles, so leftover lock files need no manual cleanup. The client
allows up to ten minutes for a newly started worker to become ready and
reports an early exit immediately. It retries connections only. A failed
request is never automatically sent a second time.

The worker exits after 30 idle minutes. Status polling does not extend
that interval. A running search can finish before the idle
countdown begins.

`den daemon stop` waits for running and queued work to finish, the daemon
to acknowledge shutdown and the endpoint to become unreachable. A long
index update can therefore delay shutdown.

The private status request contains only `{"method":"status"}`. A search
request includes the query, limits, path filter, chunk settings and optional
indexing thread limit. Before retrieval the worker enumerates eligible
working files and refreshes the local SQLite index.
Each worker processes searches in queue order. During refresh,
`.den/index.lock` prevents a second writer from refreshing the same index.
A failed refresh leaves the prior index intact. The next search checks
the worktree again. No timer or file watcher runs between requests.

Up to 64 clients can be active at once. Reading a request and writing a
response each have a 15-second timeout to limit how long a stalled client
holds a connection. Indexing and inference run outside those timeouts.

## Parallel indexing

Each worktree has a single request queue. Within a refresh, a bounded
Rayon pool reads and hashes selected files, splits changed documents and
encodes distinct new chunks. Splitting and inference share one immutable
tokenizer with padding and truncation disabled. The splitter counts the
entire input. Inference reserves space for the tokenizer's special tokens,
applies the 512-token limit locally and then adds the special tokens
within that limit. A long query can be truncated. If a document chunk
would be truncated, the worker fails the refresh. Changing the thread
budget or chunk size keeps the tokenizer and model in memory.

Indexing and queries share immutable Candle CPU weights. Each invocation
owns its activations and expands only the requested INT4 token rows.
Two or more unique new chunks can run concurrently when the thread
budget permits. A single new chunk runs on the calling thread.

File order determines index insertion order. Each request scans the
selection once. It publishes changed chunks and vectors in one SQLite
transaction after all inference succeeds. An edit during inference can
appear on the next request. A failed refresh leaves the prior index intact.
The index records the model and tokenizer digests with the encoding
contract. The worker ignores legacy project pins.

## Incremental reads

Each search reconciles Git paths and attributes against SQLite. The
`files` table records the resolved file identity and whether the path was
a link, including Git link placeholders. Unix uses device and inode.
Windows reads the volume serial number, file ID and ChangeTime from one
handle. A directory swap can leave every document timestamp untouched,
so the identity must match before reusing the indexed hash. Always read
links, former links, new paths and files with missing identity or times.

For an unchanged identity, both write and change times must predate
`index_config.refresh_started_ns` by more than 10 ms, or one second for
whole-second timestamps. Check uncertain files by hash. A tool that
conceals both times during an in-place edit can evade this test. Saving
the file with a fresh timestamp forces a content check.

Persist the scan start time in the same transaction as the index changes.
An identity-only change updates metadata and preserves chunks, vectors
and generation. A touch or borderline timestamp can require a follow-up
read. Advance the cutoff once the timestamps clear the safety margin.
A clean search with no pending updates skips the write transaction.
A missing cutoff, a pipeline change or a clock earlier than the stored
cutoff triggers a full content check. A failed refresh rolls back.

Migration 0003 leaves old identities and the cutoff empty until the first
search. The worker can reuse the resulting checkpoint after a restart.
Stop the worker before switching binaries. Version 0.3.0 cannot open
a database after migration 0003. To downgrade, run `den daemon stop` in
the worktree and move `.den/index.sqlite` aside together with
`.den/index.sqlite-wal` and `.den/index.sqlite-shm` if present. Leave
`.den/model.json` in place. The first search with the older binary will
rebuild the index from the worktree.

Rank candidate files by distance before loading text. For each file use
the request's captured bytes first, then the worker's LRU cache keyed by
content hash, then a deferred worktree read. Only requested bodies enter
the cache, up to 16 MiB of text and 4,096 entries per worker. Larger
documents live only for the request. A failed deferred read or a hash
mismatch puts the path in `stale_paths`. Continue to the next candidate
and force a full check on the next request. Candidate expansion shares
both successful reads and failures within the request.

## Verification

With Git installed, run the offline tests and then the real worker tests.
See [model packaging](MODEL_STORAGE.md) for offline source builds.

```sh
cargo test --locked --all-targets --features bekko
cargo test --locked --release --test search_cli -- --ignored --test-threads=1
```

The offline tests change files during encoding, force an SQLite rollback
and check deferred reads, cache eviction and next-request reconciliation.
The worker tests use temporary repositories, including a linked worktree.
They check draft discovery, parent directory swaps, partially staged
edits, clean branch switches, existing hooks, CRLF byte
offsets, `docs/decisions.md` retrieval, all output formats, worker isolation,
concurrent startup, status during a pending write, recovery and shutdown.

One test compares concurrent calls on one CPU session with serial calls,
including token counts, truncation and every bit of each output vector.
The parallel indexing test rebuilds the same corpus with different thread
limits, compares all stored vectors and returned passages and checks that
a failed refresh keeps the previous generation. The Windows workflow runs
these tests on each native architecture.

### Throughput benchmark

Run this optional Python 3 benchmark from the repository root with Git
installed. Each trial uses a new temporary worktree and a foreground
worker. The executable already contains its encoder when timing starts.

```sh
cargo build --release --locked
python3 tests/index_throughput.py target/release/den --threads 1 4 auto --runs 3
python3 tests/index_throughput.py target/release/den --threads auto --idle-seconds 60 --runs 3
```

Each run creates 370 distinct synthetic Chinese Markdown files, checks
that each yields one unique chunk, and measures the full search command.
The first query builds the index. Five unchanged searches and five
single-file edits give median latencies. A final edit to every file
measures throughput with the session already loaded. The JSON lines
include result digests for the first and last search. Linux also reports
worker CPU time divided by elapsed time, peak RSS and RSS at readiness,
after the bulk update and after the requested idle interval. The default
idle interval is zero. CPU time excludes the CLI and Git subprocesses.

### Shared tokenizer

These 2026-12-24 measurements and the earlier parallel trials below
used ONNX Runtime. For the shipped Candle architecture, see the
[integrated build measurements](RUNTIME_COST.md#integrated-build).

On 2026-12-24, three runs per build on Linux ARM64 with eight CPU cores
used the same 370 files, eight indexing threads and one CPU session.
The table shows medians. First search starts with a ready daemon and an
empty index. Peak RSS includes daemon startup.

| Tokenizer setup | First search | All files edited | One file edited | Unchanged | Peak RSS | RSS after 60 s idle |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Separate for splitting and inference | 1.26 s | 955 ms | 45 ms | 12.0 ms | 741 MiB | 712 MiB |
| Shared | 742 ms | 927 ms | 38 ms | 10.1 ms | 482 MiB | 410 MiB |

In a separate probe, loading the second tokenizer on a worker thread
raised RSS from 393 to 694 MiB. Dropping it left RSS at 695 MiB.
Sharing avoids that allocation. In these trials the shared build used
about 13 MiB more after indexing than at readiness. RSS stayed stable
during the idle minute. Longer inputs and other platforms may differ.

### Incremental read measurements

On Linux ARM64, we compared 0.3.0 and the initial single-pass worker
(before persisting file identities) on identical
copies of an indexed Git tree. The 370 synthetic files (3,693,316 bytes)
repeat the eight Markdown documents under `docs/` at 0902477 with unique
headings. Query `what is the worktree refresh policy` with `--json -n 5`,
alternating which worker runs first. Count document closes with Linux
inotify and time the entire CLI invocation. All 43 paired JSON responses
matched byte for byte, including the first search after startup. Both
workers read 370 documents on that first search.

| Workload | 0.3.0 reads | New reads | 0.3.0 median | New median |
| --- | ---: | ---: | ---: | ---: |
| 30 unchanged searches | 370 | 0 | 36.71 ms | 28.31 ms |
| 12 searches alternating addition and removal of one paragraph in one file | 740 | 1 | 130.04 ms | 100.71 ms |

The shorter documents from `tests/index_throughput.py` showed little
change for unchanged queries (11.43 to 11.56 ms). Single edits took
44.33 and 41.32 ms respectively, using the median of three auto-thread
trials per build. These local runs measure two specific synthetic corpora.
Git discovery, metadata checks and inference still run on warm searches.

### Earlier parallel indexing measurements

On 2026-12-24 the development builds below ran on an eight-core Apple M1
with Linux ARM64 and 16 GiB of RAM. Each entry is the median of three
trials. The serial baseline predates tokenizer reuse and parallel indexing.
Compare the three SP2 rows to isolate the effect of the thread limit.

| Build | First search | All files edited | One file edited | Unchanged | Peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: |
| SP1 serial | 14.23 s | 14.22 s | 623 ms | 16.4 ms | 819 MiB |
| SP2, 1 thread | 4.17 s | 4.00 s | 46 ms | 16.7 ms | 767 MiB |
| SP2, 4 threads | 1.49 s | 1.27 s | 46 ms | 11.5 ms | 746 MiB |
| SP2, 8 threads | 1.34 s | 0.95 s | 44 ms | 11.4 ms | 765 MiB |

All builds produced identical first-query digests and identical final
digests. The eight-thread run used 6.17 CPU cores during the bulk update
(median). Peak RSS measures one daemon. Each worktree owns its own model.
These short documents emphasize per-file overhead. Longer documents and
different CPUs can change the tradeoff.

During development, six alternating trials at eight threads compared
per-thread sessions with concurrent calls to one CPU session. Sharing
reduced median peak RSS from 2,014 MiB to 753 MiB. The bulk update took
928 ms and 936 ms respectively. The shared session also produced identical
stored vectors across four updates with varying input lengths. This
comparison preceded removal of the per-session scheduling threshold.
