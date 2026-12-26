# den Agent Guide

`den` is a local-first semantic search and Git integration tool. This
repository contains the implementation and the documents used to verify that
implementation.

## Source of truth

- Files in the current Git worktree are authoritative. Include untracked
  drafts selected by `den-knowledge` unless Git ignores them.
- The local search index is rebuildable state and must not be committed.
- Do not require frontmatter or metadata before indexing an existing document.
- Do not automatically decide that a document is contradictory, obsolete, or
  safe to delete. Those decisions belong to the user or agent.

## CLI contract

The CLI is implemented in Rust with `clap`. All configuration must come from explicit CLI flags.
Do not add other environment-variable configuration.

The public command surface is:

```text
den search <query>
den daemon start
den daemon stop
den daemon status
den status
den codex install
den codex status
den codex uninstall
```

The default `codex` feature embeds the skill in den. Only explicit
`den codex install` and `den codex uninstall` manage user-level Codex files.
The CLI installers rerun `den codex install` only for a home with a den
installation receipt. Keep search and session startup read-only for Codex.
Use `--codex-home <directory>` with a temporary home in tests.

Search refreshes the worktree index on demand. Do not install a hook,
stage a document or invoke a separate indexing command to make it searchable.

Model versions mean full Hugging Face repository commit SHAs. See
[docs/MODEL_STORAGE.md](docs/MODEL_STORAGE.md) for build-time preparation of the single embedded encoder. Search never downloads assets.

The optional Bekko/ONNX prototype is an example executable, not a public
command. See [docs/BEKKO_EXPERIMENT.md](docs/BEKKO_EXPERIMENT.md) for flags, encoding rules, and measurements.
Run `cargo test --all-targets --features bekko` when changing the encoder.
Use `--features ort-probe` for the optional ONNX example.

`den search` starts a per-worktree worker on demand over a Unix
socket or Windows named pipe. `den daemon start`
starts the worker in the background. Use `den daemon start --foreground`
for diagnostics or supervision and `den daemon stop` for a graceful shutdown.

## Document verification

This project must validate its own document workflow. Any indexing or search
feature change must be checked against [docs/decisions.md](docs/decisions.md):

1. the file is selected by the repository's den tracking rule;
2. the file can be indexed without metadata;
3. a query can retrieve the relevant decision text with its path and line
   context;
4. an unstaged edit is searchable even when a different blob is staged,
   and search leaves the Git index untouched.

The [worker tests](docs/DAEMON.md#verification) include
`search_formats_use_the_same_worktree_content` for these checks.
A passing Rust compile alone does not prove the den knowledge workflow works.

## Documentation

Keep supporting Markdown documents directly under `docs/`; retain this agent
entry point at the repository root. The [selection rules](.gitattributes)
also include the [user guide](README.md) and [search skill](skills/den/SKILL.md).
For historical benchmarks, keep the pinned corpus separate from live search.

- [Design decisions](docs/decisions.md)
- [Document maintenance and proposals](docs/DOCUMENT_MAINTENANCE.md)
- [Codex installation and verification](docs/CODEX.md)
- [Retrieval benchmark design](docs/decision-retrieval-benchmark.md)
- [Daemon design](docs/DAEMON.md)

## Change boundaries

- Keep the first implementation local and rebuildable.
- Do not add a hosted service or custom vector database in the first version.
- Do not modify `quantor-master` or `../quantor` from this project.
- Run `cargo fmt`, `cargo check`, and `cargo test` for Rust changes.
