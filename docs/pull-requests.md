# HemLock pull requests, issues and diff review — design

Goal: an ideal pull request workflow inside Rex that any developer can use, filling the gaps `leaf pr` leaves. That means: no per-repo list, no at-a-glance CI and review state in the list, and no way to start local or agent work from a PR.

## What `leaf pr` does (checked 2026-12-05, leaf 0.20.3)

- `leaf pr` with no argument always shows your cross-repo queue: GitHub search for `author:@me`, `review-requested:@me`, `reviewed-by:@me`, `assignee:@me`. The folder it runs in doesn't matter.
- `leaf pr <n>` looks up #n in the current folder's repo (`gh pr view <n> -R <owner/repo> --json …`).
- List: PRs / Issues (`←→`), All / Assigned (`@`), Open / Merged or Closed (`tab`), type to filter, two-line rows (state icon, title, repo#n; author · date · draft). No CI, review state or comment counts in rows.
- Detail tabs: Summary, Timeline, Comments, Code (side-by-side diff), Checks (jobs → steps → log, re-run). Actions: merge (squash / merge / rebase), close or reopen, ready or draft, approve, comment, reply, open on GitHub, copy checkout command / link / number.
- Data comes from `gh`. `gh pr view --json` fields include `reviewRequests`, `latestReviews`, `statusCheckRollup`, `mergeable` and `mergeStateStatus`.

## What leaf's diff review does (checked 2026-12-05, leaf 0.20.3, scratch repo)

- **Sources:** `leaf diff` (default: everything uncommitted vs HEAD — staged, unstaged and untracked), `--staged`, `--branch` (working tree vs the merge base with the base branch, so committed branch work is included), `--base <ref>`, `--range <spec>`, `--patch <file>`, a revision, a PR or MR URL. Rex palette actions: Review Diff, Review Staged Changes, Review This Branch, Review Changes.
- **Diff view:** one scrolling side-by-side diff of every file; each file has a header (`▎ app.rs +1 −1`, `new file`); unchanged runs fold to `⋯ 6 unmodified lines · <enclosing function>`; changed lines are marked in the gutter; a status bar shows `file:line` and the total `+8 −3`. `i` switches to an inline layout (removed above added, both line numbers).
- **Navigation:** `j/k`, half and full pages, `g/G`, `[ ]` or `n/N` between files, `h/l` fold or open a file, `f` file list with a path filter, `t/T` outline sidebar or overlay (resizable with `< >` or by dragging), `W` wrap, `H/L` sideways scroll, `o` other side, `r` reload.
- **Review:** `V/v` visual selection; `c/C` comment on a line or selection (Enter saves, Ctrl+Enter pastes it into the agent pane, Ctrl+G posts it to GitHub); `F` note on a whole file; `M` note on the whole change; `w` marks a file viewed and folds it; `m` manages comments (jump, resend, delete, post); `y/Y` copies a range or every comment; `@` or Ctrl+Enter (⇧⌘A in Rex) asks the agent about the line or selection. Comments persist across runs; `leaf comments [--json]` lists them with their diff key.
- **Review mode:** `leaf review [--wait | --print]` opens on an overview (`Review · uncommitted changes`, a "Whole change" row, then each file with +/−, notes and viewed marks; `enter` open, `c` note, `w` viewed, `S` send, `C` whole change). `S` asks for a verdict: approve, approve with notes, or request changes; the notes and verdict go to the agent that asked. Closing without a verdict prints "The review was closed without a verdict. Ask the person how they'd like to go on." for that agent. `--wait` is how an agent runs it and waits for the human's verdict (from help; not exercised).

## Decisions

0. **Parity scope (2026-12-05, narrowed the same day).** HemLock aims to replace leaf for **pull requests, issues and diff review**: browsing and acting on PRs and issues, and reading changes (working tree, staged, branch, a revision or range, a patch, a PR) in one diff viewer that the PR Code tab shares. Out of scope for now: leaf's agent review loop (`leaf review --wait` with its approve / approve with notes / request changes verdict), plan review (`leaf plan`), and leaf's browser, simulators, document reader and voices, and whiteboard.

1. **Scope (2026-12-05).** Default to the **repo view**: the open PRs of the repo the current pane is in. One key toggles to the **queue view**, your PRs across repos (authored, review requested, reviewed, assigned). The default view is configurable in `config.toml` (for example `[pulls] default_view = "repo" | "queue"`). Outside a git repo, the queue view is shown whatever the setting.

2. **Row content (2026-12-05).** Every row shows the basics (state icon, title, #number, author, updated how long ago, draft marker) plus **CI status** (✓ passing, ✗ failing, ● running), **review state** (approved, changes requested, review required, your review requested), **comment count** (unresolved review threads), and **size and conflicts** (+added −removed, a marker when the PR conflicts with its base). With all of that, rows take two lines, as in leaf.

3. **Grouping and sorting (2026-12-05).** Grouped by what needs you, in this order: **Needs your review** · **Your PRs needing action** (failing CI, changes requested, conflicts, new comments) · **Ready to merge** · **Waiting on others** · **Everything else**. Newest activity first inside each section; empty sections are hidden; each header shows its count. Applies to both views. A flat "recently updated" order is available as a config default (for example `[pulls] order = "needs-you" | "updated"`).

4. **Actions: full leaf parity plus HemLock extras (2026-12-05).** HemLock replaces `leaf pr`; developers use one tool. So HemLock does everything `leaf pr` does:
   - **Detail view** with Summary, Timeline, Comments, Code (side-by-side diff) and Checks (jobs → steps → log).
   - **Review and merge:** approve, request changes, comment, reply quoting a comment, merge (squash / merge commit / rebase), ready or draft, close or reopen, re-run checks.
   - **Hand-off and copy:** open on GitHub, copy link / number / checkout command.

   On top of that, what leaf can't do:
   - **Send to agent:** send the unresolved review comments, or a failing check's log, to an agent pane with a ready prompt.
5. **Issues too (2026-12-05).** Yes, for parity: PRs and issues, with the issue actions leaf has (comment, reply, close as completed / not planned, reopen, open on GitHub, copy link).

6. **Placement (2026-12-05).** Smart, like leaf: when opened from a pane that sits at a shell prompt or already shows HemLock, HemLock takes over that pane; when the pane is busy (an agent, a server), it opens a split to the right and focuses it; with no pane, a new tab. This is the config default (for example `[pulls] open = "smart" | "popup" | "tab" | "split"`); the other placements stay available as palette actions.

   How leaf does it (from `~/.config/rex/plugins/leaf/init.lua`): the palette action runs `leaf rex place <pane> <label> -- pr`, which types the command at an idle prompt, replaces a leaf view in place, or splits right when the pane is busy. Popups are used only for small pickers.

7. **Diff review (2026-12-05).** The diff viewer is for reading and discussing changes, not an agent sign-off step. It keeps leaf's viewing and navigation (side-by-side and inline layouts, folded unchanged runs with the enclosing function, file list, outline, viewed marks, wrap and sideways scroll) and its **comments**: line and selection comments, file notes and a whole-change note, persisted across runs, listable as JSON for tools, and postable to GitHub on a PR. It adds **ask the agent**: select a line or range, press a key (⇧⌘A in Rex, `@` in the viewer), type a question, and HemLock pastes the code with its file, lines and source (PR, branch, working tree) plus the question into a **running agent pane**, chosen as in roadmap item 8 (choose agent pane). No verdict dialog, no `--wait` hand-off.

8. **Shortcuts (2026-12-05).** Direct chords for the daily actions: `⌘'` prompts (existing), `⇧⌘G` PRs and issues, `⇧⌘D` diff review of the working tree, `⇧⌘A` ask the agent about the selection (the same key leaf uses, so leaf users keep the habit). Less-used features get no default key and live in the Rex palette. Every key is changeable in `config.toml`, and doctor reports clashes (Rex only reports keys bound in config; the Mac app's own menu shortcuts aren't listed, so each default is also checked by pressing it before release).

9. **No worktree management (2026-12-05, replaces the earlier "start work" decision).** HemLock does not create, track or clean up worktrees. Agents can do that themselves (Claude Code can create and enter a worktree; any agent can run `git worktree add`). HemLock's job is to get the right context to the right agent pane: send to agent includes the repo, PR number and title, **branch**, and the comments or failing log, and the built-in wording can suggest checking out the branch or using a worktree (teams can change that wording, see 10).

   **Which agent pane receives a send or an ask.** This matches leaf (`src/agent.rs`, `find_rex` / `best_candidate` / `deliver_rex`, read 2026-12-05 at github.com/DeepanshuMishraa/leaf):
   1. **Pinned pane.** `HEMLOCK_AGENT_PANE` (leaf: `LEAF_AGENT_PANE`) names a pane id, or its suffix. If that pane isn't open, HemLock stops with an error and doesn't fall through to the next steps.
   2. **Candidates.** Every terminal pane in **this session**, in any tab, except HemLock's own pane. A pane counts as an agent pane when its `process` (foreground, then child, then ancestors; script, argv0, path or name) matches a known agent CLI. Leaf knows about 20 (claude, codex, opencode, gemini, agy, cursor-agent, grok, pi, copilot, amp, aider, goose, crush, droid, qwen, kilo, cline, auggie, …) plus any configured in its config. Other sessions are never searched.
   3. **Ranking.** The focused pane of the active tab comes first, then a pane in the same tab as HemLock, then any other candidate. This last tier is how an ask from a new tab reaches an agent running in another tab. Within a tier, leaf takes the first pane Rex lists. HemLock instead orders by most recent activity (`program_status.updated_at`), a deliberate improvement.
   4. **Chosen agent CLI** (roadmap item 8, `hemlock agents`, like `leaf agents`). When one is chosen, only panes running that CLI count. If none is open, HemLock starts it in a split to the right, unfocused, in the current directory, with the prompt as its first message (leaf passes per-CLI flags, for example `opencode --prompt` and `gemini -i`).
   5. **Nothing found.** HemLock copies the text to the clipboard and says so, as leaf does.

   Delivery is a bracketed paste with an inner `ESC[201~` stripped, then Enter outside the paste so the agent submits it. That is the same paste the prompt picker uses. Leaf never asks which pane to use; it always picks one by the rules above. Pinning a pane and choosing a CLI cover the cases where its pick is wrong.

10. **Send to agent prompts (2026-12-05).** The PR actions' wording (**Address review comments**, **Fix failing check**) ships **built into the binary**, so the actions always work. "Customize" copies one into the prompt library (for example `pr-fix-failing-check.md`); a library prompt with that id overrides the built-in. Deleting the copy reverts to the built-in wording; hiding an action from the menu is a deliberate config option (for example `[pulls] hide = ["fix-failing-check"]`). Upgrades improve the built-in wording for everyone who hasn't customized it. Any library prompt tagged `pr` also appears in the send menu and can use PR variables such as `{{pr.repo}}`, `{{pr.number}}`, `{{pr.title}}`, `{{pr.branch}}`, `{{pr.comments}}` (unresolved threads with file:line) and `{{pr.failed_log}}` (the failing job's log tail). The target is the agent pane chosen by the rule in 9.

    The same built-in-plus-override pattern should apply to any feature that ships prompt wording, so deleting a file never breaks a feature.

11. **Hosts (2026-12-05).** GitHub first, through the `gh` CLI (no token handling in HemLock). The host sits behind one interface (list, view, checks and logs, comment, review, merge) so GitLab (`glab`) or Forgejo/Gitea can be added later without changing the UI, grouping or actions.

## Open questions

None left from the first round. Next: an architecture sketch (types, modules, the host interface, the shared diff viewer) and a phased build plan.
