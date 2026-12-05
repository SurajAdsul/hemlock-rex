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

   **Which agent pane receives a send or an ask (2026-12-05, revised the same day to improve on leaf).**

   *What leaf does* (`src/agent.rs` `find_rex` / `best_candidate` / `deliver_rex` at github.com/DeepanshuMishraa/leaf): it takes the `LEAF_AGENT_PANE` pane if set. Otherwise it considers every pane in this session whose process name matches one of about 20 agent CLIs, and ranks them: the focused pane, then the same tab, then any. A tie goes to the first pane Rex lists. With an agent CLI picked and none open, leaf starts that CLI beside you, already asked. With nothing found, it copies to the clipboard.

   *Where that goes wrong:*
   - **It ignores the repo.** With agents in `api` and `web` open, an ask about `web`'s diff can reach the `api` agent.
   - **It ignores the agent's state.** It pastes and presses Enter into an agent that is showing a permission prompt or asking a question, so the Enter can approve or answer something you never saw.
   - **No continuity.** Two asks in a row can reach different agents, because the result depends on focus and list order, so one conversation splits across panes.
   - **The focused tier rarely applies.** When you ask from the viewer, the focused pane is the viewer itself, which is excluded.
   - **Silent ties and a silent result.** You learn which agent got the text only by looking.
   - **It stops at the session.** An agent working on the same repo in another session isn't considered.

   *HemLock's rule.* The **origin** is the repo and branch the ask or send is about: the viewer's diff source, the PR's repo and head branch, or the source pane's directory.

   1. **Candidates.** Terminal panes where Rex's `program_status` reports an agent `app` (Rex's own detection, e.g. `claude-code`), plus panes whose `process` matches a known agent CLI, for CLIs Rex doesn't detect. HemLock's own pane is excluded, and so is any pane that isn't running the chosen CLI, if one is chosen (`hemlock agents`). HemLock gathers this session first and looks at other sessions only when step 3 needs them.
   2. **Safety filter.** A pane whose state is `waiting`, `input`, `question` or `blocked` is waiting on you, so HemLock never pastes there. If such a pane would have won, HemLock says so ("claude in tab 2 is waiting for your answer") and offers to jump to it.
   3. **Ranking**, compared in order:
      1. **Continuity:** the pane this origin last sent to, recorded per session and repo, and per PR for PR sends, while it is still open and still in that repo.
      2. **Repo match:** the agent's directory is in the same worktree as the origin, or on the PR's head branch; then the same repo in another worktree (same `git rev-parse --git-common-dir`); then the same GitHub repo by remote, for PRs viewed from the queue; then an unrelated directory.
      3. **Place:** the same tab, then the same session, then another session. Another session counts only with a repo match.
      4. **Readiness:** `idle` or `done` before `working`. A working agent queues the text, but you wait longer for the answer.
      5. **Recency:** the newest `program_status.updated_at`.
   4. **Always visible, rarely asked.** The ask box and the send menu show the target before sending (`→ claude · tab 2 · web (feature-x)`), and Tab cycles through the ranked candidates. One-shot actions show a picker only on a real tie, when two panes match on continuity, repo and place. The answer is remembered and becomes the continuity target.
   5. **No candidate.** HemLock starts the chosen CLI in a split to the right of the origin pane, in the repo's top folder, with the text as its first message. If no CLI is chosen yet, it asks once from the installed CLIs and remembers. HemLock copies to the clipboard only when it can't start an agent, or isn't running in Rex. It doesn't create worktrees; the prompt carries the branch, and the agent decides.
   6. **Pinning.** `HEMLOCK_AGENT_PANE` pins one pane. If that pane is closed or waiting on you, HemLock reports it and doesn't fall back to another pane.
   7. **Delivery.** Right before writing, HemLock reads the state again so a prompt that just appeared isn't answered. It then sends a bracketed paste with any inner `ESC[201~` stripped, and Enter outside the paste. Afterwards it confirms `Sent to claude · tab 2 · web`, with a key to jump there.

   Gathering takes about two Rex calls per pane at about 10 ms each, run in parallel. Measure this on a real session before release; if it shows when the ask box opens, cache the candidate list while the box is open.

10. **Send to agent prompts (2026-12-05).** The PR actions' wording (**Address review comments**, **Fix failing check**) ships **built into the binary**, so the actions always work. "Customize" copies one into the prompt library (for example `pr-fix-failing-check.md`); a library prompt with that id overrides the built-in. Deleting the copy reverts to the built-in wording; hiding an action from the menu is a deliberate config option (for example `[pulls] hide = ["fix-failing-check"]`). Upgrades improve the built-in wording for everyone who hasn't customized it. Any library prompt tagged `pr` also appears in the send menu and can use PR variables such as `{{pr.repo}}`, `{{pr.number}}`, `{{pr.title}}`, `{{pr.branch}}`, `{{pr.comments}}` (unresolved threads with file:line) and `{{pr.failed_log}}` (the failing job's log tail). The target is the agent pane chosen by the rule in 9.

    The same built-in-plus-override pattern should apply to any feature that ships prompt wording, so deleting a file never breaks a feature.

11. **Hosts (2026-12-05).** GitHub first, through the `gh` CLI (no token handling in HemLock). The host sits behind one interface (list, view, checks and logs, comment, review, merge) so GitLab (`glab`) or Forgejo/Gitea can be added later without changing the UI, grouping or actions.

## Open questions

None left from the first round. Next: an architecture sketch (types, modules, the host interface, the shared diff viewer) and a phased build plan.
