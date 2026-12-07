# HemLock roadmap

HemLock ships every feature in one binary and one Rex plugin. A new feature is a module, a row in the `FEATURES` table, a clap subcommand and, where it needs one, a Lua action with a default shortcut (see `DESIGN.md`).

Every feature is also a top-level command under the short name `hl` (`hl pr`, `hl diff`, `hl agents`; bare `hl` opens a feature menu). `hl` is a link that `hemlock rex install` creates, because Homebrew already ships a different `hl`; see the CLI section of `DESIGN.md`.

Shipped: **prompts** (0.1.0, 0.1.1). 0.2.1 (tagged 0.2.0 first, whose release never built) adds **`hemlock upgrade`** (6), **`hemlock config`** (7), and everything in `docs/pull-requests-architecture.md` (phases 0–5): pull requests, the diff viewer, and agent routing.

The "Rex pieces" column says what each feature is built on. "Probed" means the call was made on Rex 1.0.1 during HemLock's development; "docs" means it is documented but not yet called.

## Chosen (2026-12-05)

Suggested build order: agent inbox, send output to agent, ports panel, project tasks, project layouts. The first two answer questions nothing else in Rex answers; the last three are smaller and reuse the picker.

### 1. Agent inbox

**What:** a popup listing every pane, across all sessions, that runs an agent (Claude, Codex, …), with its state: needs permission, asking a question, working, done, error. Panes waiting on you sort first, then errors, then done, then working. Enter jumps to the pane. Optionally a macOS notification when a background agent becomes blocked or finishes, with the pane named.

**UX sketch:**
```
┌─ Agents ─────────────────────────────────────────────┐
│ ● needs permission  claude   rex-plugins   2m        │
│ ? question          codex    api-server    5m        │
│ ✓ done              claude   website       12m       │
│ … working           claude   hemlock-wt    40s       │
├──────────────────────────────────────────────────────┤
│ ⏎ jump  ^n notifications on/off  esc close           │
└──────────────────────────────────────────────────────┘
```

**Rex pieces:** terminal block method `program_status` (probed: reports `state`, `app`, `msg`, `updated_at`), `session.list` / `session.list_blocks`, `session.focus_block` (probed). Notifications: Lua event `terminal.program_status_changed` (docs), macOS notification via `osascript` or `terminal-notifier`.

**Open questions:** how much of the agent's question to show (from `msg` or a screen capture); whether notifications live in Lua (event handler) or a long-running `hemlock` process.

### 2. Send output to agent

**What:** from any pane, grab the last command's output (or the last N lines, or the current selection) and paste it into an agent pane as a fenced code block with a short header: the command, the directory, the branch, the exit code. Replaces copy, switch, paste. The target agent pane is picked from a short list (most recently used first).

**Rex pieces:** terminal block method `format` for screen and scrollback (probed), `process` for `last_exit` and cwd (probed), `write` with bracketed paste (probed). Shares the prompt picker's paste and clipboard fallback.

**Open questions:** how to find "the last command's output" reliably (shell integration marks if Rex exposes them, otherwise the text since the last prompt line); a size cap for huge outputs.

### 3. Ports panel

**What:** a popup listing every port that programs in any pane are listening on, with the program, pane and project. Enter opens `http://localhost:<port>` in the browser; other keys copy the URL, jump to the pane, or stop the program.

**Rex pieces:** terminal block method `ports` (probed: returns port, address, protocol, pid, first_seen_at), `rex open` (CLI), `session.focus_block`. Shown in Rex's palette (see "Rex's palette as the picker").

**Open questions:** whether "stop" sends Ctrl-C to the pane or signals the pid; showing ports of remote sessions (later, with `rex forward`).

### 4. Project tasks

**What:** a picker of the current project's tasks, read from `package.json` scripts, `Makefile`, `justfile`, `Cargo.toml` (build, test, run) and `.hemlock/tasks.toml` for custom ones. Enter runs the task in a new split beside the current pane; a modifier runs it in a new window or a floating pane.

**Rex pieces:** terminal block method `pwd` / `process` cwd (probed), `session.new_split` with a command (probed via `new_layer`, same layout format). Shown in Rex's palette (see "Rex's palette as the picker").

**Open questions:** whether to remember the last-run task per project and offer "run again".

### 5. Project layouts

**What:** one key opens a project's usual setup, for example an agent pane, a dev server and a log tail, described in a file in the repo (`.hemlock/layout.toml`). If the project's session already exists, focus it instead of creating another.

**Rex pieces:** `session.create` with an initial layout (probed in e2e), `session.list` to find an existing session by label.

**Open questions:** how this sits next to Rex's own session restore; whether to offer "save the current layout to the file".

## Pull requests, issues and diff review (2026-12-05)

HemLock replaces `leaf pr` and leaf's diff viewer: repo view by default, needs-you grouping, CI / review / comments / size in every row, full leaf PR and issue actions, a shared diff viewer with comments and ask-the-agent, and send-to-agent actions (no worktree management; agents handle worktrees). Design and decisions: `docs/pull-requests.md`. Depends on item 8 (choose agent pane).

## Chosen from leaf (2026-12-05)

