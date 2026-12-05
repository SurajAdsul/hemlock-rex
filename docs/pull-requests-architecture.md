# Pull requests, issues and diff review: architecture sketch

The decisions this implements are in `docs/pull-requests.md`, and the command shape (`hl pr`, `hl diff`, `hl agents`, …) is in the CLI section of `DESIGN.md`. This file covers how the code is organised: modules, core types, data flow, and the order to build it in.

## Facts this rests on (checked 2026-12-05)

- **One GraphQL call fills the list.** `gh api graphql` with one query returns, per PR: draft, updated, head and base branch, additions and deletions, author, `mergeable`, `mergeStateStatus`, `reviewDecision`, `viewerLatestReview`, requested reviewers, review threads with `isResolved`, and the last commit's `statusCheckRollup.state`. The same query can include aliased `search` fields such as `review-requested:@me`. Measured on cli/cli with 3 rows: rate-limit cost 1, 1.3 s wall time. So the list needs a cache that is shown first and then refreshed.
- **Rex knows which pane runs an agent.** `program_status` returns `records`; the one without an `id` is the pane's own, with `app` (for example `claude-code`), `state` (`idle`, `working`, `done`, `blocked`, `error`), `kind` for a blocked one (`permission`, `question`, `auth`), `msg` and `updated_at`. Child records (with an `id`) are a program's sub-tasks. `process` returns the foreground process's `cwd`. Each call takes about 10 ms. (Probed on Rex 1.0.1 in phase 0.)
- **Rex keeps a status after its program exits** (probed 2026-12-06): a pane whose claude has quit still reports `claude-code idle` while zsh sits at its prompt. A status counts only while its `owner` (pid and name) is the pane's foreground process; otherwise a paste and Enter would run the prompt in the shell, or land in an editor the agent opened. The owner is the foreground job's leader when the report arrived, not the reporter (probed 2026-12-06): under `sh -c 'claude; exec $SHELL'` it is the wrapper's shell, which keeps its pid after claude quits, so a shell owner counts only while `pgrep -g` finds another process in its job. A child the agent runs without handing it the terminal (a tool's `cargo`) doesn't change the foreground (probed 2026-12-06). A send reads the pane again right before the paste and right before the Enter. Known limit: a few milliseconds pass between that read and the write, and closing the gap needs a check-and-write in Rex.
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
      review.rs      a PR's patch and head commit, blobs by id, posting review comments
      parse.rs       JSON into forge types; all validation happens here
  view/              the viewer app (shape B)
    app.rs           screen stack, effect runner, background jobs over a channel
    term.rs          terminal setup, event loop (keys, resize, job results, control requests)
    control.rs       control socket server: open <args>, ask
    widgets.rs       sectioned list, status bar, text input, tabs
  pulls/
    mod.rs           FEATURE row, `hl pr` command
    section.rs       pure: PrRow into Section (decision 3)
    cache.rs         last listing per scope, shown first and then refreshed
    list.rs          List screen (repo and queue views, PRs and issues, open and closed)
    detail.rs        Detail screen: Summary, Timeline, Comments, Code, Checks
    send.rs          built-in send-to-agent prompts, library override (decision 10), the
                     PR context they fill in (threads, the failing step's log)
    sendmenu.rs      send menu screen: the actions that apply; picking opens the send box
  diff/
    mod.rs           FEATURE row, `hl diff` and `hl comments`
    source.rs        DiffSource into a unified patch (git or forge)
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
    fn detail(&self, item: &ItemRef) -> Result<Detail>;
    fn threads(&self, pr: &ItemRef) -> Result<Vec<Thread>>;        // unresolved first, file:line
    fn checks(&self, pr: &ItemRef) -> Result<Vec<CheckRun>>;
    fn job_log(&self, pr: &ItemRef, job: u64) -> Result<String>;
    fn patch(&self, pr: &ItemRef) -> Result<PrPatch>;               // unified diff + head sha
    fn blobs(&self, repo: &RepoId, ids: &[&str], max_bytes: u64) -> Result<Vec<Option<String>>>;
    fn act(&self, item: &ItemRef, action: Action) -> Result<()>;
    fn post_comment(&self, pr: &ItemRef, at: &Anchor, body: &str) -> Result<String>;  // url
}
pub struct PrPatch { diff: String, head: String, branch: String }   // gh pr diff, and headRefOid and headRefName, asked at once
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

