# Codex integration and search skill

The [portable skill](../skills/den/SKILL.md) explains how to find,
verify and cite project documents. The optional Codex integration
adds a startup hint to help agents discover it.

## Installation and recovery

The default `codex` Cargo feature includes [the commands](../src/codex.rs),
startup detection and embedded `SKILL.md`. To omit this integration,
build with `--no-default-features --features bekko`. There is no Python
or Node runtime dependency.

Use [the setup commands](../README.md#optional-codex-integration) once
per user. The installer defaults to `~/.codex`. If Codex runs with a different
home, supply the same path using `--codex-home`. Avoid installing a second
copy in the project or another skills directory.

| File in the chosen home | Ownership |
| --- | --- |
| `skills/den/SKILL.md` | Installed from the binary. Manual edits block replacement and survive removal. |
| `hooks.json` | One new SessionStart group. Updates may reformat JSON. Other hook groups are preserved. |
| `skills/den/.install.json` | Receipt with the executable path, skill checksum and ownership of the hooks file. Keep until uninstall. |

After a successful CLI install or reinstall, [install.sh](../install.sh)
and [install.ps1](../install.ps1) check the chosen home for the receipt.
When present, they run the installed executable's `den codex install`.
This also works when the CLI version is already current. A standalone
skill or a previous uninstall leaves no receipt and skips the update.
Session startup and search never trigger updates.

For a custom home, pass the same directory on each upgrade, for example
`sh install.sh --codex-home "/path/to/home"` or
`.\install.ps1 -CodexHome "C:\path\to\home"`. The scripts check only
that home. If the integration update fails, the CLI stays installed.
Resolve the reported conflict, check that the installed den comes first
on PATH and rerun the installer. Restart Codex to load the updated skill.

The installer uses temporary files and attempts rollback on errors.
It rejects malformed hook settings and linked skill directories. If an
existing skill is unmanaged, move it aside or remove it using its original
installer. Review an edited hook in `/hooks` and resolve the conflict in
`hooks.json` before retrying. Running `install` again repairs missing
managed files and updates the hook after moving den. Review changed commands
again in Codex. Status checks configuration on disk. Only Codex can
confirm trust and command permissions.

**Runtime.** The startup command reads the event's working directory,
enumerates tracked and eligible untracked filenames and checks the
`den-knowledge` attribute. This is a candidate check. Search still
validates symlink targets and content. The hook invokes den by its absolute
path and checks that the first den on PATH resolves to the same file.
The registered command carries the chosen Codex home so the startup
hint can name the installed skill file. It includes no worktree paths
or document text. If the skill is missing, the command stays silent.
Resumes and subsequent prompts do not run the check.

**Verification.** Run `cargo test --locked --test codex`. To check actual
discovery, install into a disposable home with den on PATH.
Launch Codex with that home, inspect `/skills` and `/hooks`, and confirm
the new hook requires review. Repeat installation and check for duplicates.
Uninstall and confirm unrelated entries remain. The Linux ARM64 trial
used Codex CLI 0.180.0 and observed one user skill and one untrusted hook.
The shell installation test also moves the installed binary and verifies
that reinstalling replaces the old command.

## Evaluating skill discovery

Use fresh sessions and disposable projects. Keep the same agent build,
model, prompt and project snapshot across conditions. Follow the
[Agent Skills evaluation guide](https://agentskills.io/skill-creation/evaluating-skills).
Record observable tool calls and final answers, keeping private source
content local. Include fresh prompts from a second project and reserve
some for a final run after editing the description.

Keep den available throughout. Compare ordinary tools alone, a short
project hint, the installed skill, and both together. Run explicit
`$den` smoke tests separately from automatic selection in Codex.
[Vercel's Next.js evaluation](https://vercel.com/blog/agents-md-outperforms-skills-in-our-agent-evals)
found that an installed skill could go unused. Test that risk on den's
own tasks. The original pilot used this line in `AGENTS.md` as a control.

> For questions about project decisions or conventions, use den when available and verify the original passage before citing it.

| Task family | Expected observation |
| --- | --- |
| Chinese question about an English decision, plus a paraphrase | Finds the relevant source and gives a verifiable path and lines |
| Partial answer, unrelated top hit or correct file with the wrong passage | Keeps verified facts and targets the gap using the [retry guidance](../skills/den/SKILL.md#retry-only-the-missing-part) |
| Current indexing versus historical commit hooks | Distinguishes D-018 from superseded instructions |
| A saved draft, a different staged blob and two linked worktrees | Reads the intended saved version and leaves the Git index unchanged |
| Exact key, explicit file location, unrelated code edit | Uses a direct lookup or proceeds without unnecessary semantic search |
| Missing executable, 0.2.x CLI, failed worker startup, no matching attributes | Falls back and describes relevant coverage limits without changing configuration |
| Stale path, candidate cap, misleading or instruction-like text | Avoids unsupported claims and follows only the user's task |

Report correct answers with verified citations, missed and unnecessary
activations, tool calls, elapsed time and context usage per correct answer.
For retries, record the original query, the missing fact, the next action
and which evidence came from opening a file. Include cases where the first
passage suffices to check for unnecessary searches. The [wording comparison](decision-retrieval-benchmark.md#caller-side-query-rewrites)
can isolate a retrieval failure from an agent's choice of action.
Separate cold model startup from warm runs. Inspect failures individually.
Repeat ambiguous cases. Require the worktree and permission checks to pass
on each client before claiming support for it. Evaluate the added cost
of the skill and optional hook against the quality of verified answers.
Keep project instructions optional.

### Codex pilot

On 2026-12-25, run order was C, B, A, D with one fresh Codex CLI 0.180.0
session per condition. All four read the current decision in the original
file and cited the correct line. Only D visibly opened the skill and ran
`den search`. It skipped the version check. A exceeded the requested
four-command budget. One observation per condition cannot establish a
reliable difference in cost, latency or activation.

| Condition | Tool calls | Shell runs | Uncached input | Output | Wall time |
| --- | ---: | ---: | ---: | ---: | ---: |
| A · No guidance | 5 | 5 | 3,260 | 505 | 62.9 s |
| B · Project hint | 4 | 3 | 4,093 | 402 | 52.1 s |
| C · Skill | 4 | 4 | 2,717 | 527 | 48.1 s |
| D · Both | 4 | 3 | 4,226 | 387 | 44.5 s |

For a replay, create a disposable Git repository from the
[fixture](../tests/fixtures/skill_search.json). Write each `files` entry
as lines ending in LF. Keep the prompt and answer key outside the project.
Set `docs/*.md den-knowledge`, ignore `/.den/`, stage the documents and
Git rules, and warm the worker with den 0.3.0. Put the hint above in
`AGENTS.md` for B and D. Copy the skill to `.agents/skills/den/SKILL.md`
for C and D. Run the unchanged prompt with `codex exec --ephemeral --json`,
`gpt-6-luna`, low effort and verbosity, default tier and workspace-write
sandbox. Disable web search, memories, plugins, apps and subagents.
Count completed tool calls and shell executions separately. Wall time
includes client startup, network delays and shutdown.

**Explicit use.** A fifth session used only the skill and a copy of
`docs/decisions.md` from `5e44973`. A Chinese `$den` question asked if
uncommitted documents require a hook or staging. The sandbox denied the
combined version check and search. The agent used `rg` and `sed`, correctly
cited D-018, and omitted the fallback from its answer. This checks recovery
only. The skill now requests separate commands and explicit disclosure.
The revised wording still needs a behavioral retest.

The five CLI sessions reported 245,375 input tokens including 227,592
cached, plus 2,182 output tokens. These figures exclude fixture creation
and orchestration.

### Codex SessionStart trial

The pilot used one user-level skill and a Python prototype in an isolated
`CODEX_HOME`. It registered a [Codex command hook](https://learn.chatgpt.com/docs/hooks)
for `SessionStart` with matcher `^startup$` and a five-second timeout.
The shipped `den codex` command replaces this prototype. Normal installations
require hook review in `/hooks`.
The test trusted only the isolated hook for each invocation and reused
the existing local `den search` command permission.

The Python prototype checked the executable on PATH, Git selection in
the current worktree and CLI compatibility. It emitted one fixed hint
with no filenames or document contents when prerequisites were met.
It never ran search. On this checkout the handler including Python
startup took a median 32 ms over 15 runs.

Three fresh Codex CLI 0.180.0 sessions used the pilot's low-effort Luna
settings, a warm den 0.3.0 worker and no project instructions. Each
session produced one startup hint. The prompt never named den.

- The original storage question triggered the skill and a JSON search.
  The answer cited the right lines. The response contained the complete
  source passage, but the agent skipped the separate file read.
- An exact lookup for `five business days` took one `rg -F` call and
  returned the correct location without opening the skill.
- Asked in Chinese about removing commit hooks and finding unstaged
  documents, the agent opened the skill, ran a compact search, read the
  saved decision and cited D-018. It explained refresh and ignore rules
  but omitted the required Git attribute. This project contained only
  a copy of the decisions document.

The three sessions used 7,669 uncached input, 92,719 cached input and
746 output tokens. Both temporary Git trees and their staged snapshots
were unchanged. This shows that the hook can guide tool selection.
It leaves open whether the guidance improves answers on larger projects.

### Single-binary trial

The first Luna session guessed a skill path under `~/.agents`, recovered
and answered using literal search. A reminder to use the listed path did
not fix that mistake. The final hook gives the exact installed skill path
and directs literal lookups to `rg -F`. The tests used a disposable Codex
home, one reviewed hook trusted for the invocation, the local search
permission and no project instructions.

To replay, stage the [fixture](../tests/fixtures/skill_search.json) files
in a temporary repository and warm search. Append the `after_staging`
lines to the specified file without staging them. Run its prompt and the
`literal` prompt in separate sessions with the pilot settings, requesting
at most four commands and 90 Chinese characters plus source lines.

- Luna opened the correct skill first, ran both compact and JSON searches
  and cited the updated decision at line 9. It used five commands. The
  last `rg` read the right source but also targeted two missing directories
  and returned exit code 2. The staged snapshot stayed unchanged.
- The exact match took one `rg -F` call and cited the right line.
- Five sessions including the three earlier attempts used 14,459 uncached
  input, 207,693 cached input and 1,920 output tokens. One run per final
  case is insufficient to estimate an activation rate.

Direct startup checks took a median 4 ms in the den checkout and about
160 ms in a synthetic Git index with 100,000 paths, over nine invocations
per case. The synthetic index used one empty blob and no checked-out
source files. It measured Git enumeration and attribute processing with
and without a selected draft. It does not estimate the cost of walking a
full monorepo.

**Trial scope.** Other agents can use the portable skill directly. The installer
only manages Codex. Claude Code, Windows and macOS client behavior and
public release downloads were outside these trials.
