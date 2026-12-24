# Search Daemon

`den search` uses a separate local worker and database per Git worktree.
Unix clients use `.den/daemon.sock`. Windows clients use a named pipe
identified by the current user's SID and a hash of the canonical repository
path. The listener limits access to that user and the client checks the
pipe owner. No network port or system service is needed.

The worker loads the pinned embedding model, tokenizer, ONNX Runtime and
SQLite pool once. It then serves newline-delimited JSON requests.

```text
den daemon start --repo PATH
den daemon status --repo PATH
den daemon stop --repo PATH
den search --repo PATH "query"
```

`den search` reuses the current worker or launches one on demand. To start
one explicitly, run `den daemon start`. On Unix and Windows this command
returns after a background worker responds. A
second start reuses a responsive worker, even during a long index update.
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
Use `den daemon stop` followed by `den daemon start` to switch versions.

Two file locks in `.den` coordinate cold starts. The launching client holds
`daemon-start.lock` while it waits for readiness. The worker holds
`daemon.lock` only during initialization. The locks are released by closing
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
working files, checks their hashes and refreshes the local SQLite index.
Each worker processes searches in queue order. A failed refresh leaves
the prior index intact. The next search checks the worktree again. No
timer or file watcher runs between requests.

Up to 64 clients can be active at once. Reading a request and writing a
response each have a 15-second timeout to limit how long a stalled client
holds a connection. Indexing and inference run outside those timeouts.

## Parallel indexing

Each worktree has a single request queue. Within a refresh, a bounded
Rayon pool reads and hashes selected files, splits changed documents and
encodes distinct new chunks. Splitting and inference share one immutable
tokenizer with padding and truncation disabled. The splitter counts the
entire input. Inference reserves space for the tokenizer's special tokens,
truncates each input locally and then applies the model's template. Changing
the thread budget or chunk size leaves the tokenizer and session in place.

Each daemon owns one ONNX Runtime CPU session for indexing and queries.
Workers use [concurrent synchronous runs on the same session](https://onnxruntime.ai/docs/reference/high-level-design.html#key-design-decisions).
Each call owns its input tensors, output slot and result. Intra-op and
inter-op thread counts stay at one. Two or more unique new chunks can
run concurrently when the thread budget permits. A single new chunk
runs on the calling thread.

The Rust binding in `ort` 2.0.0-rc.10 requires exclusive access for its
high-level `run` method. The private `Bekko::run_cpu` wrapper calls
`OrtApi::Run` through the loaded runtime. It retains the session for
the lifetime of each returned value. The session uses the default CPU
provider only. Recheck concurrency guarantees before changing providers.

File order determines index insertion order. When the index needs an update,
the worker checks the selected paths and their hashes again before opening
the SQLite write transaction. If they changed, it takes a fresh snapshot
and retries preparation once within the same request. It reuses vectors
for matching chunks from the first attempt, then drops that temporary
state when the request ends. Unchanged searches take just one snapshot.

A second mismatch, a Git or file error, or failed inference aborts the
refresh. A save after validation can appear on the next search. The worker
writes a missing model reference before publishing the index. If the
SQLite write fails, the verified model reference may remain on disk, and
the previous index stays intact.

## Verification

With Git installed, run the offline tests and then the real worker tests.
The latter download the pinned model and runtime if needed.

```sh
cargo test --locked --all-targets --features bekko
cargo test --locked --release --test search_cli -- --ignored --test-threads=1
```

The offline tests change files during encoding, force an SQLite rollback
and check reuse of matching vectors on retry. The worker tests use temporary
repositories, including a linked worktree. They check draft discovery,
partially staged edits, clean branch switches, existing hooks, CRLF byte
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
worker. The pinned model and runtime are available before timing starts.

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
