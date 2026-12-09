# HemLock

HemLock adds features to the [Rex](https://www.superlogical.com/rex) terminal. Every feature ships in one binary, `hemlock`, and one Rex plugin.

- **Pull requests.** Press ⇧⌘G or run `hl pr` to list a repo's PRs and issues, or your queue across repos, grouped by what needs you. Open one to read it, merge it, review it, re-run its checks, or send it to an agent.
- **Diff review.** Press ⇧⌘D or run `hl diff` to review uncommitted changes, a branch, a revision, a patch, or a PR, side by side. Comment on lines, and post the comments to the PR on GitHub.
- **Agents.** `hl send`, `hl ask`, and ⇧⌘A in the diff viewer send text to the agent CLI pane that fits best, such as Claude Code or Codex in the same repo.
- **Prompts.** Press ⌘' to open your prompt library in a floating window. Pick a prompt, fill in its variables, and HemLock pastes it into the pane you were in.

Run `hl` on its own for a menu of these features.

## Requirements

- Rex, for the keys, the palette actions, and agent routing. `hl pr` and `hl diff` also run in other terminals.
- `git`, for `hl diff`.
- The GitHub CLI, `gh`, logged in with `gh auth login`, for `hl pr`, PR diffs, and posting comments. The other features work without it.
- `curl`, for `hemlock upgrade`.

## Install

Install the binary with one of these:

```sh
# Shell installer (macOS and Linux)
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/SurajAdsul/hemlock-rex/releases/latest/download/hemlock-rex-installer.sh | sh

# Homebrew
brew install SurajAdsul/tap/hemlock

# Cargo
cargo install hemlock-rex
```

Then load it into Rex:

```sh
hemlock rex install
```

This writes the plugin to `plugins/hemlock/` next to Rex's `init.lua`, adds one managed block to `init.lua`, and reloads Rex's config. Running it again replaces the block. To remove HemLock from Rex, run `hemlock rex uninstall`.

It also links the short name `hl` to `hemlock`, in the folder where `PATH` finds `hemlock` (for Homebrew, `/opt/homebrew/bin`). If another program already owns `hl`, such as Homebrew's log viewer, HemLock leaves it alone and suggests `alias hl=hemlock`.

HemLock finds `init.lua` the way Rex does: `$REX_CONFIG`, then `$XDG_CONFIG_HOME/rex/init.lua`, then `~/.config/rex/init.lua`.

## Upgrade

```sh
hemlock upgrade --check     # report the latest release and the command that would install it
hemlock upgrade --dry-run   # print the commands, run nothing
hemlock upgrade
```

HemLock asks GitHub for the latest release and upgrades the way it was installed:

| Installed with | `hemlock upgrade` runs |
|---|---|
| Homebrew (the binary is in a Homebrew `Cellar`) | `brew upgrade SurajAdsul/tap/hemlock` |
| Cargo (`~/.cargo/.crates2.json` lists `hemlock-rex`) | `cargo install hemlock-rex --locked` |
| The shell installer (in `~/.cargo/bin` without a cargo record, or where its receipt in `~/.config/hemlock-rex/` says) | the release's `hemlock-rex-installer.sh`, into the same directory |

If HemLock can't tell, for example for a binary in `target/debug`, it prints all three commands and runs none. A build newer than the latest release is left alone.

After the upgrade, the new binary runs `hemlock rex install` when Rex's `init.lua` has the HemLock block, so the plugin files match it. Then run `hemlock rex doctor`.

`--check` exits with 0 when HemLock is up to date, 1 when a newer release exists, and 2 when it can't check, for example offline or after GitHub's rate limit. The check needs `curl`.

## The `hl` menu

Run `hl` with no command to pick a feature: Pull requests, Prompts, Agents, or Diff. The feature then runs in the same pane.

| Key | Action |
|---|---|
| ↑ ↓, j k | Move the selection |
| Enter | Run the selected feature |
| Esc, q, Ctrl+C | Quit |

## Pull requests

Press ⇧⌘G in a local Rex pane, or run `hl pr` in any terminal:

```sh
hl pr                       # the list: this repo's PRs and issues, or your queue outside a repo
hl pr 42                    # PR or issue 42 in this repo (#42 works too)
hl pr cli/cli#42            # PR or issue 42 in another repo
hl pr https://github.com/cli/cli/pull/42
```

HemLock reads GitHub through `gh`. If `gh` is missing or logged out, the list says so and shows the command that fixes it.

`gh`'s login is shared with every other tool you run, and GitHub gives it 5,000 GraphQL points and 5,000 REST requests an hour, so HemLock spends little of them:

- The PR or issue under the cursor is read ahead so Enter paints it at once, but a copy under 5 minutes old isn't read again. Opening a page always loads it fresh.
- Once all your HemLock panes together have spent 1,000 GraphQL points in an hour (hours start on the hour in UTC), HemLock stops reading pages and diffs ahead and refreshes checks every 2 minutes until the hour ends, and the status line says so. What you ask for (opening a page, `R`, opening a check, posting, merging, re-running, the diff) always runs.
- When a reply from GitHub shows fewer than 200 points or requests left, the status line warns. This costs no extra requests.
- When GitHub's rate limit refuses, HemLock waits as long as GitHub asks, an hour at most, and only for the limit that refused: a spent REST limit doesn't stop GraphQL, or the other way round.

### Where ⇧⌘G opens

`[pulls] open` in `config.toml` decides where ⇧⌘G opens `hl pr`:

| `open` | Where |
|---|---|
| `"smart"` (default) | A pane that already shows a HemLock viewer switches to the list in place. A pane at its own shell's prompt gets `hemlock pr` typed. Any other pane gets a split to the right. |
| `"popup"` | A floating window |
| `"tab"` | A new tab |
| `"split"` | A split to the right |

A pane counts as at its own shell's prompt only when all of these hold. Otherwise it gets a split, which is the safe side:

- No other shell started the shell. A `bash` you typed inside zsh gets a split.
- The shell was started with no command or script. A pane whose command is `bash -c '…'` gets a split.
- Nothing else runs in the shell's job. A picker that a key binding runs, such as fzf's Ctrl+T, gets a split.
- The shell reads keys one at a time, as its line editor does.

A line that a shell builtin edits, such as zsh's `vared`, looks like the prompt, so `hemlock pr` is typed there.

### The list

The list has two tabs, **Pull requests** and **Issues**, and shows open or closed items. In a GitHub repo it starts on the repo, unless `[pulls] default_view = "queue"`. Outside a repo it shows your queue:

- PRs you wrote, were asked to review, reviewed, or are assigned to, across repos.
- Issues you wrote, are assigned to, or are mentioned in.

Open PRs are grouped by what needs you, in this order:

| Group | PRs in it |
|---|---|
| Needs your review | Someone else's PR that asks for your review |
| Your PRs needing action | Your PR with a failing check, changes requested, a merge conflict, or an unresolved review thread |
| Ready to merge | Your PR that is approved, not a draft, and has passing checks or none |
| Waiting on others | Your other open PRs |
| Everything else | Other people's PRs |

Each group lists the most recently updated PR first. Closed PRs and issues are one list, most recently updated first. Set `[pulls] order = "updated"` to show open PRs as one list too.

The list shows the last listing it saved at once, then refreshes it from GitHub.

| Key | Action |
|---|---|
| type | Filter by title, number, author, repo, and branch (labels for issues) |
| Ctrl+U | Clear the filter |
| Ctrl+W, Alt+Backspace | Delete the last word of the filter |
| ↑ ↓ | Move the selection |
| PageUp PageDown | Move the selection by a page |
| Home End | Select the first or the last item |
| ← → | Switch between PRs and issues |
| Tab, Shift+Tab | Switch between open and closed |
| Ctrl+T | Switch between the repo and your queue |
| Enter | Open the selected PR or issue |
| Ctrl+O | Open it in the browser |
| Ctrl+Y | Copy its link |
| Ctrl+N | Copy its number: `#42` in the repo view, `owner/repo#42` in the queue |
| Ctrl+S | Send the selected PR to an agent |
| Ctrl+R | Refresh |
| Esc | Clear the filter, or quit when the filter is empty |
| ? | Show these keys, when the filter is empty |
| Ctrl+C | Quit |

### A PR or an issue

A PR opens in five tabs: **Summary**, **Timeline**, **Comments**, **Checks**, and **Code**. An issue has the first three. Press `?` for the keys.

| Key | Action |
|---|---|
| ← →, Tab, Shift+Tab, 1 to 5 | Switch tabs |
| ↑ ↓, j k | Scroll. On **Checks** and **Code**, pick a job or a file. |
| Space, b, PageDown, PageUp | Scroll by a page |
| Ctrl+D, Ctrl+U | Scroll by half a page |
| g, G, Home, End | Go to the top or the bottom |
| ] [ | Pick the next or the previous comment, on **Comments** |
| Enter | **Comments**: reply to the picked comment. **Checks**: open the picked check. **Code**: review the PR's diff in `hl diff`, at the picked file. |
| m | Merge: squash, merge commit, or rebase, as the repo allows |
| x | Close or reopen. An issue closes as completed or not planned. |
| r | Mark ready for review, or convert to a draft. On **Checks**, re-run the failed jobs of the picked job's workflow run. |
| a | Approve, with an optional comment |
| A | Request changes |
| c | Comment |
| s | Send the PR to an agent |
| o | Open on GitHub: the item, or the picked comment or job |
| y | Copy `gh pr checkout <number>` for a PR, with `-R owner/repo` for another repo. Copy the link for an issue. |
| Y | Copy the link |
| n | Copy the number |
| R | Reload |
| q, Esc | Go back to the list, or quit |

**Checks** lists each workflow's checks under its name, failing ones first, with a tally on top. Enter opens a check as GitHub's checks page does: its steps, with the failed step open to its own part of the log, scrolled to its last error. While a check runs, the tab refreshes every 10 seconds, less often (up to every 2 minutes) while nothing changes. While a check is open, its steps refresh that way and the list of checks every 2 minutes. It stops after 15 minutes when the only checks left are queued or waiting, or after 2 hours, and pauses when GitHub's rate limit says so; `R` checks again. GitHub has a job's log only once the job finishes. A check from another service (a commit status or another app's check) has no log here, and `o` opens its page.

| Key in an open check | Action |
|---|---|
| ↑ ↓, j k | Pick a step, or a section in an open step |
| Enter, Space | Open or close the picked step or section |
| n, N | Go to the next or the previous error line |
| y | Copy the picked step's log |
| o | Open the job on GitHub |
| r | Re-run the failed jobs of its workflow run |
| PageDown, PageUp, Ctrl+D, Ctrl+U | Scroll the log |
| Esc, q | Back to the checks, on the same one |

Merge, close, reopen, draft changes, and re-runs ask you to confirm with Enter or `y`. A reply to a review thread goes into that thread. A reply to a conversation comment posts a new comment that quotes it. In a comment box, Enter sends, and Alt+Enter, Shift+Enter, or Ctrl+J starts a new line. Esc cancels.

### Send a PR to an agent

Press `s` on a PR, or Ctrl+S on a PR in the list. The menu offers these actions:

| Action | Shown when | Text |
|---|---|---|
| Address review comments (`address-review-comments`) | The PR has an unresolved review thread | The unresolved threads, each with its file, line, and what was said |
| Fix failing check (`fix-failing-check`) | A check fails | The failing step of the job's log |
| A prompt from your library tagged `pr` | Always | The prompt |

Press Enter or a digit to pick an action. HemLock gathers what the text needs from GitHub, then opens the send box, which shows the agent pane that receives it. See [Agents](#agents).

To change the wording of a built-in action, write a prompt named `pr-address-review-comments` or `pr-fix-failing-check`. Delete that prompt to get the built-in wording back. To hide an action, add its id to `[pulls] hide`. A library prompt's id is its file name.

A PR prompt can use these variables, besides the [prompt variables](#variables):

| Variable | Value |
|---|---|
| `{{pr.repo}}` | `owner/repo` |
| `{{pr.number}}` | The PR's number |
| `{{pr.title}}` | The PR's title |
| `{{pr.branch}}` | The PR's head branch. `{{branch}}` is the same branch. |
| `{{pr.comments}}` | The unresolved review threads |
| `{{pr.failed_log}}` | The failing job's log, from its failing step to just past the first error |

## Diff

Press ⇧⌘D in a local Rex pane, or run `hl diff`. ⇧⌘D opens where `[diff] open` says, with the same values as [`[pulls] open`](#where-g-opens). The Rex palette also has **HemLock: Review Staged Changes** and **HemLock: Review This Branch**.

| Command | Shows |
|---|---|
| `hl diff` | Everything uncommitted: staged, unstaged, and untracked files |
| `hl diff --staged` | Staged changes against `HEAD` |
| `hl diff --branch` | The working tree, untracked files included, against the merge base with the base branch: `origin/HEAD`, else `main`, else `master` |
| `hl diff --base <REF>` | Like `--branch`, against `<REF>` |
| `hl diff --range <SPEC>` | Any revision or range that `git diff` takes, such as `main...HEAD` |
| `hl diff <REVISION>` | That revision against its parent |
| `hl diff --patch <FILE>` | A `.diff` or `.patch` file. `-` reads standard input, as in `git diff \| hl diff --patch -`. |
| `hl diff owner/repo#42` | A PR's diff from GitHub. `#42` and a PR link work too. |

Add paths to show only those files, as in `hl diff src/` or `hl diff --staged README.md`. The uncommitted, staged, and branch diffs reload by themselves when a file changes.

The diff shows old and new side by side. `--inline` shows one column, with removed lines above added ones. `--split` forces side by side. `[diff] layout` sets the default, and `i` switches while you read. HemLock colors the syntax of common languages. It labels each fold, and the top of the screen, with the function or type the code sits in.

| Key | Action |
|---|---|
| j k, ↓ ↑ | Move between lines |
| d u, Ctrl+D Ctrl+U | Move half a page down or up |
| Space b, Ctrl+F Ctrl+B, PageDown PageUp | Move a page down or up |
| g G, Home End | Go to the first or the last line |
| ] n, [ N | Go to the next or the previous file |
| h, l | Fold this file, or open it. On a folded run of unchanged lines, `l` shows it. |
| Enter | Show a folded run of unchanged lines, or fold or open a file |
| f | List the files: type to filter by path, Enter opens one |
| t | Show the outline of the file's functions and types in a sidebar. Press `t` again to close it. |
| T | Show the outline over the diff, with a filter |
| < > | Narrow or widen the outline sidebar |
| i | Switch between side by side and inline |
| W | Wrap long lines |
| H ←, L → | Scroll sideways, when lines don't wrap |
| w | Mark this file viewed and fold it. Press `w` again to unmark it. |
| V, v | Start or end a selection of lines. Esc clears it. |
| c | Comment on the line or the selection. On a file header, write a note on the file. |
| F | Write a note on this file |
| M | Write a note on the whole change |
| m | List the comments |
| y | Copy the line or the selection, with its place |
| Y | Copy every comment, as Markdown |
| @, Ctrl+Enter | Ask an agent about the line or the selection |
| r | Reload |
| ? | Show the keys |
| q, Esc | Quit, or go back to the PR you came from; with notes not sent yet, press it again. Esc first clears a selection |

A file stays viewed until it changes. A place counts lines on the new side, and `(old)` marks an old-side line: `app.rs:8 (old)-6` runs from removed line 8 to new line 6. The outline needs a language that HemLock parses. In the outline sidebar, j k move, Enter jumps, Esc returns to the diff, and `t` closes it. In the file list and the outline overlay, type to filter, ↑ ↓ or Ctrl+N Ctrl+P move, Enter jumps, and Esc closes.

### Comments

Press `c`, `F`, or `M` to write a comment. In the comment box:

| Key | Action |
|---|---|
| Enter | Save the comment |
| Alt+Enter, Shift+Enter, Ctrl+J | Start a new line |
| Ctrl+G | Save the comment and post it to the PR (from a local diff, the branch's open PR) |
| Ctrl+U | Delete the current line |
| Ctrl+W | Delete the last word |
| Esc | Cancel |

HemLock saves the comments and viewed marks of each diff, and shows them the next time you open the same diff. Each repo and source has its own set, so `hl diff` and `hl diff --staged` keep separate comments. Every worktree of a repo shares them.

Press `m` to list the comments of this diff:

| Key | Action |
|---|---|
| j k, ↓ ↑ | Move the selection |
| Enter | Jump to the comment |
| e | Edit it |
| d, Delete | Delete it |
| y | Copy it, with its place |
| p | Post it to the PR |
| Esc, q, m | Close the list |

To print the comments of every diff, run:

```sh
hl comments            # each diff's key, then its comments
hl comments --json     # one object per comment, with its id and its diff's key
```

### Post comments to GitHub

You can post the comments of a PR's diff. Open the diff with `hl diff owner/repo#42`, or press Enter on the PR's **Code** tab. Then press `p` in the comment list, or Ctrl+G in the comment box.

- A comment on a line or a selection becomes a review comment on those lines, at the PR's head commit.
- A note on a file becomes a comment on the file.
- A note on the whole change becomes a comment on the PR's conversation.

You can also post from a local diff (uncommitted, staged, or branch). The comment goes to the open PR from your current branch's upstream, the branch it tracks (`git push -u` sets it), so a PR from your fork's branch is found too. HemLock looks the PR up first, and the question before posting names its number and title. Before it posts a line comment, HemLock reads the PR's diff and checks that those lines have the same numbers and text there; before it posts a note on a file, it checks that the file is in that diff. If they don't match, it doesn't post, and says so: push your commits first, or open the PR's diff to post. A detached HEAD, a branch with no upstream on GitHub, a repo with no remote on GitHub, or a branch with no open PR can't be posted from. Neither can the diff of a commit or a range, which isn't the branch's own change.

A line comment keeps the lines it was written on. If the code at those lines changes later, for example when an agent edits the file, the comment moves to the end of its file marked "its code changed", and HemLock doesn't post it. Sending it to the agent quotes the lines as they were.

HemLock keeps the posted comment's link and doesn't post the same comment twice. Comments on a patch file can't be posted.

## Agents

HemLock sends text to an agent CLI that runs in a Rex pane. `hl send` sends a file or standard input, and `hl ask` adds a question:

```sh
git diff | hl send                              # stdin; opens the send box
hl send notes.md                                # a file
cargo test 2>&1 | hl send --title "cargo test output" --yes
git diff | hl ask --title "this diff"           # opens the send box with a question line
git diff | hl ask --title "this diff" --question "Is this safe?"
```

The viewers send too:

- `@` or Ctrl+Enter in `hl diff`, or ⇧⌘A in Rex, asks about the line or the selection in the diff viewer of this tab.
- `s` on a PR sends one of the [PR actions](#send-a-pr-to-an-agent).

HemLock wraps the text in a code fence, under its title and the directory and branch it came from. `hl send` without `--title` uses the file name, or `Output` for stdin.

### The send box

The send box shows the text and the pane that will receive it. Nothing is sent until you press Enter.

| Key | Action |
|---|---|
| type | Write the question, for an ask |
| Ctrl+U | Clear the question |
| Enter | Send. After a send, jump to the pane. |
| Tab, Shift+Tab | Go to the next or the previous choice |
| Esc, Ctrl+C | Close |

To jump to a pane in another tab, HemLock asks the Rex app to show that tab. The app accepts the request only when **Remote Control** is turned on in Rex's Settings, under General. When Remote Control is off, the send box stays open and says so. The text has already been sent.

`hl send --yes` and `hl ask --question` send without the box when the choice is clear. A tie, or no chosen CLI to start, still opens the box in a terminal, and so does a diff comment sent with `a` or `S`: it stays a draft until you pick a pane, and Esc sends nothing. With no terminal, a tie goes to the first pane, and `hl ask` needs `--question`. `hl send` and `hl ask` exit with 1 when the pane waits on you, or its agent quits before the text is sent.

### How a send picks its pane

1. If `HEMLOCK_AGENT_PANE` is set, the text goes to that pane and nothing else is considered. Set it to a Rex block id, or the end of one. HemLock refuses if the pane runs no agent CLI or waits on you.
2. HemLock collects the panes in this Rex session whose foreground job runs an agent CLI it knows, reading keys one at a time. It knows a CLI only by the name its process shows: argv0, or the script that node or python runs. A process whose executable is a shell is a shell, whatever name it was started under. The pane's foreground process can be the agent, or a wrapper that started it, such as a script or `npx`, but not the pane's own shell. A wrapper's pane counts only while the agent runs. When the agent exits, the wrapper may run a shell, read a line, or forward keys to another terminal, so its pane stops counting. The status a CLI reports to Rex only says whether it's idle, busy, or waiting on you.

   The terminal must be in raw mode, as every agent's interface puts it. A CLI in print mode, such as `claude -p`, never reads the terminal, so anything typed into its pane would wait for the shell and run there. Its pane doesn't count.

   HemLock skips an agent it can't name by its process, even when the agent reports a status: one run over ssh, inside tmux or a container, or from a path with a space in it. An agent that opens an editor in its own job, such as with Ctrl+G, still counts while the editor is open, so the text lands in the editor. A send checks the pane again right before the paste and right before the Enter, but a few milliseconds still pass between that check and the typing.
3. If you chose an agent CLI with `hl agents` or `[agents] cli`, only that CLI's panes stay.
4. If no pane in this session works in the same repo, HemLock also looks in other sessions. It keeps only panes there that work in the same repo.
5. HemLock ranks the panes, best first, by each of these in turn:
   1. The pane that this place last sent to, if it's still open and in the same repo. A place is this session and repo, or the PR, for a PR send.
   2. How the pane's directory relates: the same worktree or the PR's head branch, then another worktree of the repo, then another clone with the same GitHub remote, then anything else.
   3. Where the pane is: this tab, then this session, then another session.
   4. Whether the agent is ready: idle or done, then busy or not reporting, then waiting on you.
   5. The most recently updated.

Then:

- If the best pane waits on you, for an answer or a permission, HemLock sends nothing and says so. In the send box, Enter jumps to that pane.
- If several panes tie on the first three rules, the send box lets you choose with Tab.
- If no pane is left, HemLock starts the chosen CLI in a split to the right, with the text as its first message. With no CLI chosen, the send box offers the installed CLIs that HemLock can start, and the one you start becomes the choice.
- Outside Rex, or when HemLock can't start the CLI, it copies the text to the clipboard and says why.

Run `hl agents --candidates` to see the ranked panes and where a send from here would go, without sending.

### Choose the agent CLI

```sh
hl agents                  # pick from the installed CLIs, or "Any agent pane"
hl agents --set claude     # send only to claude panes, and start claude when none is open
hl agents --unset          # send to any agent pane
hl agents --list           # the known CLIs, where each is installed, and the choice
hl agents --candidates     # the panes a send from here would consider
```

`--list` and `--candidates` take `--json`. The palette action **HemLock: Choose Agent** opens `hl agents` in a floating window. Run it again to close the window.

`[agents] cli` in `config.toml` sets the choice too, and wins over `hl agents --set`.

HemLock can start these CLIs: `claude`, `codex`, `opencode`, `gemini`, `agy`, `cursor-agent`, `grok`, `pi`, `copilot`, and `qwen`. It sends to these but can't start them: `amp`, `aider`, `goose`, `crush`, `droid`, `kilo`, `cline`, and `auggie`. It looks for them on `PATH`, then in `~/.local/bin`, `~/.npm-global/bin`, `~/.cargo/bin`, `~/.opencode/bin`, `~/.grok/bin`, `~/.bun/bin`, `/opt/homebrew/bin`, and `/usr/local/bin`.

## Prompts

Press ⌘' in a local Rex pane. Press ⌘' again to close the picker.

| Key | Action |
|---|---|
| type | Search titles, ids, tags and prompt text |
| Ctrl+U | Clear the search, or the field in the variable form |
| Ctrl+W, Alt+Backspace | Delete the last word of the search or the field |
| ↑ ↓ | Move the selection |
| PageUp PageDown | Move the selection by a page |
| Home End | Select the first or the last prompt |
| Enter | Paste the prompt |
| Shift+Enter, Ctrl+S, Alt+Enter | Paste the prompt, then press Enter in the pane |
| 1 to 9 | Paste the prompt pinned to that slot (when the search is empty) |
| Ctrl+E | Edit the selected prompt in `$EDITOR` |
| Ctrl+N | Write a new prompt in `$EDITOR` |
| Ctrl+Y | Duplicate the selected prompt as `<id>-copy` and open the copy in `$EDITOR` |
| Ctrl+P | Pin the selected prompt to the lowest free slot, or unpin it |
| Ctrl+D | Delete the selected prompt (asks first) |
| Esc | Close the picker, or leave the variable form |

Prompts for the program in the pane rank first. Prompts you use often and recently rank next. When you search, prompts whose title, id or tags match rank above prompts that match only in their text, which must contain each word you type.

If the pane's program has turned on bracketed paste, HemLock wraps the prompt so the program receives it as one paste. If bracketed paste is off, a shell would run a multi-line prompt line by line, so HemLock asks before it pastes.

If the pane can't take the paste, for example because it closed while the picker was open, HemLock copies the filled-in prompt to the system clipboard and says so. If the clipboard can't take it either, HemLock shows the text so you can select it.

The prompts feature works in local sessions only. In a session on a remote host it shows an error.

### Prompt files

Each prompt is one Markdown file in `~/.config/hemlock/prompts/`. The file name, without `.md`, is the prompt's id. Use lowercase letters, digits, `-` and `_`. On first run, HemLock adds three example prompts.

```markdown
---
title: Explain an error
tags: [debug]
apps: [claude, codex]   # rank first in these panes: claude, codex, shell, or a program name
submit: false           # true presses Enter after pasting
pinned: 2               # 1 to 9: press this digit in the picker to paste
---
I hit this error while {{doing_what}}:

{{clipboard}}

Explain what causes it and suggest the smallest fix.
```

Every frontmatter field is optional. The title defaults to the id. A prompt tagged `pr` also appears when you [send a PR to an agent](#send-a-pr-to-an-agent).

### Variables

HemLock fills in these variables:

| Variable | Value |
|---|---|
| `{{cwd}}` | The pane's working directory |
| `{{branch}}` | The git branch in that directory |
| `{{clipboard}}` | The system clipboard |
| `{{date}}` | Today's date, as `2026-12-05` |

Any other `{{name}}` is a field in a form that the picker shows before it pastes. A name used twice is asked for once.

### Commands

```sh
hl prompts                        # pick a prompt here; it's typed at this pane's prompt
hemlock prompts list [--json]     # list the library
hemlock prompts new [<id>]        # create a prompt and open it in $EDITOR
hemlock prompts edit <id>
hemlock prompts rm <id>
hemlock prompts dir               # print the library's directory
```

Rex runs `hemlock prompts pick` and `hemlock prompts paste` for you. The **HemLock: Paste Prompt** action pastes one prompt by id, which you can bind to a key in Rex.

## Configuration

`~/.config/hemlock/config.toml` is optional. Every setting has a default:

```toml
[features.prompts]
enabled = true
keys = { open = "cmd+shift+p", paste = "" }   # "" removes a key

[pulls]
default_view = "repo"   # or "queue": what hl pr shows first in a repo
order = "needs-you"     # or "updated": one list, most recently updated first
open = "smart"          # or "popup", "tab", "split": where ⇧⌘G opens hl pr
hide = []               # send-to-agent action ids to leave out of the menu

[agents]
cli = "claude"          # only this CLI's panes receive sends; leave it out for any agent pane

[diff]
open = "smart"          # where ⇧⌘D opens hl diff, as [pulls] open
layout = "split"        # or "inline"
```

Each feature has a `[features.<id>]` table with `enabled` and `keys`. These are the features, their actions, and the default keys:

| Feature id | Action | Rex palette name | Default key |
|---|---|---|---|
| `pulls` | `open` | HemLock: Pull Requests | ⇧⌘G (`shift+cmd+g`) |
| `prompts` | `open` | HemLock: Prompts… | ⌘' (`cmd+'`) |
| `prompts` | `paste` | HemLock: Paste Prompt | none |
| `agents` | `choose` | HemLock: Choose Agent | none |
| `agents` | `ask` | HemLock: Ask Agent About Selection | ⇧⌘A (`shift+cmd+a`) |
| `diff` | `open` | HemLock: Review Diff | ⇧⌘D (`shift+cmd+d`) |
| `diff` | `staged` | HemLock: Review Staged Changes | none |
| `diff` | `branch` | HemLock: Review This Branch | none |

A key for an action that the feature doesn't have is an error, and so is an unknown setting. Run `hemlock rex plan` to see the features and keys that Rex will load. After you change this file, reload Rex's config with `rex config reload`.

```sh
hemlock config              # where each file is, and whether it exists (same as `hemlock config path`)
hemlock config check        # parse config.toml; exits with 1 on an error
hemlock config keys         # each action, its key, and whether Rex binds the key to it
```

Each takes `--json`. `hemlock config keys` asks the running Rex for its keymap. If Rex doesn't answer, it lists the configured keys only.

## When something doesn't work

Rex loads its config without showing errors, so a broken HemLock setup does nothing: the keys have no effect and the HemLock actions are missing. To find out why, run:

```sh
hemlock rex doctor          # add --json for a machine-readable report
```

Doctor checks the managed block in `init.lua`, the `hemlock` binary it runs, the plugin files, the Rex server, `config.toml`, the actions and keys Rex registered, the control-socket folder, and your prompt files. While the pulls feature is on, it also checks that `gh` is installed and logged in, and that each id in `[pulls] hide` names a send action. These two only warn. Doctor prints one line per check. Under each problem it prints the command that fixes it, often `hemlock rex install` or `rex config reload`. It exits with status 1 if a check fails, and it changes no files.

## Where files live

| Path | Contents |
|---|---|
| `~/.config/hemlock/config.toml` | Optional settings |
| `~/.config/hemlock/prompts/<id>.md` | One file per prompt |
| `~/.local/state/hemlock/usage.json` | How often and when you used each prompt |
| `~/.local/state/hemlock/comments/<hash>.json` | The comments and viewed marks of one diff |
| `~/.local/state/hemlock/agent-cli` | The agent CLI that `hl agents` chose |
| `~/.local/state/hemlock/agent-routes.json` | The pane that each place last sent to. Entries unused for 30 days are dropped. |
| `~/.cache/hemlock/pulls/` | The last PR and issue listings, and the 300 PR and issue pages opened or read ahead last, shown while fresh ones load. Only you can read the folder. Safe to delete. |
| `~/.cache/hemlock/spend/` | How many GitHub GraphQL points all your HemLock panes spent this hour (UTC), one byte per point. Safe to delete. |
| `~/.cache/hemlock/diff/` | PR patches at their head commits and file contents by blob id, so a PR diff you've opened before paints at once. 64 MiB of patches and 256 MiB of contents at most; the least recently used go first. Only you can read the folder. Safe to delete. |
| `/tmp/hemlock-<uid>/<block>.sock` | A running viewer's control socket |

`hemlock config path` prints the paths of `config.toml`, the prompts folder, `usage.json`, Rex's `init.lua`, and the plugin folder. `$XDG_CONFIG_HOME`, `$XDG_STATE_HOME`, and `$XDG_CACHE_HOME` move these files. `$HEMLOCK_HOME` puts all of them in one directory, which the tests use. Nothing moves the sockets: a Rex action runs with launchd's environment, not your shell's, and still has to find them. HemLock refuses the socket folder unless it's yours with mode 700.

## Add a feature

A feature is one module, one row in a table, and one subcommand:

1. Add `src/<feature>/mod.rs` with a `pub const FEATURE: Feature` that names its id, title, actions and default keys, `lua: include_str!("../../lua/<feature>.lua")`, any `checks` that `hemlock rex doctor` runs while the feature is enabled, and a `menu` entry if bare `hl` should offer it.
2. Write `lua/<feature>.lua`. Its `setup(opts)` receives `opts.bin` and `opts.actions`, a list of `{ name, action, key }`. Register each action with `rex.action` and bind its key when `key` isn't nil.
3. Add `crate::<feature>::FEATURE` to `FEATURES` in `src/features.rs`.
4. Add a variant to `Cmd` in `src/main.rs` for the feature's own commands.

`hemlock rex install` then writes the new Lua file, and the loader sets it up.

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
sh scripts/check-rex-install.sh       # install into a throwaway Rex config, run `rex config check`, and break it for doctor
sh scripts/check-upgrade.sh           # hemlock upgrade against fake installs, with fake curl, brew and cargo
sh scripts/diff-fixtures.sh           # record real `git diff` output into src/diff/fixtures/ for the patch parser's tests
python3 scripts/e2e-picker.py         # drive the picker, bare hl and hl prompts in a throwaway Rex session
python3 scripts/e2e-diff.py           # drive every hl diff source, comments, the outline, @ and ⇧⌘D on a temp repo
python3 scripts/e2e-agents.py         # drive agent routing with fake agents in two throwaway Rex sessions
python3 scripts/e2e-pulls.py          # drive hl pr against live GitHub: cli/cli and your queue
python3 scripts/e2e-detail.py         # drive the PR and issue screen against cli/cli and the sandbox
python3 scripts/e2e-pr-wiring.py      # drive PR diffs, the Code tab, send to agent, and posting comments
python3 scripts/bench-first-paint.py RUNS BIN [BIN ...]   # time hl pr's first paint with no cache
```

The check and e2e scripts take the binary to test as their last argument, `target/debug/hemlock` by default. The e2e and bench scripts need a running Rex. Each one creates its own Rex session and destroys it at the end. `e2e-pulls.py`, `e2e-detail.py`, `e2e-pr-wiring.py`, and `bench-first-paint.py` need `gh` logged in. `e2e-detail.py` and `e2e-pr-wiring.py` also read the private repo `SurajAdsul/hemlock-sandbox`.

By default, every script only reads from GitHub. `e2e-detail.py --write` runs each PR and issue action through the screen's keys, and `e2e-pr-wiring.py --write` posts comments from the diff. Both write to `SurajAdsul/hemlock-sandbox` only.

None of these scripts touches your Rex config, prompt library, HemLock state, clipboard, or installed binary.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.
