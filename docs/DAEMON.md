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
den daemon start --repo PATH --foreground
den daemon status --repo PATH
den daemon stop --repo PATH
den search --repo PATH "query"
den index --repo PATH
den index --repo PATH --all
```

Both commands connect to an existing worker first. If no worker is listening,
the client starts the same executable with `daemon start --foreground`.
On Windows, automatic startup detaches the worker from the launching console.
An explicit `den daemon start` on Windows returns when the worker is ready.
On Unix it stays in the foreground. Use `--foreground` on either platform
to see startup diagnostics directly. If a Windows host terminates every
process in a job when the parent exits, the next client starts a new worker.

Two file locks in `.den` coordinate cold starts. The launching client holds
`daemon-start.lock` while it waits for readiness. The worker holds
`daemon.lock` only during initialization. The locks are released by closing
their handles, so leftover lock files need no manual cleanup. The client
allows up to ten minutes for a newly started worker to become ready and
reports an early exit immediately. It retries connections only. A failed
request is never automatically sent a second time.

The worker has a 30-minute idle timeout. Each successfully received request
resets the timer. When no request arrives during the whole interval, the
worker closes its listener and exits. This keeps the one-worker-per-repository
model from leaving an unused model session resident indefinitely.

`den daemon stop` waits for the daemon's acknowledgement and for the
endpoint to become unreachable before returning, so a following `status` call
cannot observe the worker during its normal shutdown race.

The protocol is intentionally private and small. A request has `method`,
`query`, `limit`, `path`, and `json`. A search response has the query, mode,
ranked results, and paths whose stored hash no longer matches the working tree.
The daemon re-reads result text from disk and filters stale hashes before
returning it.

The first worker is single-process and serializes embedding plus retrieval
through the model lock. That is deliberate: it limits memory use and keeps
the ONNX session ownership simple. The protocol can later move behind a
supervised user service without changing the index or search response.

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
isolation, concurrent startup, error recovery and shutdown. A second test
uses `git hook run pre-commit` in a temporary repository with
`core.autocrlf=true`. It checks a CRLF checkout against the staged LF
blob, a rejected update through a temporary Git index, and a staged
deletion. The Windows workflow runs both tests on each native architecture
before packaging.
