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
den search "what happens during commit" --compact
den search "what happens during commit" --full -n 1
den search "what happens during commit" --debug
den search "what happens during commit" --json
```

Choose at most one output flag. Explicit limits override the defaults.

| Output | Files | Passages per file | Contents |
| --- | ---: | ---: | --- |
| Default | 5 | 1 | Four-line previews, strongest match first |
| `--compact` | 10 | 1 | One numbered title and best preview `path:line` per file |
| `--full` | 5 | 3 | Complete passages with line ranges and section paths |
| `--debug` | 10 | 3 | Full output plus distances, hashes and source coordinates |
| `--json` | 10 | 3 | Complete passages in source order with exact text and metadata |

Compact output always shows one location per file, even when requesting
more passages. In a narrow terminal, long paths are shortened with an
ellipsis to leave room for the title and line number. The terminal link
and piped output retain the full path.

Full and debug output show the complete merged passages
in relevance order. They preserve Markdown syntax, indentation and blank
lines. CRLF line endings become LF, and terminal control characters are
sanitized. Files with changed hashes are filtered out. Run `den index`
to refresh them.

Overlapping or touching matches merge into one passage. Its distance is the
best matching chunk's distance (lower is better). Its `chunk_hash` covers
the entire merged source range. The displayed line range is inclusive.
Debug byte offsets start at zero. Source lines and character columns start
at one. Both `start..end` ranges exclude the end position.

Markdown titles and section paths come from existing ATX and Setext headings.
No frontmatter is required. The preview uses the best chunk in each merged
passage and prefers a section containing words from the query. This only
affects which lines appear in a preview. Search uses semantic ranking.
When a chunk contains only a heading, the preview starts at the first
body line in that section. Empty sections show the heading once.

In a terminal, den formats Markdown lists, quotations, code and simple tables
within the four-line preview. A match partway through a table repeats
the column headings while keeping the matched row's line number.
Long cells may end in an ellipsis. Document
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

Experimental Windows x86_64 and ARM64 builds run in a separate
[Windows workflow](.github/workflows/windows.yml). Each CI artifact contains a
ZIP with `den.exe`. With Git for Windows installed, run `den index` and
`den search` from a repository as described above. The worker starts on
demand and uses a local named pipe. Run `den daemon start --foreground` for
diagnostics or `den daemon stop` before replacing the executable.

Windows hook installation is still unavailable. Use `den index` to refresh
the working tree. If Git stores LF but checks out CRLF, a staged index can
report stale results because the bytes differ.
