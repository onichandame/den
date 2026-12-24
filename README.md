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

## Reading search results

`den search` shows up to five files, ranked by each file's closest semantic
match. Each entry includes its title or filename, the path and first displayed
line, the Markdown section when available, and up to four preview lines.
The footer counts files and shows elapsed time including worker startup.
Use `-n` / `--limit` to change the file count and `--max-passages` to show
more previews per file, strongest match first.

```sh
den search "what happens during commit"
den search "what happens during commit" -n 8 --max-passages 2
den search "what happens during commit" --json
```

For scripts, `--json` keeps the previous defaults of ten files and three
passages per file. It returns complete, overlapping or touching hits merged
in source order with distances, hashes and exact source locations. Explicit
limits apply to both formats. Files with changed hashes are filtered out.
Run `den index` to refresh them.

Markdown titles and section paths come from existing ATX and Setext headings.
No frontmatter is required. The preview uses the best chunk in each merged
passage and prefers a section containing words from the query. This only
affects which lines appear in a preview. Search uses semantic ranking.

In a terminal, den formats Markdown lists, quotations, code and simple tables
within the four-line preview. Long cells may end in an ellipsis. Document
links show their labels. On terminals with OSC 8 support, the cyan file path
opens the local file. The number beside it gives the source line.
Yellow marks literal query matches, including adjacent Chinese characters.
Semantic matches can appear without any highlighted words.

Set `NO_COLOR` to suppress colors and hyperlinks while keeping the terminal
layout. Redirecting or piping stdout keeps plain previews with Markdown
syntax and no terminal escapes. Use `--json` for complete source excerpts.

After upgrading, run `den daemon stop` to pick up the new preview selection
logic. The next search starts an updated worker. No index rebuild is required.

## Storage and releases

Model and runtime files persist in the platform user data directory
(`$XDG_DATA_HOME/den` or `~/.local/share/den` on Linux). `--data-dir` overrides
this location. The built-in Bekko revision is
`c721113d59a1d91b447450324f51c4b3332c924a`.

Supported release platforms are Linux and macOS, x86_64 and ARM64. Linux
binaries require glibc. Build from source with `cargo build --release --locked`.
Releases are generated automatically when a `vX.Y.Z` tag is pushed.
