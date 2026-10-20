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
version must come from explicit CLI flags. Do not add environment-variable
parsing.

The public command surface is:

```text
den install-hook
den index
den search <query>
den open <document>
den rebuild
den status
```

The placeholder commands must remain parseable and documented while their
backends are implemented incrementally.

## Document verification

This project must validate its own document workflow. Any indexing or search
feature change must be checked against `decisions.md`:

1. the file is selected by the repository's den tracking rule;
2. the file can be indexed without metadata;
3. a query can retrieve the relevant decision text with its path and line
   context;
4. staged content is used for staged indexing, rather than unstaged worktree
   content.

When the search backend exists, add an executable or documented verification
case for these checks. A passing Rust compile alone does not prove the den
knowledge workflow works.

## Change boundaries

- Keep the first implementation local and rebuildable.
- Do not add a hosted service or custom vector database in the first version.
- Do not modify `quantor-master` or `../quantor` from this project.
- Run `cargo fmt`, `cargo check`, and `cargo test` for Rust changes.
