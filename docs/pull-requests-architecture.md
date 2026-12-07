# Pull requests, issues and diff review: architecture sketch

The decisions this implements are in `docs/pull-requests.md`, and the command shape (`hl pr`, `hl diff`, `hl agents`, …) is in the CLI section of `DESIGN.md`. This file covers how the code is organised: modules, core types, data flow, and the order to build it in.

## Facts this rests on (checked 2026-12-05)

- **One GraphQL call fills the list.** `gh api graphql` with one query returns, per PR: draft, updated, head and base branch, additions and deletions, author, `mergeable`, `mergeStateStatus`, `reviewDecision`, `viewerLatestReview`, requested reviewers, review threads with `isResolved`, and the last commit's `statusCheckRollup.state`. The same query can include aliased `search` fields such as `review-requested:@me`. Measured on cli/cli with 3 rows: rate-limit cost 1, 1.3 s wall time. So the list needs a cache that is shown first and then refreshed.
- **Rex keeps what an agent says it is doing.** `program_status` returns `records`; the one without an `id` is the pane's own, with `app` (for example `claude-code`), `state` (`idle`, `working`, `done`, `blocked`, `error`), `kind` for a blocked one (`permission`, `question`, `auth`), `msg` and `updated_at`. Child records (with an `id`) are a program's sub-tasks. `process` returns the foreground process's `cwd`. Each call takes about 10 ms. (Probed on Rex 1.0.1 in phase 0.)
- **A pane runs an agent only when a process in its foreground job is that agent by name** (decided 2026-12-06, after two fixes built on Rex's status failed review). Rex keeps a status after its program exits, and its `owner` is the foreground job's leader when the report arrived, not the reporter. Under a wrapper (`bash -c 'claude; …'`, a launcher script, `npx`) the leader is the wrapper, which outlives the agent. Probed in throwaway sessions, the owner still matched the foreground and the job still held another process after the agent quit, and a paste ran in a shell: when the wrapper `exec`d bash with a child the agent left behind (its parent is now launchd), and when it went on to `pty.spawn` a zsh (as ssh, tmux attach or docker exec do). A launcher that isn't a shell skipped the job check and read the paste itself. Identity alone then failed review too: a CLI in print mode (`claude -p`) never reads the terminal, so the paste and the Enter waited in the terminal's queue and the shell ran them once the CLI exited (zsh and bash run a fenced body as a command substitution). That happened under `bash -c 'claude -p …; …'`, in `x=$(claude -p …)` at the pane's own zsh, and with `claude -p` typed at the prompt. So the rule is that the identified process must also be the one reading the keys:
  - The terminal is in raw mode: Rex's `input_mode` reports `canonical: false`. Every agent's interface reads keys one at a time. A print-mode run, and a shell running a command, leave the terminal canonical.
  - The foreground process Rex names is the agent by its own name: an interpreter's script, else argv0, else the executable's name (Claude Code's executable is named after its version, with argv0 `claude`). A process whose executable is a shell is a shell, whatever its argv0.
  - Else, unless that process is an interactive shell (started with no command or script, as placement's check below reads it), `ps -o pid=,ppid=,pgid=,args= -g <leader>` (about 2 ms on macOS; Linux lists every process with `-A` and filters) lists the leader's process group, and exactly one agent CLI must be among the processes the leader started, directly or through other members. `ps` runs without `COMMAND_MODE`, since `COMMAND_MODE=legacy` makes macOS `ps -g` take no argument and list only the leader. Each member is named the same way as the foreground, with its executable's name read from the kernel (`proc_name` on macOS, `/proc/<pid>/comm` elsewhere), so a bash started as `claude` is a shell. An interactive shell's job members are command substitutions and key bindings, never an agent it wraps. A process left behind by one that exited belongs to launchd, so it never counts, whatever its name. Two different CLIs in one job count as none.
  - The status then only gives the state, and only while its owner (pid and name) is still the foreground and its `app` names the same CLI.
  - Ranking, a pinned pane and a send all use this one check, and a send runs it again right before the paste and right before the Enter. Rex answers `input_mode` in parallel with `process` and `program_status`, so the check costs no extra round trip.
- **Known limits of agent detection.**
  - A few milliseconds pass between the last check and the write. Closing that gap needs a check-and-write in Rex. The raw-mode and process reads are separate calls, so an agent that exits between them while its shell's line editor takes the terminal back can pass both.
  - An agent whose interface leaves raw mode while it works doesn't count until it reads keys again. A send then goes elsewhere or starts an agent, and a pinned send is refused. (Inferred, not probed: prompt_toolkit-based CLIs such as aider leave raw mode between prompts. Claude Code, codex and the e2e fakes stay raw.)
  - An agent that hands the terminal to a program in its own job, such as an editor from Ctrl+G, still looks like the agent.
  - A job that runs the agent in the background (`claude & ssh host`) while another member reads the keys looks like the agent.
  - An agent HemLock can't name by its process doesn't count, even when it reports a status: one run over ssh, inside tmux or a container, or from a path with a space in it.
- **Upstream ask: Rex should record the reporter.** If `program_status` named the process that wrote the OSC 7501 report (the pid on the other end of the terminal, or the foreground process at the time rather than its job's leader), and dropped the record when that process exits, a status alone would prove an agent runs. HemLock could then trust the status and drop the `ps` listing. A check-and-write method (write only while the foreground is still pid P) would close the last gap.
- **gh records the chosen base repo.** `gh repo set-default` writes `remote.<name>.gh-resolved = base` to git config. Reading git config finds the PR repo without a network call.
- **A PR's blobs load by the ids in its patch** (probed 2026-12-06). `gh pr diff` prints abbreviated blob ids (`index 36fc8afffd8..1466114c636`), and GraphQL `object(expression: "36fc8afffd8")` resolves one, so the contents are exactly the blobs GitHub diffed. GraphQL has no merge-base field, so `<base sha>:<path>` would have needed another call (REST `compare`) to find the base side.
- **Loading a PR diff takes two round trips** (measured 2026-12-06, 3 runs each, from Enter to the first paint in a Rex pane): cli/cli#15223 (39 files) 2.7 to 3.5 s; cli/cli#14278 (252 files, 504 blobs, about 9 MB of text) 3.9 to 5.0 s. The limiter is GitHub's response time: `gh pr diff` alone takes 2.2 s for #14278's 767 KB patch, then the 11 blob calls run at once and the slowest, about 1 MB, takes 2.0 to 2.5 s. 25 blobs a call measured the same as 50, within the run-to-run spread.

## Shape

Two shapes were compared.

- **A. One TUI per command.** `hl pr` and `hl diff` are separate apps, and the PR Code tab embeds the diff viewer as a component.
- **B. One viewer app with a screen stack.** Every viewer command starts the same app on a different screen: `hl pr` on List, `hl pr 42` on Detail, `hl diff` on Diff. Detail's Code tab pushes the same Diff screen.

**B is chosen.** It gives decision 6 ("take over a pane that already shows HemLock") and the ⇧⌘A ask a single place to land. A running viewer listens on a control socket, and a request such as "open diff --staged" or "ask" pushes a screen or opens the ask box, with no second process. Under A, each app would need its own control channel and its own embedding rules.

The prompts popup stays separate. It has a different lifecycle: a floating layer, a paste target, and it closes after one use.

Each screen keeps its state in plain data. Its key handler returns **effects** (`Fetch`, `RunAction`, `Send`, `OpenBrowser`, `Push(Screen)`, `Pop`), and the app loop runs them, so screen logic is tested without a terminal, `gh` or Rex. This is the pattern `prompts/picker/state.rs` already uses.

## Layout

```
src/
  main.rs            clap; bin name taken from argv0 (hl or hemlock); bare command opens menu
  menu.rs            bare `hl`: pick a feature, then exec this binary with its subcommand
  shortname.rs       the hl link: ensure, remove, check (rex install, upgrade, doctor)
  features.rs        + pulls, diff, agents rows
  git.rs             RepoLoc from a directory: toplevel, common dir, branch, RepoId from remotes
  forge/
    mod.rs           Forge trait, RepoId, ItemRef, PrRow, IssueRow, Detail, Action
    github/
      mod.rs         GitHub: Forge, built on Gh
      gh.rs          runs `gh` (the one place that spawns it); a fixture runner for tests
      query.rs       GraphQL documents (list, detail, threads, checks)
      review.rs      a PR's diff (REST) and head (GraphQL), blobs by id, posting review comments
      parse.rs       JSON into forge types; all validation happens here
    joblog.rs        an Actions job's raw log into timed, marked lines, and those into its steps
  view/              the viewer app (shape B)
    app.rs           screen stack, effect runner, background jobs over a channel
    term.rs          terminal setup, event loop (keys, resize, job results, control requests)
    control.rs       control socket server: open <args>, ask
    widgets.rs       sectioned list, status bar, text input, tabs
    design.rs        Design: every visual choice of the list, page and diff, its presets,
                     and SHIPPED, the one the viewer draws with (docs/design-preview.md)
  pulls/
    mod.rs           FEATURE row, `hl pr` command
    section.rs       pure: PrRow into Section (decision 3)
    cache.rs         last listing per scope, shown first and then refreshed
    list.rs          List screen (repo and queue views, PRs and issues, open and closed)
    detail/          Detail screen: Summary, Timeline, Comments, Code, Checks
      job.rs         a check opened from Checks: its steps, each open step's share of the log
    send.rs          built-in send-to-agent prompts, library override (decision 10), the
                     PR context they fill in (threads, the failing step's log)
    sendmenu.rs      send menu screen: the actions that apply; picking opens the send box
  diff/
    mod.rs           FEATURE row, `hl diff` and `hl comments`
    source.rs        DiffSource into a unified patch (git or forge)
    pr.rs            a PR diff in stages: patch (paired with the head read before it, confirmed by one after), then blobs; prefetch
    cache.rs         disk caches: each PR's patch at its head, confirmed or not; blob texts by blob id
    patch.rs         unified diff parser into Diff
    layout.rs        pure: Diff and settings into display rows (split, inline, folds)
    words.rs         pure: pair removed and added lines, mark the changed words (`similar`)
    blobs.rs         full old and new file contents (git cat-file --batch, or GraphQL blobs)
    syntax.rs        tree-sitter: token colours, scopes (fold labels, sticky lines, outline,
                     the enclosing function in asks), parsed per file side on first draw
    watch.rs         reload working-tree diffs when files change (`notify`)
    comments.rs      comment store (JSON per diff key)
    post.rs          posting a PR diff's comments to the forge
    screen.rs        Diff screen: navigation, selection, comments, ask box
  dev/               hidden `hemlock dev preview`: the real screens from a snapshot, presets,
                     ui.toml live reload, --record (docs/design-preview.md)
  agent/
    mod.rs           `hl agents`, `hl ask`, `hl send`
    gather.rs        candidates from Rex (list_blocks, program_status, process)
    rank.rs          pure: candidates and continuity into a Route (decision 9)
    clis.rs          known agent CLIs: names, aliases, how to start one already asked
    continuity.rs    the last pane each origin sent to
  rex/
    client.rs        + list_sessions, list_blocks, program_status, process (cwd), new_split, inspect
    paste.rs         moved from prompts/paste.rs, shared by prompts and agent
    place.rs         `hemlock rex place` (decision 6)
    tell.rs          `hemlock rex tell <block> ask`: the pane, else another pane in its tab
                     whose viewer answers, which is focused (client side of view/control.rs)
    theme.rs         Rex's theme from the Mac app's preferences, read only (diff tints)
lua/
  pulls.lua          ⇧⌘G: place `hl pr`
  diff.lua           ⇧⌘D: place `hl diff`; palette: staged, branch
  agent.lua          ⇧⌘A: tell the viewer in this tab to ask; palette: Choose Agent
```

## Core types

```rust
// forge
pub struct RepoId { owner: String, name: String }            // "owner/name", parsed once
pub enum ItemRef { Pr(RepoId, u64), Issue(RepoId, u64) }
pub enum Scope { Repo(RepoId), Queue }

pub struct PrRow {
    item: ItemRef, title: String, author: String, url: String,
    updated: jiff::Timestamp, draft: bool, head: String, base: String,
    ci: Ci, review: Review, unresolved: u32,
    size: Size, conflict: bool,
    you: Involvement,
}
pub enum Ci { None, Pending, Passing, Failing }
pub enum Review { None, Required, Approved, ChangesRequested }
pub struct Size { added: u32, removed: u32 }
pub struct Involvement { review_requested: bool, authored: bool, assigned: bool, reviewed: bool }

pub struct IssueRow { item: ItemRef, title: String, author: String, url: String,
    updated: jiff::Timestamp, labels: Vec<String>, comments: u32, assigned_to_you: bool }

pub struct Listing { scope: Scope, state: ItemState, prs: Vec<PrRow>, issues: Vec<IssueRow>,
    fetched: jiff::Timestamp }
pub enum ItemState { Open, Closed }  // closed includes merged

pub enum Action {
    Approve { body: Option<String> }, RequestChanges { body: String }, Comment { body: String },
    Reply { thread: String, body: String },
    Merge(MergeMethod), SetDraft(bool), Close, Reopen,
    CloseIssue(CloseReason), RerunChecks { run: u64 },
}

pub trait Forge {
    fn list(&self, scope: &Scope, state: ItemState) -> Result<Listing>;
    fn detail(&self, item: &ItemRef) -> Result<(Detail, Option<Vec<Thread>>)>; // a PR's threads in the same call
    fn threads(&self, pr: &ItemRef) -> Result<Vec<Thread>>;        // unresolved first, file:line
    fn checks(&self, pr: &ItemRef) -> Result<Vec<CheckRun>>;
    fn job_log(&self, pr: &ItemRef, job: u64) -> Result<String>;
    fn diff(&self, pr: &ItemRef) -> Result<String>;                 // unified diff, one REST call; names no commit
    fn head(&self, pr: &ItemRef) -> Result<PrHead>;                 // head sha and branches, one GraphQL call
    fn blobs(&self, repo: &RepoId, ids: &[&str], max_bytes: u64) -> Result<Vec<Option<Blob>>>;
    fn act(&self, item: &ItemRef, action: Action) -> Result<()>;
    fn post_comment(&self, pr: &ItemRef, at: &Anchor, body: &str) -> Result<String>;  // url
}
pub struct PrPatch { diff: String, head: PrHead }   // a diff and the head read before it
pub struct PrHead { oid: String, branch: String, base: String }   // headRefOid, headRefName, baseRefName
pub struct Blob { oid: String, text: Option<String> }   // full id; no text only when GitHub says binary, truncated or too large
pub enum Anchor {                                   // where a posted comment goes
    Line { commit: String, path: String, side: DiffSide, start: u32, end: u32 },
    File { commit: String, path: String },          // subject_type=file
    Pr,                                             // a comment on the conversation
}

// pulls/section.rs, decision 3
pub enum Section { NeedsYourReview, YourPrsNeedAction, ReadyToMerge, WaitingOnOthers, Everything }
pub fn section(row: &PrRow) -> Section;
//   review requested and not yours                     -> NeedsYourReview
//   yours and (CI failing, changes requested,
//              conflict or unresolved threads)          -> YourPrsNeedAction
//   yours, approved, CI passing or none,
//              no conflict, not draft                   -> ReadyToMerge
//   yours otherwise                                    -> WaitingOnOthers
//   anything else                                      -> Everything

// git.rs
pub struct RepoLoc { toplevel: PathBuf, common_dir: PathBuf, branch: Option<String>,
    repo: Option<RepoId> }  // remote with gh-resolved=base, else upstream, else origin

// diff
pub enum DiffSource { Uncommitted, Staged, Branch { base: Option<String> }, Range(String),
    Revision(String), Patch(PathBuf), Pr(ItemRef) }
pub struct Diff { files: Vec<FileDiff> }
pub struct FileDiff { old_path: Option<String>, new_path: Option<String>, status: FileStatus,
    hunks: Vec<Hunk> }
pub struct Hunk { old_start: u32, new_start: u32, context: String /* git's function name */,
    lines: Vec<DiffLine> }
pub struct DiffLine { kind: LineKind, old_no: Option<u32>, new_no: Option<u32>, text: String }

// The review key: repo common dir + source spec; a PR's is `pr owner/repo#n <head sha>`,
// so a push starts a fresh review whose line numbers match the new diff.
pub enum Target { Line { file: String, side: Side, start: u32, end: u32 },
    File { file: String }, Change }
pub struct Comment { id: u64, target: Target, body: String, created: jiff::Timestamp,
    posted: Option<String> /* the URL once posted */ }

// agent, decision 9
pub struct Origin { session: SessionId, block: Option<BlockId>, tab: Option<WindowId>,
    repo: Option<RepoLoc>, pr: Option<ItemRef> }
pub struct Candidate { session: SessionId, block: BlockId, tab: WindowId, cli: AgentCli,
    state: ProgramState, updated: jiff::Timestamp, cwd: PathBuf,
    repo_match: RepoMatch, place: Place }
pub enum ProgramState { Idle, Working, Done, Blocked(Wait), Error, Other(String) }  // Rex keeps only these
pub enum Wait { Permission, Question, Auth, Unknown }                              // a blocked record's kind
pub enum RepoMatch { Unrelated, SameRemote, SameRepo, SameWorktree }   // Ord: last is best
pub enum Place { OtherSession, SameSession, SameTab }                  // Ord: last is best
pub enum Route {
    Send(Candidate),
    Choose(Vec<Candidate>),      // a real tie, best first
    Waiting(Candidate),          // the best pane is waiting on you; never pasted into
    Start(Option<&'static Cli>), // None: no CLI chosen, so ask which
    Clipboard(Why),
}
pub struct Ranking { candidates: Vec<Candidate> /* best first, blocked kept */, route: Route }
pub fn rank(cands: Vec<Candidate>, continuity: Option<&BlockId>, chosen: Option<&'static Cli>) -> Ranking;
//   sort key: (is continuity target, repo_match, place, idle/done before working, updated)
```

## Diff: how leaf and lumen do it, and what HemLock does

Read 2026-12-05 from source: leaf (`Cargo.toml`, `src/diff.rs`, `src/linediff.rs`, `src/syntax.rs`, `src/rextheme.rs`) and lumen, github.com/jnsahaj/lumen (`Cargo.toml`, `src/command/diff/{git,diff_algo,theme,context,sticky_lines,watcher}.rs`, `highlight/`).

| | leaf | lumen | HemLock |
|---|---|---|---|
| Where hunks come from | `git diff` patch, parsed by leaf | old and new full file contents, line-diffed by `similar` (`TextDiff::from_lines`) | `git diff` or GitHub's patch, as leaf |
| Full file contents | no; context is what the patch has | yes: git locally; one `gh api …/contents` REST call per file for a PR, 8 at a time | yes: one `git cat-file --batch` process locally; for a PR, GraphQL `object(expression: "<blob id>")` by the patch's blob ids, 50 per call, the calls at once |
| Pairing removed and added lines | by similarity, so moved lines pair with their match (from `@pierre/diffs`) | by position, as GitHub does | by similarity, as leaf |
| Changed words | `similar` word diff | `similar` unicode-word diff, shown only when at least 20% of the line is unchanged (git's diff-highlight rule) | `similar`, with both the similarity pairing and the 20% rule |
| Syntax colours | WebAssembly lexers run by `wasmtime` | `tree-sitter-highlight` with about 19 grammars compiled in, run on whole files | `tree-sitter-highlight` on whole files, with 15 grammar crates chosen by their measured size (below) |
| Code structure | regex outline | tree-sitter: sticky scope lines and context lines while scrolling | tree-sitter: sticky scope lines, real enclosing-function fold labels, outline, and the enclosing function in ask-the-agent context |
| Colour scheme | the terminal's palette; reads Rex's theme from the Mac app's settings, else asks the terminal | 11 fixed RGB themes (GitHub, gruvbox, one-dark, solarized, flexoki, …), dark or light picked by background luminance (`terminal-light`) | tokens in the terminal's 16-colour palette, so they follow the Rex theme; line tints blended from the real background, read from Rex's preferences as leaf does (Rex 1.0.1 doesn't answer OSC 11), else asked with OSC 11 |
| Live reload | `r` | file watcher (`notify`, debounced) | file watcher for working-tree diffs, so edits an agent makes appear while you read |

Why each HemLock choice:
- **Hunks from git or GitHub, not recomputed.** A posted comment's line numbers must match the diff GitHub shows, and a local diff should match what `git diff` prints, including the user's `diff.algorithm` and rename settings. Lumen recomputes hunks with its own Myers diff, so its hunks can differ from GitHub's.
- **Full file contents as well.** With whole files, unchanged runs expand to any length, multi-line strings and comments highlight correctly (per-hunk highlighting gets them wrong), and tree-sitter can parse the file for structure. HemLock fetches them more cheaply than lumen. Checked: one GraphQL call returned two whole files from cli/cli, with `null` for a missing path (a new or deleted file), for rate-limit cost 1 in 0.5 s.
- **tree-sitter over syntect.** Colours alone would favour syntect, which covers more languages with no C code. But the parse tree also gives sticky scope lines, fold labels, the outline, and the enclosing function to send with an ask. Files in languages without a compiled grammar show plain, with the structure features off. `cargo install` needs a C compiler for the grammars; the prebuilt brew and shell installs don't.
- **Which grammars (measured 2026-12-06).** Each grammar's parse tables are linked whole, so each costs its full size. Linked bytes per grammar, from a release build's linker map (`-Wl,-map`): SQL (`tree-sitter-sequel`) 13.4 MB, C# 7.2 MB, Swift 4.2 MB, C++ 3.4 MB, TypeScript and TSX 2.9 MB, Ruby 2.1 MB, Elixir 1.4 MB, Bash 1.4 MB, Rust 1.1 MB, PHP 1.1 MB, Markdown 0.8 MB, Zig 0.7 MB, C 0.6 MB, Python 0.5 MB, Java 0.4 MB, JavaScript 0.4 MB, Go 0.2 MB, YAML 0.2 MB, CSS 0.1 MB, and TOML, HTML and JSON under 30 KB each; tree-sitter's runtime and the regex crates its queries use add 1.4 MB once. With all of them the binary went from 5.9 MB to 50.5 MB. HemLock keeps a grammar when it costs at most about 1.5 MB and the language is common in the repos people review, with TypeScript as the one exception: TypeScript, TSX, JavaScript, Rust, Python, Go, Java, C, PHP, Bash, Markdown, JSON, YAML, TOML, CSS and HTML. That is a 17.8 MB release binary. Left out: SQL, C#, Swift and C++ for their size, Ruby at 2.1 MB, and Elixir and Zig as less common. Kotlin has no healthy crate: `tree-sitter-kotlin-ng` ships no highlight query, and `tree-sitter-kotlin` targets an old tree-sitter. Each language's queries compile on first use (Rust 33 ms, TypeScript 40 ms, most under 5 ms), on a thread started as the diff loads, so the first draw doesn't wait for them. A side parses at about 3-4 MB/s; a side over 512 KB shows plain.
- **Terminal palette over fixed themes.** Fixed RGB themes clash with whatever theme the user picked in Rex. The 16-colour palette follows it in light and dark with no detection. Only the added and removed line tints need the real background colour, to blend a faint green or red into it.

## Data flow## Data flow

**`hl pr`:**
1. Find `RepoLoc` from the cwd. Choose the scope: repo, or the queue when outside a repo or `default_view = "queue"`.
2. Show the cached `Listing` for that scope at once, marked with its age.
3. A background job runs `Forge::list`, which is one GraphQL call; the queue view uses four aliased searches in that call. The fresh listing replaces the cached one and is written back to the cache.
4. `section()` groups the rows, and the List screen renders them.

Toggling views or states runs the same steps for the new scope.

**Opening a PR or issue page (stale-while-revalidate):**
1. `detail::page_jobs` names what the first screen waits on: the item, and for a PR its checks. The two are fetched at once. A PR's review threads come in the item's call (`query::detail` holds the `reviewThreads` selection in its `PullRequest` arm), and `Job::Detail` delivers them as their own part, `Done::Threads`, before the item's `Done::Detail`; with the threads the query still prices 1 point, where a query of their own cost 1 more (`rateLimit(dryRun: true)` on cli/cli#15111, 2026-12-06). First-screen time, item and threads apart against together, median of 4: cli/cli#15111 1.44 against 1.42 s, hemlock-sandbox#7 0.74 against 0.88 s. The checks stay a query of their own: the Checks tab polls them, and with them in the same query it prices 2. Only what needs the threads alone, a send's `{{pr.comments}}`, asks `Forge::threads`. Threads the item's call can't deliver (GitHub nulled them in a partial reply, or they don't parse) fail as the `Threads` part alone (`ItemThreads`): the item still lands, and the Comments tab says why.
2. For each part, the threads with the item's, `App::start` paints the last copy at once as `Done::Saved`: this run's from memory, else the disk's (`cache::Pages`). The status line says "Refreshing… showing the copy saved 5m ago".
3. The fresh part replaces it, and its thread writes it to disk. If the refresh fails, the saved copy stays up and the status line says why it couldn't refresh and how old the copy is.
4. Actions that act on what the item is now wait for a fresh copy: merge, approve, request changes, close and reopen, ready and draft, and re-run (which waits for fresh checks). A comment or reply doesn't depend on the item's state, so it works on a saved copy. An action that succeeds drops every saved copy of its item, so the reload paints nothing stale.
5. A part already being fetched isn't fetched twice; the second ask joins the first.
6. Each item's page has an epoch (`cache::Epoch`), and every page fetch is tagged with the epoch it started in. An action that succeeds, and `R` (`Effect::Renew`), start the next epoch. A fetch from an earlier one is stale when it lands: nothing keeps it, saves it or shows it, and nothing joins it. Its thread checks the epoch under the same lock that forgetting and pruning take (`cache::Disk`), so it can't write after the item was forgotten. So a fetch that began before a comment was posted can't put the page back as it was, and `R` on a hung fetch starts a new one instead of waiting on it.
7. A job thread that panics reports the panic as its job's error, so a page or action never waits on it forever (`panics::catch`). Every thread HemLock starts goes through `panics::spawn`, which hands a panic to whatever waits on the thread, and a test checks that none starts any other way: a diff's loader, head reads and post (the load's or post's error), the file watcher ("Not watching for changes"), the send box's pane search and send (its failed stage; a send says the text may have gone out), a control-socket request (its error reply), and compiling a language's colour queries, which settles to plain text. The key reader is the exception that ends the viewer: a read that fails or panics gives the terminal back and exits with the reason, since a viewer that can't read keys can't be left. ratatui's panic hook gives the terminal back only for a panic on the thread that draws, outside a catch. It stays quiet on other threads rather than only inside a catch, because a scoped thread's panic reaches the thread that joins it, which a catch's flag doesn't follow, and a thread a library starts can't be wrapped at all: giving the terminal back there would break the screen for a panic that's already handled. The cache keys an item by its repo in lower case, as GitHub and the Mac's disk match names, and so does the list of page parts being fetched, so a page opened as `CLI/cli#7` joins the read-ahead of `cli/cli#7`.

**Read-ahead:** a list row the cursor rests on for 150 ms (`Effect::WakeIn`, then `Screen::wake`) is fetched into the same cache with `Job::ReadAhead`, so Enter paints it at once. A wake belongs to the screen that asked for it and fires only while that screen is on top, so a row the cursor came to under a page is read once the list is back. One item reads ahead at a time; a rest during one waits for it, replacing any earlier waiting rest. gh has no timeout, so a read-ahead still running after 15 s stops holding up the next: the loop checks every tick (100 ms) and starts the waiting rest then, with no other rest or landing needed. A row whose copy is under 5 min old isn't read again (`READ_AHEAD_FRESH`; the person chose it on 2026-12-06 after a copy differed from a fresh read in 0 of 11 tries at 2 min, 1 of 12 at 5 min and 4 of 12 at 30 min; it was 30 s): the copy in memory, else the one on disk, which another HemLock on the same `HEMLOCK_HOME` may have just fetched and which is then taken into memory so Enter paints it. Disk copies are dated by when their fetch began, and one that began before this HemLock's last action on the item or `R` (`Pages::renew`, `Pages::forget`) doesn't count, so an older copy can't stand in for the one an action asked for. A row's threads come with its item, so the item's copy's age is theirs. Two panes resting on the same rows read each page once between them, not once each (the two-pane budget test: 99 points where it spent 129, at 3 points a page; 87 since the threads came with the item, at 2). Scrolling back up 30 rows within 5 min reads none again (46 points at 30 s).

**Patch prefetch:** once a PR page that has been opened this run has its `Detail` fetched (a read-ahead of a row only rested on doesn't count), the app keeps the PR's patch at the head it names (`pr::prefetch_pr_patch`, in the background), so the Code tab and `hl diff` paint it with no call. A saved copy's head may be behind, and showing one always fetches the page, so only a fetched `Detail` starts one. The page's head read pairs the diff, so a prefetch costs the diff (REST), one head check after it and, for a PR with at most 50 blob ids, one blob call (GraphQL, one point each): two GraphQL points and one REST call per opened PR on top of the page's two (three until the threads came with the item). Until 2026-12-06 every row read ahead was prefetched too; measured that day (cli/cli#14373 and #15250, 2 runs each, scratch tool `codetab.py`), a Code tab opened after 3 s on the page was current as fast from a patch fetched as the page opened (0.56 s; 2.4 to 3.1 s) as from one fetched from the list (0.58 to 1.0 s; 2.0 to 2.8 s), while scrolling 30 rows spent 57 of its 155 points and all 31 REST calls on patches nobody opened. A Code tab opened at once after the page paints from the patch fetched on opening, current up to 0.9 s later than from the list's; with no prefetch at all it painted after 1.1 to 1.5 s. The patch is kept, unconfirmed, as soon as it parses, and confirmed once the head read after the diff agrees; when that read disagrees, the diff is read again under the new head, three times at most. A patch kept and confirmed at that head and blobs already on disk cost no call; an unconfirmed one is fetched again. One runs at a time, the latest asked waits, replacing any earlier one, and none runs twice for an item at one head in a run, even after a failure, so opening pages never costs more than one prefetch per PR and head. A prefetch running 30 s stops holding up the next, which the loop starts on the tick its time is up. A failure says nothing: the diff fetches its own patch when opened. A diff opened while a prefetch of the same PR runs (list, rest, Enter, Code tab) doesn't fetch the patch too: it waits for the prefetch to keep it, paints it, waits for the prefetch to confirm it and keep the blobs, and uses those, for at most 3 s in all; past that, or once the prefetch ends without them, it fetches what it lacks as it would anyway. Its head check starts at once. When the patch it painted is behind GitHub's head, or it knew a head GitHub has moved past, it doesn't wait for a confirmation that can't come: it waits, within the same 3 s, for the prefetch to keep and confirm the patch at GitHub's head, paints that, and fetches no diff. A patch kept and confirmed at GitHub's head is used the same way, prefetch or not; an unconfirmed one never is, since a pair whose read after its diff disagreed can match GitHub's head again after a push back, which a head check can't tell apart. A prefetch that starts while a diff of the same PR loads (the Code tab opened before the page's `Detail` landed) makes no call: the load fetches and keeps the patch itself. Loads and prefetches are listed together under one lock, keyed by the file the patch is kept in (`Cache::patch_file`), so a load starting at the same moment either is seen by the prefetch or waits on it, and viewers on other caches don't hold each other up. A prefetch writes only to the diff cache, where a patch is found by the head a caller knows and checked against GitHub when shown, so it can't undo an action or `R` the way a page fetch from an earlier epoch could.

**A check's steps and log:** The checks query (`query::CHECKS`) asks for each workflow run's jobs without their steps. It costs 1 GraphQL point; with `steps(first: 100)` under each of 50 runs of 50 suites it cost 26 (both measured with `rateLimit(dryRun: true)` on cli/cli#15111, 2026-12-06), so opening or reading ahead a PR cost 3 points (item, threads, checks) where it cost 28, and costs 2 (item with its threads, checks) since the threads came in the item's query. Enter on the Checks tab paints the job's name and state at once from the checks, and asks for that one job's steps over REST, `repos/<repo>/actions/jobs/<id>` (`Forge::job_run`, one request against the separate REST budget), which also gives each step's whole-second start and end that the log's split needs. A finished job's steps never change (a re-run is a job of its own id), so they're kept on disk by job id beside its log and read from there on the next open, with no call. A finished Actions job's log comes from `repos/<repo>/actions/jobs/<id>/logs`; GitHub answers 404 (`BlobNotFound`) while the job runs (probed 2026-12-06 on a running rust-lang/rust job), so a running job shows its steps only. When the open job finishes, by its own answer or the checks', its log is fetched once, and its steps once more as they ended, unless an ask for them is on its way. A log that comes before the steps as they ended is split against the steps it has, and the view goes to the failed step's last error once those steps come. A log that fails to load (GitHub may not have it just after the job ends) is asked for again by the screen's wake, 10 s apart, three times at most, so one that isn't there at all stops. Steps that are behind the checks, still running when the checks say the job ended (an answer read just before it did, or REST lagging GraphQL) or failing to load for a finished job (a fork's job answers 404, a token without Actions read 403), are asked for again the same way, alone, never by the poll; after the third, the job's whole log shows under one "Log" row with why, and `R` asks again. Both retries wait out a rate limit's pause, and a log the rate limit refused starts one.

**Polling the Checks tab** (`pulls::detail::poll`): while a check isn't done and the Checks tab shows, the screen's one wake asks for the checks (1 point) and, while the checks have the open job running, that job's steps, without the loading state, so the page doesn't flash. While a job is open, its steps keep the poll's waits below, but the checks list under it is asked for every 2 min from its last ask (`CHECKS_GAP`; the person's choice, 2026-12-06), since the steps' unchanged answers cost nothing and the list costs a point each; closing the job puts the checks back on the poll's waits. The steps ask sends `If-None-Match` with the last answer's `ETag`. gh takes GitHub's `304 Not Modified` as a failure: exit 1, `gh: HTTP 304` on stderr, the headers on stdout with `-i`, which `Gh::get_tagged` reads as unchanged; the core limit's `X-RateLimit-Remaining` stayed at 4996 across the 304, so an unchanged job costs nothing against the hourly limit (probed 2026-12-06 on a finished hemlock-sandbox job). The first wait is 10 s; each ask that changed nothing (no check's state or times, nor the open job's steps) doubles it, 20, 40, 80, up to 120 s. A change, `R`, opening a job, or coming back to the Checks tab starts it over at 10 s; another tab asks for nothing. Checks that are only queued or waiting (a commit status that's `PENDING` or `EXPECTED` reads as waiting, not running) stop being asked for after 15 min without a change, and checks of any kind after 2 h without `R`, opening a job or coming back to the tab; the tab then says "Stopped checking: … · R checks again". An answer GitHub's rate limit refused (`ForgeError::RateLimited`, from `Gh`'s gate, below) pauses the poll's asks for 60 s, doubling while it keeps refusing, up to 15 min, and the tab says when it checks again; nothing asks sooner, not a change nor `R`'s wake. An ask while the gate holds runs no gh, so this pause only keeps the tab from asking in vain; how long GitHub is left alone is the gate's to say. Any other failure backs off like a failure. By these rules (the counts are the poll tests'), a check stuck queued for an hour costs 10 points in its first 15 min and none after, where it cost 26 points every 10 s, about 9,400 an hour, before; a 15-min run watched with its job open costs about 8 points for the checks every 2 min and at most 90 REST asks for its steps, most of them 304s, and its steps as it ends at most 4 more (the budget test: 12 points with the page and patch, where it cost 57 while the checks came with each ask for the steps). `JobLog::parse` keeps each line's timestamp and marker and the last 20,000 lines; `JobLog::split` deals them to the steps. A step starts at the runner's own opening line: `##[group]Run …`, `Post job cleanup.` for a post step, `Cleaning up orphan processes` for "Complete job". A composite action writes those lines for its inner steps too, so an opening line moves to the next step only if that step had started by the line's second and not yet ended, and never between the runner's `##[start-action …]` and `##[end-action …]` markers, which surround an inner step on current runners. Without an opening line, a line past the current step's last second moves to the step whose window holds it. Skipped and queued steps get no lines, and a step that began before the kept lines says its first lines weren't kept. A finished job's log never changes, so it's kept on disk by job id and read from there on the next open.

**GitHub's rate limit** (`Gh`'s gate): the person's gh token is shared with every other tool, and GitHub warns that asking on while limited may get an integration banned, so a gate in `Gh`, shared by every thread of the process, holds gh runs once a reply says stop. Every `gh api` run asks for the reply's head (`-i`), which `Gh::run` takes off before a caller sees the body: gh prints the status line with `\n`, each header with `\r\n`, then an empty line, so the head ends at the first empty line after the status line, even with no headers between them, and a body with blank CRLF lines or `HTTP/` of its own comes back whole. A reply is the limit when GitHub says so in its words ("rate limit", primary or secondary, or the older "abuse detection mechanism") or with a GraphQL error of type `RATE_LIMITED` (GraphQL's limits answer HTTP 200), or when a failure sends `Retry-After`, is HTTP 429, or is a 403 with `x-ratelimit-remaining: 0`; a 403 with none of these is a permission. GitHub keeps the REST (`core`) and GraphQL budgets apart, so a primary limit, nothing left on the budget the head's `x-ratelimit-resource` names, holds only the runs that budget pays for (`api graphql` and gh's own subcommands pay GraphQL, other `api` runs core) until `x-ratelimit-reset`, an hour from now at most, since a reset further off is a clock out of step with GitHub's. A secondary limit (`Retry-After`, 429, GitHub's words for one) or a limit naming no budget holds every run: for `Retry-After` seconds, 15 min at most, else for 60 s, doubled for each limited reply in a row up to 15 min; an answer the limit didn't refuse, to a run started after the holds on it ended, starts the doubling over. While a hold covers a run, the run spawns no gh, so the request record gets no line for it, and returns `ForgeError::RateLimited` with GitHub's words and "waiting until HH:MM" in local time; `R` waits like anything else. A success with `x-ratelimit-remaining: 0` holds nothing: GitHub keeps two GraphQL counters per token with their own resets (probed 2026-12-06), so one at 0 doesn't mean the next call fails. The list, read-ahead, page opens, the patch prefetch and the Checks poll all go through the gate. It is per process: another HemLock on the same token closes its own gate at its first refused reply.

**HemLock's own spend** (`forge::spend`; the person's choices, 2026-12-06): every HemLock on the machine counts the GraphQL points it spends into one file per UTC hour under the cache folder, `spend/<hour>`, one byte per point. `Gh::run` appends each GraphQL request's price once GitHub has answered it without refusing; a few bytes appended to a file opened for appending land whole whichever process writes, so the hour's spend is the file's length, and no HemLock reads, adds and writes back a number another may be writing, or needs a lock. The price comes from a table by the document's operation name (`github::points`: the full repo listing 3, the full queue 6, the queue's issues 2, every other document 1, as `rateLimit(dryRun: true)` and `x-ratelimit-used` priced them on cli/cli), which the budget tests' meter charges by too; the list documents each have a name of their own (`RepoPrs`, `RepoPrsQuick`, `QueuePrs`, `QueuePrsQuick`, `RepoIssues`, `QueueIssues`). Past 1,000 points in the hour (`SOFT_CAP`), work nobody asked for holds until the hour turns: read-ahead and the patch prefetch don't start, and the Checks tab asks for the checks every 2 min, its longest wait (`Screen::background`, told before each wake). The status line says so as the hold starts. Opening a page, `R`, Enter on a check, posting, merging, a re-run and the diff never wait. Separately, when any reply's head shows under 200 left on either budget (`spend::LOW`, GraphQL or core), the status line warns once for that budget and window (`Forge::running_low`); it reads heads HemLock already asks for, so the warning costs no request.

**What everyday use costs** (the budget tests in `view/app/tests/budget.rs`, which drive the real screens over the fake forge on a simulated clock, charged by `forge::meter`, and fail when spend goes over): scrolling 30 rows with a 3 s rest on each 65 points (the list 3, each row's page 2); back up them within 5 min nothing; opening 5 PRs and visiting every tab and the diff 35 points and 5 REST; a running job watched open for 15 min 12 points and 18 REST; a pending status watched for 30 min 14 points and 1 REST; two panes resting on 10 rows of one repo and watching one job for 5 min 39 points and 11 REST; and past the hour's 1,000 only what the person asks for.

**Send to agent** (for example "Address review comments"):
1. `s` in Detail, or ctrl+s on a list row (plain keys there type the filter), opens the send menu. It lists the actions that apply: "Fix failing check" only with a failure, "Address review comments" only with an unresolved thread; library prompts always. A quick listing hasn't read CI or threads yet, so a row from one offers both.
2. Picking one asks the forge only for what its text uses: the threads for `{{pr.comments}}`, and for `{{pr.failed_log}}` the checks and the first failed Actions job's log, cut from its failing step (`##[group]Run …`) to just past the first `##[error]`, at most 12 KB.
3. Fill the built-in prompt, or the library override, with `{{pr.*}}`.
4. Build the `Origin` (the PR and its head branch plus the viewer's pane), gather candidates in parallel, and `rank` them.
5. The send box shows the target, and Tab cycles through the ranked candidates. Enter delivers.
6. Delivery reads the target's state again, sends a bracketed paste with Enter outside it, records continuity, and confirms where it went. A PR send records and reads continuity under its PR alone (changed 2026-12-06): under the pane's session-and-repo key as well, a send about one PR followed the pane's last send about another PR instead of the agent on its own head branch.

**Diff:**
1. `DiffSource` produces a patch: `git diff --no-color --find-renames` for local sources; for a PR, `Forge::head` then `Forge::diff` (REST `pulls/<n>` with the diff media type, one round trip where `gh pr diff` makes two). GitHub's diff names no commit, so it's paired with the head read before it was asked for: a commit landing in between leaves a diff newer than its head, never an old diff under a new head. A head read after the diff (in the background, once it has painted) catches that case and reads the diff again. So the first paint costs the same two round trips as before. A PR's patch is kept in `~/.cache/hemlock/diff/pr/`, one file per PR, once it parses and as soon as it paints, so a diff closed at once still opens warm; a kept patch that doesn't parse is dropped and fetched. It's kept unconfirmed, and confirmed once the head read after the diff agrees, even when the viewer has closed by then, since that read is already out. Only a confirmed patch whose head still matches GitHub's is current: an unconfirmed one may pair a diff with a head it isn't at (the head read, a push, the diff read, the viewer closed before the read after, and the branch later force-pushed back to that head would pass a head check), so it paints first and the diff is fetched again before anything trusts it. When GitHub's head keeps moving through three patches, the status line says the diff shown may not be current and `r` tries again; that patch stays unconfirmed. A load ends by saying the patch shown is GitHub's current one (`Stage::Current`, by the patch's hash), and nothing follows an error. Until then the status line says "checking for new commits…" and a comment isn't posted ("Not posted yet"); a load that ends without it (the head read after the diff failed, the PR kept moving) says why, and `p` is refused until `r` loads a current diff. Files that fail to load for a diff GitHub has moved past give way to the new diff; when the head read fails too, the error names both. The diff paints from the kept patch when it ends at the head the caller knows (the PR page passes `headRefOid`), or at any head for `hl diff owner/repo#N`, before any call; `Forge::head` runs meanwhile, and kept blobs show at once when every one is on disk, and its answer decides what follows: the kept patch's remaining blobs from GitHub at the same head, or straight to the new patch when the head moved (that head read pairs the new diff, so it costs one round trip), with a message naming the new head, any new base branch, and where comments written on the old head went (a review is kept per head; `hl comments` lists them). `r` always fetches the patch. Every load is a `diff::Load` the screen holds: its job and each answer carry a `LoadRef` to it, so only the screen that asked applies an answer (the viewer hands every answer to every screen), and the loader stops before its next call once the screen reloads or closes. `pr::prefetch_pr_patch` fills the cache ahead of an open by the same rules, with a small PR's blobs too (see **Patch prefetch**).
2. `patch.rs` parses it into a `Diff`, and `layout.rs` lays it out as rows.
3. `blobs.rs` loads the full old and new contents in one batch: `git cat-file --batch` locally; for a PR, the blob ids from the patch's `index` lines, 50 aliased `object(expression:)` lookups per GraphQL call, the calls at once. Binary, truncated and over-2-MB blobs aren't kept, as locally. Unchanged runs between hunks fold, labelled with the enclosing function from the parse tree, and expand from the contents already loaded. A local diff paints once, with its contents. A PR's diff paints from the patch first, its folds shown but not yet openable ("loading files…" in the status line); the contents arrive as a second stage of the same load, and the cursor, scroll, selection and an open comment box stay put. A fold opened before then opens when they land. A PR's blobs are kept by full blob id (GraphQL `oid`) in `~/.cache/hemlock/diff/blobs/<owner>--<name>/`, found by the patch's abbreviated ids, so a warm open asks GitHub only for blobs it hasn't seen. An abbreviated id could also start another kept blob's id, so a kept blob is used only if it holds every line the patch shows of that side at its line numbers; one that doesn't is fetched. A blob never changes, so a kept one is never checked again; its file holds its length and FNV-1a hash, and one that doesn't match is a miss. A blob is kept as "can't be shown" only when GitHub says it's binary, truncated or over the cap; an answer that says neither is a miss. Such a blob has no lines to check it by, so it's trusted unverified: if the patch's abbreviated id names a blob that isn't kept, but the one kept blob of the repo starting with it can't be shown, that side shows as binary and its folds don't open. The patch's ids are abbreviated to 11 hex digits in the probe above, so this needs a prefix shared within one repo's kept blobs. Keeping each patch's map from abbreviated to full id would rule it out, at the cost of writing the patch file again once its blobs load; it wasn't judged worth that. When the blob call fails, the status line says so and `r` loads them again.
4. `syntax.rs` parses a file's side the first time one of its rows is drawn, so opening a big diff costs only the files on screen. The colours, the fold labels, the scope headers pinned above the code, the outline (`t`, `T`) and the context sent with an ask all come from that one parse, for a PR's blobs as for local ones.
5. Comments load from and save to `~/.local/state/hemlock/comments/<key-hash>.json`.
6. An ask (`@`, ctrl+enter, ⇧⌘A) in a PR's diff carries the PR as its `Origin.pr`, with the head branch from the same GraphQL call as the head commit (`headRefName`). It ranks and continues as a PR send does, and its header says "on branch <head>" instead of the viewer's directory, which may be no checkout of the PR at all.
7. In a PR's diff, ctrl+g in the comment box saves and posts the comment, and `p` in the comments list posts the picked one: a line or selection as a review comment at the head commit (`line`, `start_line`, `side`), a file note with `subject_type=file`, the whole-change note on the conversation. The app posts a comment at most once at a time, by review key and comment id, from whichever screen asks, and records the answer in that review's file when it lands (`post::record`), whether or not the screen that posted it, or any screen of that review, is still open; each open screen of the review takes it in with a save. The URL is kept in `Comment.posted`, and the comments list marks it posted. The app also keeps each posted comment's URL for the run, so a review file that can't be read or written still says the URL and never posts the comment twice. gh has no timeout, so a post with no answer after 60 s is given up on: the app says its outcome is unknown and to check the PR before posting it again, and `p` may then post it again; it never retries by itself, since a second copy of a comment is worse than none.
8. From a local diff of the working tree, the index or the branch (not a patch file, a commit or a range), ctrl+g and `p` post to the open PR from the branch's upstream, as leaf does, but more safely (added 2026-12-07). Before the question, the screen needs the branch (not a detached HEAD), the repo on GitHub (`RepoLoc`), the branch's upstream on a GitHub remote (`git::upstream`: its remote's owner and the branch's name there), and a line comment's lines the same as when it was written, with at least one of them in a hunk of the local diff. GitHub refuses a line outside the hunks, so an end of the range outside them moves in to its nearest line in one (`ask::anchored`), and the question names the lines it posts on; over two hunks GitHub takes the range but shows only the last hunk's lines under it, and the question says so. It then looks the PR up with one REST call (`Job::FindPr`), `GET repos/<base>/pulls?head=<upstream owner>:<upstream branch>&state=open` (no GraphQL points), where `<base>` is the repo PRs belong to (`gh-resolved` base, else `upstream`, else `origin`), so a PR from a fork's branch is found. The question waits for it and names the PR's number and title. On `y` the post job (`post::send`) posts at the head the lookup found. For a line comment or a file note it first reads the PR's diff (REST) and the head again (GraphQL `Head`, 1 point); a head that moved since the lookup refuses the post. A line comment's posted lines must agree with that diff (`ask::agrees`): both ends in its hunks, each of its lines between them the same, by side, number and text, as the local diff shows them, and each changed line of the local diff in its hunks; or it refuses: "those lines aren't the same in o/r#7 on GitHub; push first, or open its diff". A file note's file must be in that diff. leaf posts without these checks, so its comment can land on other code. A note on the whole change needs only the lookup.

**Code tab:** ↑↓ picks the whole change or a file; Enter pushes the PR's Diff screen at it. q and esc pop back to Detail as it was.

**Placement and control:**
1. ⇧⌘G runs `hemlock rex place <block> pulls -- pr`.
2. If the pane runs a HemLock viewer, `place` sends `open pr` over that viewer's control socket (`/tmp/hemlock-<uid>/<block>.sock`, the same whatever the environment). If the pane is at its own shell's prompt, it types `hemlock pr`, or the binary's full path when the `hemlock` on `PATH` is another file (never `hl`, which an alias or Homebrew's log viewer may own). Otherwise it splits right. "At its own shell's prompt" means all of these:
   - Rex names a shell as the foreground, and no shell among its ancestors. A `bash` typed by hand inside zsh gets a split.
   - `ps` shows the shell started with no command or script, only flags that pick a login or interactive shell and its startup files (`-l`, `-i`, `-f`, `--norc`, …). Rex has no field for a pane's command and no prompt marks (OSC 133), and a pane whose command is `bash -c 'read -e …'` or `bash -c 'agent; true'` reports the shell with no ancestors, exactly like a pane's own shell (probed 2026-12-06). Only the arguments tell them apart.
   - Nothing else runs in the shell's process group. A command substitution's child, such as fzf from a key binding, runs in the shell's group. A command typed at the prompt gets a group of its own.
   - The terminal reads keys one at a time (canonical mode off), as a line editor does. A script's `read -p` reads in canonical mode.

   Known limit: a shell builtin that edits a line, such as zsh's `vared` or a function's `read -e`, looks like the prompt. Anything typed at it lands there and runs nothing by itself, but the Enter submits it.
3. ⇧⌘A runs `hemlock rex tell <focused block> ask`. The binary, not the Lua, finds the viewer: it tells the focused pane, else each other pane in that tab until one's control socket answers, and focuses that pane. The viewer opens its ask box on the current line or selection. With no viewer in the tab, the action fails with "open hl diff first", which Rex shows.

## Storage additions

```
~/.cache/hemlock/pulls/<scope>-<state>.json      last listing, shown first
~/.cache/hemlock/pulls/pages/<owner>--<name>--<n>/{detail,threads,checks}.json
                                                 a page's parts, shown first; the
                                                 300 fetched last are kept
~/.cache/hemlock/pulls/logs/<job id>.json        finished Actions jobs' logs (32 MiB of disk at most,
                                                 the oldest written go first)
~/.cache/hemlock/diff/pr/<owner>--<name>--<n>.json   a PR's last fetched patch, its head, and whether a head read after
                                                      the diff confirmed them (64 MiB of disk at most; names in lower case)
~/.cache/hemlock/diff/blobs/<owner>--<name>/<oid>    blob texts by id (256 MiB of disk at most; repo in lower case)
~/.cache/hemlock/diff/{pr,blobs}/.usage               each cache's running size estimate: past its bound, the
                                                      least recently used files go, down to three quarters
~/.cache/hemlock/spend/<hour>                    this UTC hour's GraphQL points, one byte each, every
                                                 HemLock's; a new hour's first point clears the last
~/.local/state/hemlock/comments/<key-hash>.json  diff comments
~/.local/state/hemlock/agent-routes.json         {origin key: {block, at}} for continuity
/tmp/hemlock-<uid>/<block>.sock                  a running viewer's control socket (mode 700 folder)
~/.config/hemlock/config.toml                    [pulls] default_view, order, open, hide;
                                                 [diff] layout; [agents] cli
```

## Phases

All phases ship together in one release (decided 2026-12-05). Each phase is a build milestone: it ends committed on `main` after a check against the real thing, which means a throwaway Rex session for the panes and read-only live `gh` calls against a public repo. Parsers are tested against recorded GraphQL responses. The release happens once, after phase 5 and an end-to-end pass over every feature.

0. **Groundwork** (`upgrade` and `config`, already built, ship in the same release).
   - Move `prompts/paste.rs` to `rex/paste.rs` and add the Rex client methods.
   - Add the `hl` link and argv0 naming, `hl version`, and the bare-`hl` feature menu.
   - Check: install, `hl --help`, an `hl` collision, doctor.
1. **PR list.**
   - Add `git.rs`, the GitHub list query and parser, `section.rs`, the cache, and the List screen.
   - The List screen covers repo and queue views, PRs and issues tabs, open and closed, the type-to-filter, the needs-you sections, the two-line rows, and the config defaults.
   - Enter opens the item on GitHub (Detail comes in phase 3). `y` copies.
   - Add `view/` (app, loop, control socket), `rex place` and ⇧⌘G.
   - Check: the list against `gh pr list` for the same repo; the section of every row in a fixture; placement in a throwaway session.
2. **Agent routing and send to agent** (HemLock's own idea, so it comes before parity).
   - Add `agent/` (gather, rank, continuity, start), `hl agents`, `hl ask` and `hl send`.
   - Add the built-in send prompts with library override, and the "Address review comments" and "Fix failing check" actions on list rows.
   - Check: `rank` table tests for every rule in decision 9; a throwaway session with agents in two repos and two tabs, where the ask reaches the right pane, never a waiting one, and starts one beside you when none is open.
3. **Detail and actions (leaf parity).**
   - Add the Detail screen (Summary, Timeline, Comments, Checks with job logs), every PR and issue action, and reply.
   - Check: read-only views against a public repo; write actions against a sandbox repo.
4. **Diff viewer.**
   - Add `hl diff` with every source, split and inline layouts, changed-word emphasis, folds, the file list, navigation, wrap, sideways scroll, and viewed marks.
   - Add comments and `hl comments --json`, the ask box with `@` and ⇧⌘A, and the PR Code tab.
   - Check: parser tests on real `git diff` output (renames, binary files, new and deleted files, no newline at end of file), and a throwaway-session run of ask from the diff.
5. **Diff extras.**
   - Add tree-sitter colours and structure (sticky scope lines, outline, enclosing function in asks), after measuring the cost of each grammar, and posting comments to GitHub.
   - Built in 5a: colours, structure, `@` and ⇧⌘A asks, and Rex's theme for the tints. Built in 5b: PR diffs, posting comments, the Code tab, the send menu, and asks about a PR.

## Open questions

- **Sandbox repo.** Write actions (merge, approve, close, post comment) need a sandbox GitHub repo for checks in phase 3. Which repo?
- **Ask box speed.** Gathering candidates takes about two Rex calls per pane. Measure on a real session in phase 2, and cache the candidates while the ask box is open if the delay shows.
