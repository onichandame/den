# den

*Tired of maintaining documentation in codebase? Me too!*

`den` is a local semantic search engine for documents in a Git worktree.

I believe that documents are doomed to rot. Current approach is all about better organization of docs, hoping that there is a golden rule to prevent the rot.

I believe that documents are written to be found and read. Hence the problem is not how to ~~organize~~ them, but how to **find** them.

`den` is a local search engine that help you find relevant docs with a simple `den search 'UI decisions'` query.

Search refreshes the local index on demand, including selected drafts before
`git add`. See [Codex integration](#optional-codex-integration) for the optional
search skill and startup hint.

## Upgrading to the INT4 bundle

Stop the worker in each active worktree with `den daemon stop` before
installing the new release. The first search rebuilds the index once
using the new weights and keeps your project pin and chunk settings.
Older asset directories can coexist with the new bundle for rollback.

## Upgrading to 0.3.2

Stop the worker in each active worktree with `den daemon stop`, then
rerun the installer or extract the entire release archive. Keep the
`den-assets-*` directory beside the executable. The default model now
works offline on first search. Existing project pins still apply.

For source builds or a project pinned to a different revision, see
[storage and releases](#storage-and-releases) before going offline.
If upgrading from 0.3.0 or earlier, also follow the notes below.

## Upgrading to 0.3.1

Run `den daemon stop` in each active worktree before replacing the binary.
The new worker upgrades the local SQLite index automatically. Its first
search checks every selected document once and reuses compatible vectors.
Later searches can skip unchanged files even after a worker restart.

**Downgrading to 0.3.0** requires rebuilding the local index. Stop the
worker first and follow the [database downgrade steps](docs/DAEMON.md#incremental-reads)
before launching the older binary.

If you are upgrading from a version earlier than 0.3.0, also follow the
hook removal instructions below.

## Upgrading to 0.3.0

Versions below 1.0.0 are beta and do not promise forward compatibility.

**Breaking change.** This version removes `den index` and `den install-hook`.
Before replacing den, stop any running worker with `den daemon stop` in
each worktree and remove any calls to `den index` from automation.

Check `git rev-parse --path-format=absolute --git-path hooks` for a
`pre-commit` hook. If it is the unmodified den script marked
`# den-managed-pre-commit-v1`, move it aside. For a custom or shared hook,
remove only the den invocation and preserve the other checks. Leaving the
old `den index --staged` call in place can block commits after the upgrade.
Den never edits hooks on upgrade.

## Install

The complete release archive includes the executable, the Bekko model,
its tokenizer and the native ONNX Runtime. With Git installed, you can
unpack the archive on an offline machine and search immediately. Keep
the `den-assets-*` directory beside the executable when moving it.
Older archives through 0.3.1 contain only the executable and can
download assets on first use.

### Linux and macOS

```sh
curl -fsSL https://raw.githubusercontent.com/onichandame/den/main/install.sh | sh
```

The installer puts the executable and its assets in `$HOME/.local/bin`.
Add that directory to `PATH` when the installer reports it is missing.
Run the install command again to upgrade den.

### Windows

Install [Git for Windows](https://gitforwindows.org/) and open Windows
PowerShell 5.1 or PowerShell 7. Download [install.ps1](install.ps1) and
run it from the directory where you saved it.

```powershell
.\install.ps1
$env:Path = "$HOME\.local\bin;$env:Path"
den --version
```

The script selects the x64 or ARM64 ZIP for your machine and installs
`den.exe` in `$HOME\.local\bin`. The PATH change above lasts for this
session. Add that directory to your user PATH for new terminals.
Use `-InstallDir` to choose another directory and `-Version vX.Y.Z` to pin a
[release](https://github.com/onichandame/den/releases) that includes Windows
assets. If local policy blocks scripts, extract the entire matching
release ZIP into the same directory.

Before upgrading on Windows, run `den daemon stop` in each repository
with an active worker so Windows can replace the executable. Then rerun
the installer.

## Quick start

Mark knowledge files with the `den-knowledge` Git attribute in `.gitattributes`:

```gitattributes
AGENTS.md den-knowledge
docs/*.md den-knowledge
```

Save a document under `docs/` and search immediately.

```sh
den search "where is the model contract defined"
```

Each search checks the current worktree. Den reads saved edits without
staging anything. Git's standard ignore rules apply only to untracked files.
Keep `/.den/` in your project's `.gitignore` to exclude local state from Git.

Den uses `git check-attr` to select files. If you delete a tracked
`.gitattributes` file, Git can still use its staged copy. To deselect
documents immediately, edit the rule in place or set `-den-knowledge`.

For a selected file symlink, den searches the target's saved text and
reports the link path. This also works with Git's `core.symlinks=false`
checkout files. The target must be a regular file in this worktree. It
does not need its own attribute. Broken links, cycles, ignored untracked
targets and files under `.git/` or `.den/` are skipped.

If Git reports problems listing paths or reading selection rules, den
stops the search and retains the previous index. Correct the reported
problem and search again.

Each search checks the Git selection. SQLite stores file identities and
the refresh cutoff. The worker loads result text on demand and caches
up to 16 MiB of recently requested text.

Edits during a search can appear on the next request. If a sync tool
preserves both modification and change times while editing a file in
place, save that document again with a fresh timestamp before searching.

## Optional Codex integration

The `den` binary includes the [search skill](skills/den/SKILL.md).
Installing den leaves Codex settings untouched. To enable the skill and
startup hint for your account, put den on PATH and run

```sh
den codex install
den codex status
```

Restart Codex and use [`/hooks`](https://learn.chatgpt.com/docs/hooks)
to review and trust the new SessionStart command. A new session in a
worktree with documents selected by `den-knowledge` receives a short
hint to use the skill for project decisions and conventions. You can
also request `$den` explicitly. No project prompt or Git hook is required.

The startup check reads Git path and attribute information and checks
which den is on PATH. The hint includes the installed skill path and
excludes project filenames and document text.
The check never starts the worker or downloads model assets.
Review any Codex command permission requests separately.

The default directory is `~/.codex`. For a custom Codex home, pass
`--codex-home <directory>` to each command. Run `den codex install`
again after upgrading to update the skill. To remove the integration
before deleting den, run `den codex uninstall`. This command
preserves edited skill text and unrelated hooks. See the
[installation details](docs/SKILL_PLAN.md#sp3--codex-installation)
for ownership checks and recovery.

The `codex` Cargo feature is enabled by default. To build den with
semantic search and omit all Codex commands and embedded skill text, run
`cargo build --release --locked --no-default-features --features bekko`.

## Daemon

Each worktree gets a separate background worker and `.den/index.sqlite`.
The first search starts the worker and builds the index. Starting the worker
loads the pinned model and ONNX Runtime from local files. Neither command downloads assets.
Use `den daemon start` to warm it up without indexing any documents.
The worker exits after 30 minutes of inactivity.

```sh
den daemon start
den daemon status
den daemon stop
```

`den status` and `den daemon status` print `ready` when the worker is idle
or `busy` while it processes work. Both mean the worker responded and exit
with code 0. A missing or unresponsive worker gives a nonzero exit code.
Checking status never starts a worker.
Use `den status --json` for a machine-readable response such as
`{"status":"ready"}`.

**Unix upgrade note** — `den daemon start` now returns once the background
worker responds, just as it does on Windows. In scripts or service managers
that supervise the process, use `den daemon start --foreground`. Stop an
existing worker before starting a foreground session for diagnostics.

## Configuration

`den search "query" --threads 4` limits parallel indexing to four workers
for this request. The default uses the available CPU count, capped at eight.
Use `--threads 1` for serial indexing. Changing the limit keeps the current
index and does not trigger a rebuild.

All indexing threads in a worktree share one CPU model session.
Each thread supplies its own tensors. The daemon uses the same session
for search queries, regardless of the thread limit.

`den search --chunk-tokens 240 --overlap 32 "query"` uses the defaults for
a new index. Subsequent searches reuse the index settings unless overridden.
Changing these values can require reprocessing the selected documents.
JSON excerpts, hashes and byte offsets refer to the bytes in the worktree,
including CRLF line endings where present.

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
sanitized.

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

## Storage and releases

The bundled Bekko revision is `c721113d59a1d91b447450324f51c4b3332c924a`.
The bundle uses a 4-bit token embedding table with 32 weights per scale.
The transformer, tokenizer and 384-dimensional output stay unchanged.
Quantization runs during packaging. Search works offline without Python.
If your project pins a different revision, run `den model fetch --project-dir .`
while online to prepare it. Additional models live in the platform user
data directory (`$XDG_DATA_HOME/den` or `~/.local/share/den` on Linux).
`--data-dir` overrides this store. It leaves bundled assets in place.
See [model storage](docs/MODEL_STORAGE.md) for packaging and recovery.

The [release workflow](.github/workflows/release.yml) builds x86_64 and ARM64
packages for Linux, macOS and Windows when a `vX.Y.Z` tag matches the version
in `Cargo.toml`. Linux binaries require glibc. Build from source with
`cargo build --release --locked`. For a standalone source build, run
`cargo run --release --locked -- model fetch` once to prepare the model
and runtime before searching. This uses the original upstream model.
To test the same INT4 weights as a release, follow the
[offline packaging steps](docs/MODEL_STORAGE.md#offline-releases).

### Windows Git integration

The worker uses a local named pipe. From PowerShell in the worktree, run

```powershell
den search "where is the model contract defined" --path 'docs\'
```

Both `docs\` and `docs/` work as Windows search prefixes. Results use Git's
forward slashes.
