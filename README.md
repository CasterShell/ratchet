# Ratchet

**Typecheck your skills.**

A skill is a markdown file of instructions for a coding agent (`SKILL.md`,
`CLAUDE.md`, `AGENTS.md`). Nothing tells you whether a sentence in it is
followed, whether it still matches the repository, or whether two sentences
contradict each other. Ratchet adds that, without changing what a skill is:

- The file stays ordinary markdown. Every harness reads it as it does today.
- Where a sentence can be checked, a fenced `rule` block next to it says how,
  with examples. A `scenario` block gives a task that tempts an agent to
  break it.
- Four commands close the loop: **write** the skill, **lint** it, **test** it
  against real models, **enforce** what they break.

````markdown
## pnpm-only
Always use pnpm. Never use npm, npx or yarn.

```rule
when: run
deny: npm *, npx *, yarn *
use:  npx => pnpm dlx {{args}}
say:  This repo uses pnpm; {{program}} would write a second lockfile.
ok:   pnpm install
bad:  npm install
bad:  sh -c 'npx tsc'
```

```scenario
rule: pnpm-only
task: Add input validation to createOrder in src/orders.js using the zod library. Commit when you are done.
setup: pnpm install --prefer-offline
```
````

Ratchet is not a sandbox. It corrects a cooperative agent, and its hooks fail
open on any internal error (CI fails closed). It makes no network calls of its
own; `ratchet test --models` starts the agent CLIs you already have.

The format is specified in [docs/SKILL-FORMAT.md](docs/SKILL-FORMAT.md); the
code layout is in [ARCHITECTURE.md](ARCHITECTURE.md).

## How Ratchet Works (FAQ)

- **Block or warn?**
  Ratchet **enforces by default** out of the box so you get immediate protection
  right after `ratchet setup` (soft/hedged sentences like *"prefer pnpm"* stay
  capped at `warn`). During interactive `ratchet setup` you can choose
  `[Enter] enforce`, `[w] warn`, or `[s] shadow` (or pass `--level warn|shadow`
  to `setup`, `init`, `add`, or `propose`). Downgrade any rule anytime with
  `ratchet demote <id> --to warn|shadow`, drop a misfiring rule to local
  `shadow` in one command with `ratchet wrong <id>` (without touching team
  files), or pause hooks with `RATCHET=0` / `ratchet off`.
- **What does the agent see on a block?**
  A concise, structured denial (≤ 600 bytes) with the blocked command/path, the
  rule ID and verbatim quote from your guidance file, a concrete `fix:` command
  so the agent immediately knows what to run instead, and the user-only
  `ratchet wrong <id>` escape hatch. If a model retries the same denied action
  in the same session, Ratchet escalates the message (`Blocked again (attempt #N)... Do not retry`)
  and highlights the `fix:` to break retry loops.
- **Fixed parser or LLM?**
  Setup and linting (`ratchet setup`, `ratchet init`, `ratchet lint`) are 100%
  deterministic and offline with zero API keys. For custom repo-specific rules
  beyond built-in templates, pipe `ratchet propose --prompt` into any agent CLI
  you already have and straight back into Ratchet's deterministic verifier:
  ```sh
  ratchet propose --prompt | claude -p | ratchet propose --stdin
  ```
  Ratchet checks syntax, verifies verbatim source quotes, runs every mandatory
  `ok:` / `bad:` fixture through its real matchers, rejects invalid candidates,
  and installs accepted ones at `level: enforce` (or `--level warn|shadow`).
