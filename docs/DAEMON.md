# Search Daemon

`den search` and `den index` use a per-repository Unix socket at
`.den/daemon.sock`. The worker loads the pinned embedding model, tokenizer,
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

`search` connects to an existing worker first. If none is reachable, it starts
the same executable as a foreground child and waits for the socket. A daemon
shutdown removes its socket. A stale socket is removed during startup after a
connection check fails.

The worker has a 30-minute idle timeout. Each successfully received request
resets the timer; when no request arrives during the whole interval, the
worker removes its socket and exits. This keeps the one-worker-per-repository
model from leaving an unused model session resident indefinitely.

`den daemon stop` waits for the daemon's acknowledgement and for the Unix
socket to become unreachable before returning, so a following `status` call
cannot observe the worker during its normal shutdown race.

The protocol is intentionally private and small. A request has `method`,
`query`, `limit`, `path`, and `json`; a search response has the query, mode,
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
