# den

*Tired of maintaining documentation in codebase? Me too!*

`den` is a local semantic search engine for Git tracked repository knowledge.

I believe that documents are doomed to rot. Current approach is all about better organization of docs, hoping that there is a golden rule to prevent the rot.

I believe that documents are written to be found and read. Hence the problem is not how to ~~organize~~ them, but how to **find** them.

`den` is a local search engine that help you find relevant docs with a simple `den search 'UI decisions'` query.

*TBD: in future release you can use den to track the outdated docs by looking at query frequency.*

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/onichandame/den/main/install.sh | sh
```

The installer puts the release binary in `$HOME/.local/bin`.
Add that directory to `PATH` when the installer reports it is missing.
Run the install command again to upgrade den.

## Quick start

Mark knowledge files with the `den-knowledge` Git attribute in `.gitattributes`:

```gitattributes
AGENTS.md den-knowledge
docs/*.md den-knowledge
```

Add the files to Git before indexing. Untracked files are excluded.

```sh
den index --all
den search "where is the model contract defined"
```

The first index or search downloads the pinned model and ONNX Runtime when
absent. Later use is local. The SQLite index is `.den/index.sqlite`; the
default chunk limit is 240 tokens.

## Daemon and hook

`search` and `index` share a per-repository worker which exits after 30 minutes without a request.

```sh
den daemon status
den daemon stop
den install-hook
```

An existing non-den hook is left untouched and a script for manual integration
is printed. The hook indexes staged Git content.

Versions below `1.0.0` are beta and do not promise forward compatibility.

## Configuration

`den index --staged` reads staged blobs; ordinary `index` reads the working
copies of tracked files. `--all` forces rebuilding the selected content.
Search returns ranked files, with matching passages grouped under each path.
`--limit 10` limits files; `--max-passages 3` limits passages per file.
Files rank by their best matching passage, not by the number of chunks.
Passages appear in source order and overlapping hits are merged without
repeating text. `search --json` returns the same file groups, passage text,
hashes, and exact source locations. Modified source hashes are filtered from
results with a request to re-index. Search currently supports semantic
retrieval only; there is no `--mode` flag.

Markdown passages include the document's first H1 title (when present) and
heading paths for the sections covered by the passage. Existing ATX and Setext
headings are recognized without frontmatter or a required heading hierarchy.
Unstructured documents remain searchable. These labels provide source context,
not an assessment of whether the content is current; introductory notices are
not automatically included. This feature does not require re-indexing.

After upgrading from a version with flat search results, stop the old worker
with `den daemon stop` before searching. No index rebuild is required.

Model and runtime files persist in the platform user data directory
(`$XDG_DATA_HOME/den` or `~/.local/share/den` on Linux). `--data-dir` overrides
this location. The built-in Bekko revision is
`c721113d59a1d91b447450324f51c4b3332c924a`.

Supported release platforms are Linux and macOS, x86_64 and ARM64. Linux
binaries require glibc. Build from source with `cargo build --release --locked`.
Releases are generated automatically when a `vX.Y.Z` tag is pushed.