Easy pieces taken from leaf (`~/.config/rex/plugins/leaf`, `leaf --help`). leaf's large features (browser, simulators, reader, whiteboard, voices, diff/plan/PR review) are left to leaf.

Suggested order: `hemlock upgrade` and `hemlock config` first (they smooth every later release), then choose agent pane with send output to agent, then agent setup.

### 6. `hemlock upgrade [--check]` (built)

Built on branch `upgrade-config`, with `--dry-run` too. The shell installer is told apart from `cargo install` by `~/.cargo/.crates2.json`, and found outside `~/.cargo` by the receipt it writes to `~/.config/hemlock-rex/hemlock-rex-receipt.json`. `--check` exits 0, 1 (newer release) or 2 (couldn't check).

**What:** checks GitHub for a newer release. `--check` only reports. Otherwise runs the upgrade that matches how HemLock was installed: `brew upgrade SurajAdsul/tap/hemlock` for a Homebrew path, `cargo install hemlock-rex` for `~/.cargo/bin`, the release's shell installer otherwise. Then runs `hemlock rex install` so the plugin files match the new binary (the mismatch doctor reports as `plugin-files`).

**Pieces:** GitHub releases API (`/repos/SurajAdsul/hemlock-rex/releases/latest`), the binary's own path to tell the install method, existing `rex install`. **Size:** small.

### 7. `hemlock config [path | check | keys]` (built)

Built on branch `upgrade-config`. `path` also shows Rex's `init.lua` and the plugin folder; each subcommand takes `--json`.

**What:** `path` prints where `config.toml`, the prompts folder and usage state live; `check` parses `config.toml` and reports errors the way doctor's `plan` check does; `keys` lists every HemLock action with its key and whether Rex has it bound.

**Pieces:** existing `config::load_plan`, `paths`, and doctor's keymap matching. **Size:** small.

### 8. Choose agent pane

**What:** routes every send and ask to the right agent pane. It ranks panes by continuity (the pane this repo last used), then repo match (same worktree, then same repo), then place (tab, session, other session), then readiness and recency. It never pastes into an agent that is waiting on you, and it shows the target before sending, with Tab to change it. With no agent open, it starts the chosen CLI beside you, already asked. `hemlock agents` chooses the CLI and `HEMLOCK_AGENT_PANE` pins a pane. The full rule, and how it improves on leaf's, is in `docs/pull-requests.md` decision 9. Used by send output to agent, the PR actions and ask the agent.

**Pieces:** `session.list` / `list_blocks`, `program_status` (`app`, `state`, `updated_at`; probed) and `process` (`cwd`, names; probed) per pane, `git rev-parse` for repo match, `new_split` to start an agent, Rex's palette picker (`rex.ui.pick`, below). **Size:** small to medium.

### 9. `hemlock agent setup`

**What:** installs a skill for Claude Code and Codex so an agent can use HemLock itself, for example save a prompt with `hemlock prompts new`, list ports, or open the inbox. Mirrors `rex skill setup`, including `--dry-run`.

**Pieces:** agent skill folders (`~/.claude/skills`, `~/.agents/skills`, the same places `rex skill setup` writes). **Size:** small to medium.

### Technique: Rex's palette as the picker

leaf asks its questions in Rex's own command palette with `rex.ui.pick` (present in Rex 1.0.1; checked with `rex do`). Items are `{id, title, subtitle, icon, detail}`, as leaf's `--list` commands print them. The **ports panel** (3) and **project tasks** (4) should use it instead of a popup TUI: less code, the native Rex look, and it works in remote sessions. Prompts keeps its popup because it needs a preview and a fill-in form. Check `type(rex.ui.pick) == "function"` before using it, as leaf does.

### Not easy (noted from leaf)

- **Ask agent about a selection in any pane:** leaf does it only inside its own documents and diffs. Rex exposes no pane selection that we found (`clipboard_read` sees only OSC 52 copies).
- **Run on remote hosts:** leaf runs itself on the host and installs it with cargo if missing. It would lift HemLock's local-only limit; medium work.

## Ideas, not yet chosen

| Idea | What it does | Rex pieces |
|---|---|---|
| Answer agents from the inbox | Approve or deny a permission prompt from the inbox without switching panes, after seeing the question text | `format` (screen text), `write` / `block.event` (keys) |
| Command finished notifications | Notify when a command that ran longer than N seconds finishes in a pane you aren't looking at, with its exit code | `process.last_exit`, Lua timers or events |
| Danger colours | Tint a pane's background when its directory or host matches a pattern you mark as production | terminal block method `set_theme` (listed, not probed), `pwd` |
| Stop all agents | One key sends Esc (or Ctrl-C) to every agent pane, or to every agent in the current session | `program_status` to find them, `block.event` / `rex send-key` |
| Share pane output | Save a pane's screen and scrollback as Markdown (or a gist) to share in a ticket or chat | `format` |
| Context packer | Fuzzy-pick files from the repo and paste them into an agent pane as `@path` references or fenced contents | `pwd`, `git ls-files`, `write` |
| Broadcast prompt | Send one library prompt to several agent panes at once to compare answers | prompt picker's paste, run once per pane |

Rejected: a pane or session switcher (Rex's ⌘K already does it) and clipboard history (Rex only sees OSC 52 copies).