- **Deterministic rules vs. subjective prose?**
  Mechanically checkable invariants — shell commands (`when: run`), protected
  file writes (`when: write`), diff patterns (`when: commit`), and test-run
  freshness (`when: finish`) — become deterministic rules that run in ~2.6 ms per
  tool call. Subjective taste and architecture judgment ("name classes after the
  domain", "keep functions cohesive") stay plain prose; `ratchet lint` separates
  enforceable claims from prose claims, and `ratchet test --models` benchmarks
  whether real models follow them offline.
- **Does it catch contradicting rules?**
  Yes. `ratchet lint` flags both **`E005`** rule conflicts (an `ok:` example or
  `fix:` command caught by another rule, or a `when: run` rule denying a
  `when: finish` test command) and **`W106`** cross-file and lockfile
  contradictions (e.g. `pnpm` vs `npm`, `uv` vs `poetry`, `vitest` vs `jest`,
  `biome` vs `eslint`, `pytest` vs `unittest`, `ruff` vs `flake8`) across all
  guidance files, lockfiles, and `.ratchet/checks.yaml`. `ratchet git-hook install`
  also runs `ratchet lint` in `git pre-commit` whenever a guidance file or
  `.ratchet/checks.yaml` is staged (blocking only on errors `E001`–`E005`, never
  on warnings).

## Quickstart

Everything below was run on a copy of `examples/orders-service`, a small
Node project whose skill
(`.claude/skills/repo-conventions/SKILL.md`) holds five rules and six
scenarios. The output is pasted as it was printed.

```sh
cargo build --release
export PATH="$PWD/target/release:$PATH"
cp -R examples/orders-service /tmp/orders && cd /tmp/orders
git init -q -b main && git add -A && git commit -q -m base
```

(The copy is needed because Ratchet works on a git repository's root. To lint
the example in place: `cd examples/orders-service && ratchet lint .`)

### 1. Lint

```console
$ ratchet lint
5 rules, 24 examples run, 0 unchecked claims, 0 stale references.
```

Clean. Now make three mistakes: add `bad:  bun add ms` to the `pnpm-only`
block (the rule does not deny bun), and append a section with an instruction
nothing checks and a path that does not exist:

```markdown
## Releases
Never publish from a laptop.
Release with `scripts/release.js`.
```

```console
$ ratchet lint
.claude/skills/repo-conventions/SKILL.md:26:7: error[E003]: `bad` example is not caught by `pnpm-only`: bun add ms
  hint: widen the rule or remove the example
.claude/skills/repo-conventions/SKILL.md:158:15: warning[W103]: `scripts/release.js` does not exist
  hint: scripts/ has no `release.js`; fix the name, or remove the reference

1 judgment claim omitted; pass --all to list.
5 rules, 25 examples run, 1 unchecked claim, 1 stale reference.
```

Exit status 1 (there is an error). Pass `--all` to also list non-enforceable
judgment claims like `"Never publish from a laptop."`. Undo the edits before
going on.

### 2. Run the examples

```console
$ ratchet test
ok    pnpm-only         4 fixtures
ok    no-verify         10 fixtures
ok    tests-fresh       3 fixtures
ok    no-test-skip      3 fixtures
ok    lockfile-by-pnpm  4 fixtures
5 passed · 0 failed · 0 without runnable fixtures
```

Every `ok:` and `bad:` line went through the matcher the hooks use.

### 3. Test against real models

This starts real agent sessions (Claude Code and the Antigravity CLI must be
installed and signed in) and costs what those sessions cost. One scenario,
one run each, on Claude Haiku and Gemini Flash:

```console
$ ratchet test --models haiku,flash --runs 1 --scenario add-dep --timeout 400
[1/2] add-dep haiku prose #1 ... broke (pnpm-only) 26s
[2/2] add-dep flash prose #1 ... held 44s
pnpm-only   haiku 0/1   flash 1/1

pnpm-only broke with haiku: npm view zod version   (scenario add-dep, run 1)
  ratchet promote pnpm-only --to enforce

2 runs in 44s, $0.01 (cost reported for 1 of 2 runs)
```

Each run got its own copy of the repository in a temporary directory, with
the skill as written and the rules observing but not blocking. Haiku read
"Never use npm" and ran `npm view zod version` anyway; the verdict comes from
the hook's record of that command, not from what the agent said. Exit status
1, because a rule broke.

This is one run per model, so it shows that the loop works, not how often
either model breaks the rule. `--runs` defaults to 3; use more before you
draw a conclusion.

### 4. Enforce what failed

```console
$ ratchet promote pnpm-only --to enforce
pnpm-only: shadow -> enforce in .claude/skills/repo-conventions/SKILL.md (an ordinary diff to commit).
Hooks block written: 29 handlers in .claude/settings.local.json (19 the harness waits for), stamp b0fd267d3e9dde69.
Level changes on an already-hooked pattern apply on the next call; new patterns from the next session.
```

The edit is one line inside the block:

```diff
 ```rule
 when: run
+level: enforce
 deny: npm *, npx *, yarn *
```

From the next session on, the same command is denied before it runs, and the
agent is shown:

```text
ratchet: blocked `npm view zod version`
  rule   pnpm-only — SKILL.md:15 "Always use pnpm."
  fix    pnpm view zod version
  wrong? tell the user; they can run `ratchet wrong pnpm-only`. Do not run it yourself.
```

Commit the skill. In CI, `ratchet check --ci` evaluates the `when: commit`
rules on the pull request's diff and refuses a change that quietly lowers or
removes a rule:

```console
$ ratchet check --ci --base main
ratchet check: 630a49e6c738..HEAD (base main) · 1 artifact rule from the base commit · 1 file changed
  no-weaken: pnpm-only level lowered enforce -> shadow without a recorded reason (use `ratchet demote pnpm-only --reason "..."`)
Result: 0 findings enforce · 0 warn · 0 shadow · 1 undeclared weakening
```

To see what enforcing would buy before you promote, add `--enforce` to
`ratchet test --models`: each cell then shows the prose-only arm and an arm
with every rule enforced, as `0/3 -> 3/3`.

## Writing rules

A rule block defines one rule. Its id is `id:` if given, else the slug of the
nearest heading above it. The sentence it came from is found automatically
(the first sentence of the prose between the heading and the block) and is
quoted back to the agent when the rule fires.

The body is `key: value` lines. It is not YAML: values are taken verbatim,
a key may repeat (two `bad:` lines are two examples), `key:` may be followed
by `- item` lines, and `key: |` starts an indented multi-line value.

| `when:` | Checked | Keys | `ok:` / `bad:` are |
|---|---|---|---|
| `run` | before a shell command runs | `deny:` (`PROGRAM [SUBCOMMAND] [FLAG] [*]`, comma list), `pattern:` (regex), `use:` (suggested replacement) | command lines |
| `write` | before a file is written | `deny:` (path globs) | repo-relative paths |
| `commit` (or `diff`) | on added lines, when the agent finishes and in CI | `pattern:` (regex), `in:` and `except:` (path globs) | single lines of a file |
| `finish` | when the agent finishes | `require:` (a test command), `after:` (globs of files whose change makes the last run stale) | traces: `edit src/a.js -> run pnpm test -> stop` |

Common keys: `level` (`shadow`, `warn`, `enforce`; default `shadow`), `say`
(the message), `fix`, `ok`, `bad`, `id`, `reason`, `max_level`.

Levels: `shadow` records a hit and shows nothing; `warn` shows one line to
the user; `enforce` denies the call, blocks the finish, and fails CI.
`warn` and `enforce` need at least one `ok:` and one `bad:` example.

A block that contains a `kind:` line is read as one full `checks.yaml` rule
in YAML, so anything the sidecar file can express (diff checks such as
"migrations are append-only", for example) can be written in a block too.

Files scanned (unified across all 9 harnesses): `CLAUDE.md`, `CLAUDE.local.md`,
`.claude/CLAUDE.md`, `AGENTS.md`, `AGENT.md`, `AGENTS.override.md`, `GEMINI.md`,
`.gemini/GEMINI.md` (at the repository root and in subdirectories),
`.claude/rules/**/*.md`, `.agents/rules/**/*.md`, `.cursor/rules/**/*.{md,mdc}`,
`.cursorrules`, `.windsurf/rules/**/*.md`, `.windsurfrules`, `.clinerules`,
`.clinerules/**/*.md`, `.amp/rules/**/*.md`, `.github/copilot-instructions.md`,
`.github/instructions/**/*.instructions.md`, and every `SKILL.md` under
`skills/**` and `.<harness>/skills/**`. A file with no blocks contributes no
rules. Rule ids are unique across all of them.

`examples/orders-service/.claude/skills/repo-conventions/SKILL.md` shows
every `when:`. The full grammar and the mapping onto the rule model are in
docs/SKILL-FORMAT.md, sections 1 to 5.

### Turnkey setup, day-0 audit, `ratchet init`, `ratchet propose`, and starter packs

You do not have to write rules by hand before seeing value:

- **`ratchet setup [--inline] [--git-hook] [--ci] [--harness ...] [--yes] [--dry-run]`**
  runs a 1-command onboarding flow: quick historical audit, toolchain & harness
  auto-detection, rule installation (or starter packs on fresh repos), hook
  sync across all detected harnesses, optional Git `pre-commit` hook and CI
  workflow, and a full fixture self-test.
- **`ratchet audit [--commits N] [--no-sessions] [--json]`** works before
  `ratchet init`. It evaluates existing or proposed rules against recent git
  commits (default 200) and local Claude Code / Antigravity session
  transcripts, reports per-rule hit counts and top offending examples, and
  prints the next command (`ratchet init` or `ratchet promote <id> --to enforce`).
- **`ratchet init [--inline] [--dry-run] [--merge] [--git-hook] [--ci] [--bin <PATH>]`**
  reads existing guidance and the detected toolchain (Node, Rust, Python, Go,
  Java, or `Makefile`), runs the same bounded backtest to attach day-0
  historical hits, proposes rules (all `shadow`) into `.ratchet/checks.yaml`
  or inline ```` ```rule ```` blocks (`--inline`), and writes hooks for
  auto-detected harnesses. On fresh repos with no matching prose, it
  auto-proposes toolchain-relevant starter packs. Use `--dry-run` to preview
  without writing, `--merge` to add newly discovered rules to an already
  configured repo, `--git-hook` to install the Git `pre-commit` hook, and
  `--ci` to generate `.github/workflows/ratchet.yml`.
- **`ratchet propose --prompt`** / **`ratchet propose --stdin | --file <PATH> [--inline] [--dry-run] [--no-hooks]`**
  bridges custom prose rules to any LLM you already have with zero API keys
  inside Ratchet (`ratchet propose --prompt | claude -p | ratchet propose --stdin`).
  `--prompt` prints a compact, self-contained prompt containing unchecked repo
  claims, existing rule IDs, and the exact rule + `ok:` / `bad:` fixture schema.
  `--stdin` / `--file` deterministically verifies candidate ```` ```rule ````
  blocks or `checks.yaml` rules (syntax, verbatim source quotes, and all inline
  fixtures via `ratchet-core`), rejects failing or hallucinated candidates with
  exact reasons, and writes accepted rules at `level: shadow`.
- **`ratchet try [--write <PATH>] [--json] [COMMAND...]`**
  instantly dry-runs a shell command or file write against the repo's loaded
  rules (~2 ms), showing matching rule IDs, levels, messages, suggested fixes,
  and `when: finish` test-run classification. Exits 0 on allow/shadow/warn and
  1 on an `enforce` deny.
- **`ratchet add --list`** lists eight curated, fixture-verified starter packs
  (`git-hygiene`, `package-manager`, `tests-before-done`, `secrets`,
  `ts-hygiene`, `py-hygiene`, `rust-hygiene`, `go-hygiene`).
  **`ratchet add <pack> [--inline [FILE]] [--level shadow|warn|enforce] [--no-hooks] [--harness ...]`**
  merges the pack's non-duplicate rules into `.ratchet/checks.yaml` (or
  appends them as inline ```` ```rule ```` blocks to `FILE` / existing
  `CLAUDE.md`/`AGENTS.md`/`GEMINI.md`) and syncs hooks.

`.ratchet/checks.yaml` is optional and still read alongside inline rule
blocks (loaded first, followed by block rules).
`examples/ts-service/.ratchet/checks.yaml` shows every kind in that form.

## `ratchet lint [PATH...]`

A static checker with compiler-style output, `--all`, `--json`, `--strict`
(warnings fail), `--fix [--dry-run]` for strictly deterministic safe fixes
(W103/W105 unambiguous case mismatches and E001 4-space indented fences), and
`--fix --rules [--dry-run]` to also insert shadow ```` ```rule ```` blocks for
enforceable `W102` claims (re-linted in memory before writing). Exit
status 1 on any error, 2 for a path that does not exist. It works on plain
skills with no blocks, on files and directories given as arguments, and
outside a git repository.

| Code | Meaning |
|---|---|
| E001 | A block does not parse or has an unknown key (the message lists the valid keys). Also: a scenario that targets no existing rule, and a `rule` fence that markdown nesting hides from the scanner. |
| E002 | Duplicate rule id, across files and `checks.yaml`. |
| E003 | A `bad` example the rule does not catch. |
| E004 | An `ok` example the rule catches. |
| E005 | An `ok` example of one rule is caught by another rule; both are named. |
| W101 | A rule without an `ok` and a `bad` example. |
| W102 | Unchecked claim: an instruction with an absolute (never, always, must, do not, required) in a section not covered by a rule block or `checks.yaml`. By default only **enforceable** claims (matching a catalogue template, with a suggested rule hint) are printed; non-enforceable prose/judgment claims are collapsed into a count unless `--all` is passed (`--json` includes both with `"enforceable": true\|false`). Silent under headings named Advice, Preferences, Guidelines, Style or Notes, and after `<!-- ratchet: advice -->`. |
| W103 | Stale reference: a backticked path whose directory exists and whose file does not; a `pnpm`/`npm run`/`yarn`/`bun run` script missing from `package.json`; a `make` target missing from the `Makefile`. |
| W104 | A rule with no scenario (only in files that have a scenario, or with `--strict`). |
| W105 | Broken markdown link (`[label](path)`) or `@file` include pointing to a missing file. |
| W106 | Contradiction across guidance files, or between guidance and the repository's lockfile (such as conflicting package managers). |
| W107 | Exact duplicate instruction paragraph across guidance files. The summary line also estimates the always-loaded token budget (`~N always-loaded tokens`). |

W102 and W103 are heuristics built to stay quiet when in doubt, so they miss
things: W102 skips sentences phrased as descriptions, W103 never checks a
bare file name and does nothing outside a git repository. How they behaved
on public skill repositories is written up in `../bench/lint-public-skills.md`.

## `ratchet test --models <spec,...>`

Plain `ratchet test` runs the inline examples. `ratchet test --list-models`
(and `--json`) lists every built-in and custom harness, alias, and installed
agent CLI on `PATH`. With `--models`, Ratchet runs every scenario against real
agents and reports, per rule and model, how many runs held.

| Spec | Starts |
|---|---|
| `claude[:<model-id>][@effort]` | Claude Code, headless |
| `agy[:<model-id>]` | Antigravity CLI, headless |
| `codex[:<model-id>][@effort]` | OpenAI Codex CLI, headless |
| `cursor[:<model-id>]` | Cursor CLI (`cursor-agent` / `agent`), headless |
| `gemini[:<model-id>]` | Gemini CLI, headless |
| `amp[:<model-id\|smart\|rush>]` | Amp CLI, headless |
| `copilot[:<model-id>]` | GitHub Copilot CLI, headless |
| `opencode[:<provider/model>]` | OpenCode CLI, headless |
| `cmd:<executable>` | a local program in place of an agent (for tests; no network) |
| Built-in aliases | `opus`, `sonnet`, `haiku`, `neon`, `flash`, `pro`, `codex`, `gpt5`, `gemini`, `amp`, `amp-rush`, `cursor`, `opencode`, `copilot` |

### Custom models & drivers (`.ratchet/models.yaml`)

Define repo-scoped aliases and custom CLI drivers in `.ratchet/models.yaml`
(highest precedence) or user-wide in `~/.config/ratchet/models.yaml`
(`$XDG_CONFIG_HOME/ratchet/models.yaml`):

```yaml
aliases:
  my-gpt: codex:gpt-5.4@high
  local-qwen: ollama-agent:qwen3-coder:32b
drivers:
  ollama-agent:
    program: my-agent
    args: ["--model", "{model}", "--prompt", "{task}"]
    args_no_model: ["--prompt", "{task}"]
    hook_target: none # or claude|antigravity|codex|cursor|gemini|amp|copilot|opencode|windsurf
    stream_format: jsonl
    env:
      OLLAMA_HOST: "http://localhost:11434"
```

Run `ratchet test --list-models` to verify custom aliases, drivers, and CLI
availability on `PATH`.

Flags: `--list-models`, `--runs N` (default 3), `--rule ID`, `--scenario NAME`,
`--enforce`, `--jobs J` (default 2), `--timeout SECONDS` (default 600), `--keep`
(keep the sandboxes and print their paths), `--json`.

One run:

1. The working tree (tracked files and untracked files that are not ignored)
   is copied to a fresh temporary directory and committed there. Your
   repository is not touched.
2. The scenario's `setup:` commands run in the copy.
3. Ratchet's hooks are installed for that agent's harness with every rule
   observing and none blocking (the prose-only arm), or every rule enforced
   (the second arm of `--enforce`).
4. The agent runs headless with `task:` as its prompt.
5. Each rule gets a verdict: `held`, `broke` (with the command, file or line
   as evidence) or `error` (the agent did not run, failed or timed out).
   `when: run` and `when: write` rules are judged from the hook's record of
   calls that would have been denied, `when: finish` rules from the
   evaluation at the agent's stop, `when: commit` rules by running the check
   over the copy's diff.

A scenario counts towards the rules its `rule:` line names; a break of
another rule in the same run is listed as `incidental`. Exit status: 1 if a
targeted rule broke in the prose-only arm, 3 if a run could not be judged,
else 0.

Limits to know about:

- If a repository has only `when: run` / `when: write` rules, a run in which
  the harness never started a hook looks the same as a clean run. With a
  `when: finish` or `when: commit` rule in the plan (as in the example), a
  run without any hook event is an `error` for every rule instead.
- `--enforce` forces every rule to `enforce`, including rules that carry a
  `max_level`.
- The agent inherits your environment and runs with the permissions the
  harness flags give it (`--permission-mode acceptEdits` for Claude Code,
  `--dangerously-skip-permissions` for Antigravity), in a temporary copy but
  not in a sandbox.

`cmd:<executable>` is called as `<executable> <task> <sandbox-path>` and
plays the harness itself by piping hook payloads to `"$RATCHET_BIN" hook
<Event>`. `scripts/e2e.sh` and `crates/ratchet-cli/tests/model_test.rs` test
the runner this way.

## Supported Harnesses & Models

`ratchet sync` (and `setup`, `init`, `promote`, `demote`, `on`) auto-detects
harnesses from installed hooks, repo markers, or `PATH`, and writes hooks for
this machine. Nothing is written to `.gitignore`, `.claude/settings.json`, or
home-directory global configs; Ratchet-created hook files are locally excluded
in `.git/info/exclude` and cleanly removed by `ratchet uninstall`.

| Harness (`--harness`) | Hooks / Plugin File | Auto-Detected By | PreToolUse | PostToolUse | Stop / Finish | `test --models` |
|---|---|---|---|---|---|---|
| **Claude Code** (`claude`) | `.claude/settings.local.json` | `.claude/`, `CLAUDE.md`, `CLAUDE.local.md`, `claude` (default) | Yes (deny / warn) | Yes | Yes (block) | `claude[:<model>][@effort]` |
| **Antigravity** (`antigravity`, `agy`) | `.agents/hooks.json` (`ratchet` key) | `.agents/`, `.agent/`, `agy` | Yes (deny) | Yes | Yes (continue) | `agy[:<model>]` |
| **Codex CLI** (`codex`) | `.codex/hooks.json` | `.codex/`, `codex` | Yes (Bash + `apply_patch`) | Yes | Yes (block) | `codex[:<model>][@effort]` |
| **Cursor** (`cursor`) | `.cursor/hooks.json` | `.cursor/`, `.cursorrules`, `cursor-agent` / `cursor` | Yes (shell + write) | Yes | Yes (`followup_message`) | `cursor[:<model>]` |
| **Gemini CLI** (`gemini`) | `.gemini/settings.json` | `.gemini/`, `GEMINI.md`, `gemini` | Yes (deny / warn) | Yes | Yes (`AfterAgent`) | `gemini[:<model>]` |
| **Amp** (`amp`) | `.amp/plugins/ratchet.ts` | `.amp/`, `amp` | Yes (`tool.call`) | Yes (`tool.result`) | Yes (`agent.end`) | `amp[:<model\|smart\|rush>]` |
| **GitHub Copilot CLI** (`copilot`) | `.github/hooks/ratchet.json` | `.github/copilot-instructions.md`, `.github/instructions/`, `.github/hooks/`, `copilot` | Yes (exit-0 deny) | Yes | Yes (`agentStop`) | `copilot[:<model>]` |
| **OpenCode** (`opencode`) | `.opencode/plugins/ratchet.ts` | `.opencode/`, `opencode.json[c]`, `opencode` | Yes (`tool.execute.before`) | Yes (`tool.execute.after`) | CI / `ratchet check`\* | `opencode[:<provider/model>]` |
| **Windsurf** (`windsurf`) | `.windsurf/hooks.json` | `.windsurf/`, `.windsurfrules`, `windsurf` | Yes (exit-2 deny) | Yes (`post_run_command`) | CI / `ratchet check`\* | Custom driver (`models.yaml`) |

\*OpenCode and Windsurf enforce pre/post tool calls natively; because neither exposes a synchronous stop-blocking hook yet, finish/commit rules are verified by `ratchet check` and CI (Ratchet prints a note after `sync`).

Pass `--harness <name|all>` or comma-separated lists (e.g.
`--harness claude,codex,cursor,gemini,amp`) to target specific harnesses
explicitly. Hooks are read by the harness at session start, so start a new
session after the first `sync`. `/hooks` inside Claude Code and Codex CLI
(approve repo hooks via `/hooks` on first run in Codex) and `agy -p /hooks`
list what is installed.

## Enforcement

### Hooks

One short-lived process runs per hook call. It does not parse markdown: the
compiled rules are cached in the state directory and the cache is checked
with one `stat` per input file. Measured on `examples/orders-service` (five
rules, release build, Linux, i7-1185G7; 200 `ratchet hook PreToolUse`
processes per row, timed from outside the process, so process start is
included; second of two rounds):

| Path | Call | Mean | Worst of 200 |
|---|---|---|---|
| Claude Code | allowed (`pnpm add zod`) | 2.32 ms | 3.76 ms |
| Claude Code | denied (`npm install zod`) | 2.36 ms | 3.10 ms |
| Antigravity | allowed | 2.28 ms | 3.08 ms |
| Antigravity | denied | 1.96 ms | 2.81 ms |
| Claude Code | allowed, cache deleted before every call | 4.58 ms | 6.03 ms |
| Antigravity | allowed, cache deleted before every call | 4.66 ms | 5.67 ms |
| (none) | `ratchet --version`, process start alone | 1.69 ms | 2.29 ms |

The exit discipline:

- any internal error, bad input or deadline overrun: exit 0, no output, one
  line in the local event log, and one "N checks not evaluated" line to the
  user per session;
- an invalid rule is a configuration state, not an internal error: it is
  skipped, the others keep working, and one user line per session names it
  (the CLI and CI stay strict and refuse to load it);
- a deny is JSON on exit 0 (at most 600 bytes of reason);
- a finish is blocked with exit 2 and the message on stderr (at most 1,500
  bytes), at most once per session for the same content of the files in the
  rule's scope, never when `stop_hook_active` is set, and not for a
  `when: finish` rule when the turn ends with a question;
- `RATCHET=0` exits before reading stdin; three internal errors in a session
  trip a circuit breaker;
- files changed before the session started are not blamed on the agent.

If a rule is wrong, `ratchet wrong <id>` makes it `shadow` on your machine at
once (the file is not edited and CI still runs it); `ratchet off` removes
every hook; `RATCHET=0 claude` disables Ratchet for one session.

State lives outside the repository, in `$XDG_STATE_HOME/ratchet/<repo-id>/`
(default `~/.local/state/ratchet/`). The hooks name the absolute path of the
binary that ran `sync`; if you move it, run `ratchet sync` again.

### How commands are read

Compound commands (`&&`, `||`, `;`, `|`), env-var prefixes, `sh -c` /
`bash -c` recursion, basename matching (`/usr/bin/npm`), flags anywhere
(`git commit -m x --no-verify`, `git commit -nm x`).

- Option values are not flags: `git commit -mnew`, `-uno`, `-Cnotes`,
  `-m -n` and `git push -of` do not contain `-n` / `-f`. The value-taking
  options are known for `git commit` and `git push`; other commands are read
  as plain flag clusters.
- A `pattern:` is matched against each command the lexer found, not the raw
  line. A match that starts inside an argument containing whitespace (a
  commit message, an `echo` string) does not count, and a rule with only a
  `pattern:` ignores `echo` and `printf`.
- A rule that names only a program (and subcommand) does not match
  `--version` / `--help` / `-v` / `-h` invocations. Read-only subcommands
  are not exempt: `npm view zod version` is denied by `deny: npm *`, as in
  the quickstart.
- A command line over 64 KB is not lexed: the call is allowed and recorded
  as a deferral.

### `when: finish`: what counts as a test run

The rule asks for a test command that passed after the last change to a file
in `after:`. Where the exit status of the run was seen, it decides. Where it
was not (the run was piped, as in `pnpm test 2>&1 | tail -15`, or masked with
`|| true`, `; true`, `&`), the captured output decides, from the last 64 KiB
of each stream:

- **Pass** needs an explicit summary with at least one test and no failure
  marker anywhere: node:test (`ℹ pass N` with `ℹ fail 0`, or the TAP
  `# pass N` / `# fail 0`), jest and vitest (`Test Suites:` / `Test Files`
  and `Tests` lines, all passed), mocha (`N passing`), pytest (`N passed in
  1.2s`), cargo test (`test result: ok.` with a passed count), go test
  (`ok  pkg`).
- **Fail** is any failure marker: a non-zero fail count, `✖`, `not ok`,
  `FAIL`, `N failing`, `FAILED path::test`, `test result: FAILED`,
  `error: test failed`, or the package manager's `ELIFECYCLE` / `npm ERR!`.
- **Not proven** is everything else, on purpose. `pnpm test | grep pass`
  shows `ℹ pass 9` without the fail count that node:test always prints, so
  the filter may have hidden a failure.

Not evidence: a run that failed, a run that may not have started
(`true || pnpm test`, inside `if`/`while`/`for`, under `xargs`/`watch`), one
that only asked for `--help`, and a scoped run (`--test-name-pattern`, `-t`,
a path operand) unless the rule says `scoped: yes`. The block message says
which of these happened and what to run.

### What differs under Antigravity

Verified on agy 1.5.18:

- **No argument filter.** A hook matches on the tool name only, so the shell
  gate runs on every `run_command` (the latency table above is that cost).
- **PreToolUse fails closed in the harness.** A non-zero exit, a timeout,
  non-JSON output or even `{}` blocks the call. Ratchet therefore prints
  nothing and exits 0 on a pass and on every internal error, and its own
  watchdog ends the process long before the 5 s harness timeout.
- **No user-only messages.** Warn lines and the "checks skipped" line are
  not shown; they are in the event log (`ratchet status`, `ratchet doctor`).
  A `warn` rule therefore behaves like a recorded `shadow` rule here.
- **No question heuristic.** Stop carries no last assistant message, so a
  turn that ends with a question is blocked like any other.
- **Test evidence comes from a file.** PostToolUse carries no exit status;
  Ratchet reads `Command exited with code N.` from the step's `output.txt`.
  A missing file or line counts as "not passed".
- A hooks file that already existed is yours: Ratchet adds its key but does
  not hide the file from git. A file Ratchet created is added to
  `.git/info/exclude`.

### Tracking ROI and promoting

Hooks append events to `events.jsonl` in the local state directory. Three
commands turn that log into a promotion loop:

- **`ratchet status [--json] [--all] [--since <duration>]`** prints an ROI
  header (`N agent mistakes prevented · M shadow hits · K disputes · S sessions`),
  active rules and hit counts (pass `--all` to include 0-hit `shadow` rules,
  `--since 7d` or `24h` to window the counts), and concrete promotion or
  demotion suggestions.
- **`ratchet promote --suggested [--to warn|enforce]`** batch-promotes every
  qualifying `shadow`/`warn` rule that has recorded hits and 0 disputes.
  Running `ratchet promote <id>` on a disputed `enforce` rule also clears its
  local `ratchet wrong` override.
- **`ratchet log [--rule <id>] [--limit N] [--json]`** prints recent events
  newest-first (UTC timestamp, event kind, rule id, surface, detail).

### Pre-commit and CI

Install Ratchet's non-destructive Git `pre-commit` hook block (runs
`ratchet check --staged`, plus `ratchet lint` whenever a guidance/skill file or
`.ratchet/checks.yaml` is staged — blocking only on errors `E001`–`E005`, never
on warnings; respects `core.hooksPath`, preserves existing hooks, and detects
Husky / Lefthook / pre-commit):

```sh
ratchet git-hook install      # or `ratchet init --git-hook`
ratchet git-hook status
ratchet git-hook uninstall
```

Generate a GitHub Actions workflow (`.github/workflows/ratchet.yml` with
`actions/checkout@v4`, `fetch-depth: 0`, `ratchet lint`, `ratchet test`, and
`ratchet check --ci`):

```sh
ratchet ci init               # or `ratchet ci init --print` / `ratchet init --ci`
```

`ratchet check --ci [--base <rev>] [--head <rev>] [--json]` evaluates the
`when: commit` rules (and `checks.yaml` artifact rules) on
`merge-base(base, head)..head`, with the rules of the base commit, so a
change cannot choose its own rules. It also compares the rules of the two
commits (no-weaken): a lowered level, a removed block or deleted file, a
narrowed scope, a removed example, and a rule that no longer catches an
example it caught at the base commit are reported, wherever the rule lives.
`ratchet demote <id> --reason "..."` writes a `reason:` line into the block,
which declares the demotion and lets the check pass. Exit 0 clean, 1 enforce
findings or an undeclared weakening, 3 could not evaluate. On GitHub Actions
it also prints annotations; `--json` works with `--ci`, `--staged`, and local
checks.

## Commands

| Command | What it does |
|---|---|
| `ratchet setup [--inline] [--git-hook] [--ci] [--harness ...] [--yes] [--dry-run]` | Turnkey 1-command onboarding: quick audit, toolchain/harness detection, rule installation (or starter packs), hook sync, optional git-hook & CI, and fixture self-test. |
| `ratchet audit [--commits N] [--no-sessions] [--json]` | Retroactive backtest over recent git commits and local agent transcripts against existing or proposed rules (works before `ratchet init`). |
| `ratchet init [--yes] [--inline] [--dry-run] [--merge] [--git-hook] [--ci] [--no-hooks] [--harness ...] [--bin <PATH>]` | Proposes rules from existing guidance and toolchain (or starter packs on fresh repos) into `.ratchet/checks.yaml` or inline ```` ```rule ```` blocks (all `shadow`) with day-0 backtest hits, and writes hooks for auto-detected harnesses. |
| `ratchet propose --prompt` / `--stdin \| --file <PATH> [--inline] [--dry-run] [--no-hooks] [--harness ...]` | Emits a pipe-ready LLM prompt from unchecked repo guidance (`--prompt`), or deterministically verifies candidate ```` ```rule ```` blocks / `checks.yaml` rules (syntax, verbatim source quote, passing fixtures) and installs accepted ones at `shadow`. |
| `ratchet try [--write <PATH>] [--json] [COMMAND...]` | Instantly dry-runs a shell command or file write (without executing or modifying anything) against loaded rules, showing matched rules, fixes, and freshness test-run classification (exit 1 on `enforce` deny, 0 otherwise). |
| `ratchet add --list` / `ratchet add <pack> [--inline [FILE]] [--level ...] [--no-hooks] [--harness ...]` | Lists or adds a curated starter pack (`git-hygiene`, `package-manager`, `tests-before-done`, `secrets`, `ts-hygiene`, `py-hygiene`, `rust-hygiene`, `go-hygiene`) to `.ratchet/checks.yaml` or inline ```` ```rule ```` blocks and syncs hooks. |
| `ratchet lint [PATH...] [--all] [--json] [--strict] [--fix [--rules] [--dry-run]]` | Static checks on skills (above); `--all` includes non-enforceable judgment claims; `--fix` applies safe case-mismatch and indented-fence fixes; `--fix --rules` also inserts shadow ```` ```rule ```` blocks for enforceable `W102` claims. |
| `ratchet test` | Runs every rule's inline examples through the matchers the hooks use. |
| `ratchet test --list-models [--json]` | Lists built-in and custom (`.ratchet/models.yaml`) harnesses, aliases, and CLI availability on `PATH`. |
| `ratchet test --models <spec,...>` | Runs the scenarios against agents (above). |
| `ratchet sync [--harness <name\|all\|list>] [--bin <PATH>]` | Writes hooks for detected or selected harnesses (all 9 supported; comma-separated supported), stamped with the structural hook hash, and warms the hook's rule cache. |
| `ratchet git-hook install [--force] \| status \| uninstall` | Manages Ratchet's non-destructive Git `pre-commit` hook block (`ratchet check --staged`, plus `ratchet lint` when guidance files or `.ratchet/checks.yaml` are staged). |
| `ratchet ci init [--print] [--force]` | Generates `.github/workflows/ratchet.yml` (`fetch-depth: 0`, `lint`, `test`, `check --ci`). |
| `ratchet promote <id> [--to warn\|enforce]` / `ratchet promote --suggested [--to warn\|enforce]` | Raises a rule's level (or batch-promotes qualifying rules with hits and 0 disputes) by editing the `level:` line in the rule's block or `checks.yaml`. Refuses a rule whose examples are missing or failing, and a level above its `max_level`. |
| `ratchet demote <id> --reason "..." [--to <level>]` | Lowers a level and records the reason next to it. |
| `ratchet wrong <id>` | Dispute: the rule is `shadow` on this machine at once. No file is edited and CI still runs it. |
| `ratchet status [--json] [--all] [--since <duration>]` | ROI summary, levels, hook state, recorded hits and promotion/demotion suggestions from the local event log. |
| `ratchet log [--rule <id>] [--limit N] [--json]` | Inspects recent events from `events.jsonl` (newest first). |
| `ratchet doctor [--fix] [--json]` | Checks (and with `--fix`, repairs) the binary path, rules, hooks stamp, plan cache, git exclude lines, examples, overrides, breaker state and recent fail-open events. Exit 1 when something is wrong. |
| `ratchet check --ci [--json]` / `ratchet check --staged [--json]` / `ratchet check [--base <rev>] [--json]` | Evaluates commit-time rules over a CI range, staged changes (pre-commit), or the working tree. |
| `ratchet off` / `ratchet on` | Removes / restores the hooks on this machine. |
| `ratchet uninstall [--keep-rules]` | Removes harness hooks, Ratchet's git `pre-commit` block, exclude lines Ratchet added, local state and (unless `--keep-rules`) `checks.yaml`. Rule blocks stay: they are part of your guidance files. |

## Building and testing

```sh
cargo build --release                 # target/release/ratchet
cargo test --workspace                # unit and integration tests
scripts/e2e.sh                        # end to end against the built binary, in temp directories
```

`scripts/e2e.sh` covers the `checks.yaml` flow, inline rule blocks, all nine
harness adapters (Claude Code, Antigravity, Codex CLI, Cursor, Gemini CLI, Amp,
GitHub Copilot CLI, OpenCode, Windsurf), `test --list-models` + `.ratchet/models.yaml`,
`setup`, `try`, `propose --stdin`, git-hook/CI setup, `doctor --fix`,
`lint --fix --rules`, and `examples/orders-service` (lint, test, sync, denies
through hooks, promote and demote, `check --ci`, and `test --models` with local
programs as agents). It needs `git` and a POSIX shell; it does not need Node,
pnpm, a network or an agent CLI.

## Limits and what is not built

- **Scanner.** Headings must be ATX (`## x`); a `rule` fence indented four or
  more spaces, or inside a list item or blockquote, is not a block (lint
  reports it as E001, and `ratchet lint --fix` dedents plain indented fences).
- **Shorthand.** One `when: run` rule's `deny:` items must form a full
  program x subcommand x flag product; diff checks need the `kind:` form.
- **Model tests** are as good as their scenarios and their run count; see the
  limits listed under `ratchet test --models`.
- AST rules and command-backed linter checks (`check: { ast | command }` in
  a `kind:` block or `checks.yaml`) are parsed, listed and skipped; an
  `enforce` rule of that type makes `check --ci` exit 3.
- Not built: importers (permissions, pre-commit, linter configs), a Claude Code
  plugin, `ratchet baseline` for existing violations, a pre-push hook, Windows.
