# HemLock roadmap

HemLock ships every feature in one binary and one Rex plugin. A new feature is a module, a row in the `FEATURES` table, a clap subcommand and, where it needs one, a Lua action with a default shortcut (see `DESIGN.md`).

Shipped: **prompts** (0.1.0, 0.1.1).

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

**Rex pieces:** terminal block method `ports` (probed: returns port, address, protocol, pid, first_seen_at), `rex open` (CLI), `session.focus_block`.

**Open questions:** whether "stop" sends Ctrl-C to the pane or signals the pid; showing ports of remote sessions (later, with `rex forward`).

### 4. Project tasks

**What:** a picker of the current project's tasks, read from `package.json` scripts, `Makefile`, `justfile`, `Cargo.toml` (build, test, run) and `.hemlock/tasks.toml` for custom ones. Enter runs the task in a new split beside the current pane; a modifier runs it in a new window or a floating pane.

**Rex pieces:** terminal block method `pwd` / `process` cwd (probed), `session.new_split` with a command (probed via `new_layer`, same layout format).

**Open questions:** whether to remember the last-run task per project and offer "run again".

### 5. Project layouts

**What:** one key opens a project's usual setup, for example an agent pane, a dev server and a log tail, described in a file in the repo (`.hemlock/layout.toml`). If the project's session already exists, focus it instead of creating another.

**Rex pieces:** `session.create` with an initial layout (probed in e2e), `session.list` to find an existing session by label.

**Open questions:** how this sits next to Rex's own session restore; whether to offer "save the current layout to the file".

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
