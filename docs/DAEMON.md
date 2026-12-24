# Search Daemon

`den search` and `den index` share a local worker for each repository.
Unix clients use `.den/daemon.sock`. Windows clients use a named pipe
identified by the current user's SID and a hash of the canonical repository
path. The listener limits access to that user and the client checks the
pipe owner. No network port or system service is needed.

The worker loads the pinned embedding model, tokenizer,
ONNX Runtime, and SQLite pool once, then serves newline-delimited JSON
requests. This removes model initialization from both the normal query and
index paths while keeping the index local.

```text
den daemon start --repo PATH
den daemon status --repo PATH
den daemon stop --repo PATH
den search --repo PATH "query"
den index --repo PATH
den index --repo PATH --all
```

`den search` and `den index` reuse the current worker or launch one on
demand. To start one explicitly, run `den daemon start`. On Unix and
Windows this command returns after a background worker responds. A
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
that interval. A running index or search can finish before the idle
countdown begins.

`den daemon stop` waits for running and queued work to finish, the daemon
to acknowledge shutdown and the endpoint to become unreachable. A long
index update can therefore delay shutdown.

The private status request contains only `{"method":"status"}`. Search
and index requests include additional parameters such as `query`, `limit`,
`path`, and `json`. A search response has the query, mode,
ranked results, and paths whose stored hash no longer matches the working tree.
The daemon re-reads result text from disk and filters stale hashes before
returning it.

Each worker processes search and index requests in queue order, sharing
a single model instance. It can answer a status probe while a request
is running. Up to 64 clients can be active at once. Reading a request
and writing a response each have a 15-second timeout to limit how long
a stalled client holds a connection. Indexing and inference run outside
those timeouts.

Index requests reuse the existing staged/worktree snapshot logic and SQLite
transaction. `--all` forces the existing full rebuild path; it does not create
a second index implementation. The client still prints the normal index
summary after the daemon returns.

For a staged request the client asks Git for the absolute index path and
sends it to the worker. A partial commit can use a temporary index while
the same worker serves ordinary requests before and after the hook. The
worker uses that request's index to freeze and revalidate the staged tree.
Restart an older worker with `den daemon stop` before using the updated
hook. The next command will start the new worker.

## Verification

Run `cargo test --locked --test search_cli -- --ignored --test-threads=1`
with Git installed. The test uses a temporary repository with the project's
tracking rules and `docs/decisions.md`. It downloads the pinned model and
runtime if needed. It checks staged evidence, all search formats, repository
isolation, concurrent startup, foreground and background operation, status
during a pending index write, error recovery and shutdown. A second test
uses `git hook run pre-commit` in a temporary repository with
`core.autocrlf=true`. It checks a CRLF checkout against the staged LF
blob, a rejected update through a temporary Git index, and a staged
deletion. The Windows workflow runs both tests on each native architecture
before packaging.