**Send to agent** (for example "Address review comments"):
1. `s` in Detail, or ctrl+s on a list row (plain keys there type the filter), opens the send menu. It lists the actions that apply: "Fix failing check" only with a failure, "Address review comments" only with an unresolved thread; library prompts always. A quick listing hasn't read CI or threads yet, so a row from one offers both.
2. Picking one asks the forge only for what its text uses: the threads for `{{pr.comments}}`, and for `{{pr.failed_log}}` the checks and the first failed Actions job's log, cut from its failing step (`##[group]Run …`) to just past the first `##[error]`, at most 12 KB.
3. Fill the built-in prompt, or the library override, with `{{pr.*}}`.
4. Build the `Origin` (the PR and its head branch plus the viewer's pane), gather candidates in parallel, and `rank` them.
5. The send box shows the target, and Tab cycles through the ranked candidates. Enter delivers.
6. Delivery reads the target's state again, sends a bracketed paste with Enter outside it, records continuity, and confirms where it went. A PR send records and reads continuity under its PR alone (changed 2026-12-06): under the pane's session-and-repo key as well, a send about one PR followed the pane's last send about another PR instead of the agent on its own head branch.

**Diff:**
1. `DiffSource` produces a patch: `git diff --no-color --find-renames` for local sources, `Forge::patch` for a PR (`gh pr diff` and the head commit, asked at once).
2. `patch.rs` parses it into a `Diff`, and `layout.rs` lays it out as rows.
3. `blobs.rs` loads the full old and new contents in one batch: `git cat-file --batch` locally; for a PR, the blob ids from the patch's `index` lines, 50 aliased `object(expression:)` lookups per GraphQL call, the calls at once. Binary, truncated and over-2-MB blobs aren't kept, as locally. Unchanged runs between hunks fold, labelled with the enclosing function from the parse tree, and expand from the contents already loaded.
4. `syntax.rs` parses a file's side the first time one of its rows is drawn, so opening a big diff costs only the files on screen. The colours, the fold labels, the scope headers pinned above the code, the outline (`t`, `T`) and the context sent with an ask all come from that one parse, for a PR's blobs as for local ones.
5. Comments load from and save to `~/.local/state/hemlock/comments/<key-hash>.json`.
6. An ask (`@`, ctrl+enter, ⇧⌘A) in a PR's diff carries the PR as its `Origin.pr`, with the head branch from the same GraphQL call as the head commit (`headRefName`). It ranks and continues as a PR send does, and its header says "on branch <head>" instead of the viewer's directory, which may be no checkout of the PR at all.
7. In a PR's diff, ctrl+g in the comment box saves and posts the comment, and `p` in the comments list posts the picked one: a line or selection as a review comment at the head commit (`line`, `start_line`, `side`), a file note with `subject_type=file`, the whole-change note on the conversation. The URL is kept in `Comment.posted`, and the comments list marks it posted.

**Code tab:** ↑↓ picks the whole change or a file; Enter pushes the PR's Diff screen at it. q and esc pop back to Detail as it was.

**Placement and control:**
1. ⇧⌘G runs `hemlock rex place <block> pulls -- pr`.
2. If the pane runs a HemLock viewer, `place` sends `open pr` over that viewer's control socket (`/tmp/hemlock-<uid>/<block>.sock`, the same whatever the environment). If the pane is at its own shell's prompt (a shell no other shell started, reading keys with canonical mode off), it types `hemlock pr`, or the binary's full path when the `hemlock` on `PATH` is another file (never `hl`, which an alias or Homebrew's log viewer may own). If the pane is busy, it splits right. A script's `read -e`, and a raw-mode child it runs (fzf, an agent under a wrapper), read keys just as a prompt does; what tells them apart is the shell among the ancestors (probed 2026-12-06). So a `bash` typed by hand inside zsh also gets a split, which is the safe side.
3. ⇧⌘A runs `hemlock rex tell <focused block> ask`. The binary, not the Lua, finds the viewer: it tells the focused pane, else each other pane in that tab until one's control socket answers, and focuses that pane. The viewer opens its ask box on the current line or selection. With no viewer in the tab, the action fails with "open hl diff first", which Rex shows.

## Storage additions

```
~/.cache/hemlock/pulls/<scope>-<state>.json      last listing, shown first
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
