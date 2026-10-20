# den Decisions

This file is deliberately ordinary Markdown. It has no required frontmatter;
den must be able to index and retrieve it as an existing document.

## D-001: Git is authoritative

Git-tracked source documents are the canonical knowledge source. The semantic
index is a local, rebuildable derivative and is never committed.

## D-002: Tracking uses a Git attribute

The repository owner selects knowledge files with a den-specific Git attribute
similar to `.gitattributes`. The rule answers only whether a path is indexed.
It does not require document metadata or impose a document taxonomy.

## D-003: The commit hook indexes staged content

The pre-commit integration must read the exact staged blob for each selected
path. It must not index unstaged worktree edits. A failed index update blocks
the commit; repeated updates for the same staged tree are idempotent.

## D-004: CLI flags are the configuration interface

The first version exposes configuration through explicit command-line flags.
It does not parse environment variables. Manual CLI commands and the
pre-commit hook use the same executable.

## D-005: Human judgment controls document lifecycle

Den may return search results and operational information. It does not
automatically classify contradictions, mark documents obsolete, supersede
documents, or delete documents. The user or agent makes those decisions.

## D-006: Self-verification requirement

The den implementation must verify its own document workflow using this file:

- no metadata is required to index it;
- the den tracking rule can select it;
- search returns its path and relevant line context;
- staged indexing uses the staged version.

This requirement exists so the tool's design cannot drift away from the
workflow it is meant to support.
