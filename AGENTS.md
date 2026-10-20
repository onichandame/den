# den Agent Guide

`den` is a local-first semantic search and Git integration tool. This
repository contains the implementation and the documents used to verify that
implementation.

## Source of truth

- Git-tracked files are authoritative.
- The local search index is rebuildable state and must not be committed.
- Do not require frontmatter or metadata before indexing an existing document.
- Do not automatically decide that a document is contradictory, obsolete, or
  safe to delete. Those decisions belong to the user or agent.

## CLI contract

The CLI is implemented in Rust with `clap`. All configuration for the first
version must come from explicit CLI flags. The approved exception is the
standard XDG data directory for persistent models; `--data-dir` overrides it.
Do not add other environment-variable configuration.

The public command surface is:

```text
den install-hook
den index
den search <query>
den daemon start
den daemon stop
den daemon status
den rebuild
den status
den model fetch
den model list
```

The placeholder commands must remain parseable and documented while their
backends are implemented incrementally.

Model versions mean full Hugging Face repository commit SHAs. See
[docs/MODEL_STORAGE.md](docs/MODEL_STORAGE.md) for portable project references and persistent downloads.

The optional Bekko/ONNX prototype is an example executable, not a public
command. See [docs/BEKKO_EXPERIMENT.md](docs/BEKKO_EXPERIMENT.md) for flags, encoding rules, and measurements.
Run `cargo test --all-targets --features bekko` when changing this backend.

`den search` uses a per-repository Unix-socket daemon so the embedding model
and ONNX Runtime stay warm across queries. `search` starts a foreground child
daemon automatically when no worker is reachable. Use `den daemon start
--foreground` for diagnostics and `den daemon stop` for a graceful shutdown.

## Document verification

This project must validate its own document workflow. Any indexing or search
feature change must be checked against [docs/decisions.md](docs/decisions.md):

1. the file is selected by the repository's den tracking rule;
2. the file can be indexed without metadata;
3. a query can retrieve the relevant decision text with its path and line
   context;
4. staged content is used for staged indexing, rather than unstaged worktree
   content.

When the search backend exists, add an executable or documented verification
case for these checks. A passing Rust compile alone does not prove the den
knowledge workflow works.

## Documentation

Keep supporting Markdown documents directly under `docs/`; retain this agent
entry point at the repository root. Additional references:

- [Handoff and overall design](docs/HANDOFF.md)
- [Retrieval benchmark design](docs/decision-retrieval-benchmark.md)
- [Daemon design](docs/DAEMON.md)

## Change boundaries

- Keep the first implementation local and rebuildable.
- Do not add a hosted service or custom vector database in the first version.
- Do not modify `quantor-master` or `../quantor` from this project.
- Run `cargo fmt`, `cargo check`, and `cargo test` for Rust changes.
