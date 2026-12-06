# HemLock — architecture sketch

HemLock is a suite of Rex features shipped as one Rust binary. You install it once with curl, brew or cargo, run `hemlock rex install` once, and every feature is available in Rex. The first feature is **prompts**: a popup prompt library that pastes into the Rex pane you were in.

Status: sketch, not yet built. Changes accepted during implementation are recorded at the bottom with who accepted them.

## Facts this rests on (probed on Rex 1.0.1, API rev 31)

| Need | Rex primitive | Verified |
|---|---|---|
| Popup | `session.new_layer{bounds, focus, layout={block={flavor="com.superlogical.terminal.shell", label, options={shell="none", command=[…]}}}}` | yes |
| Popup closes itself | a floating block closes when its process exits | yes, probed |
| "Where the cursor was" | `ctx.block_id`, `ctx.session_id` in a `rex.action` run handler | yes (leaf uses them) |
| Remote session detection | `ctx.server ~= nil` | yes (leaf) |
| Program in target pane | terminal block method `process` → `foreground.argv0` (e.g. `claude`) | yes |
| Target cwd | terminal block method `pwd` | listed, not yet called |
| Bracketed paste state | terminal block method `modes` → `bracketed_paste` (2004) `set` | yes |
| Paste | terminal block method `write{data}`; raw ESC bytes arrive intact | yes, probed |
| Refocus | `session.focus_block` | listed |
| Install pattern | managed block in `~/.config/rex/init.lua` that `dofile`s a plugin dir | yes (leaf) |
| `⌘'` free | `rex keymap` | yes |

## Shape chosen: one crate, a static feature table

Two shapes were compared:

- **A. Cargo workspace:** `hemlock-core`, `hemlock-prompts`, `hemlock-cli`, with a `trait Feature` behind dynamic dispatch. Each crate must be published to crates.io for `cargo install` to work. The trait adds indirection, but every feature is compiled into the same binary anyway.
- **B. One crate:** one module per feature and a `const FEATURES: &[Feature]` table. *Chosen.* Adding a feature means one module, one table row and one clap variant. There is one crate to publish and one binary for `dist` to build.

If a feature grows heavy dependencies later, it can move into a workspace crate without changing the table's shape.

## Layout

```
hemlock/
  Cargo.toml                 bin = "hemlock"; [package.metadata.dist] or dist-workspace.toml
  lua/
    init.lua                 loader: setup(opts) → plan → per-feature setup
    prompts.lua              prompts actions + bindings
  src/
    main.rs                  clap root; dispatch only
    features.rs              FEATURES table
    config.rs                ~/.config/hemlock/config.toml → Config (parsed once, at the boundary)
    rex/
      ids.rs                 SessionId, BlockId, WindowId newtypes
      client.rs              typed calls; shells out to `rex api call` (socket protocol is undocumented)
      client/panes.rs        sessions, blocks, processes, program status, splits, session view
      install.rs             write plugin dir, splice managed block, `rex config reload`
      paste.rs               encode(text, PasteMode) → bytes; deliver to Target (shared with agent)
    prompts/
      mod.rs                 clap subcommands → functions below
      model.rs               Prompt, PromptId, App
      store.rs               load/save markdown+frontmatter; state.json usage
      template.rs            parse body → Template; render(Template, &Bindings)
      vars.rs                resolve builtins against a Target
      picker/
        state.rs             Screen state machine + reducer (pure)
        view.rs              ratatui rendering
        run.rs               event loop: terminal events → reducer → effects
```

## Core types

```rust
// rex/ids.rs — parsed from argv at the boundary, opaque inside
pub struct SessionId(String);   // "session:<uuid>"
pub struct BlockId(String);     // "block:<uuid>"

// features.rs
pub struct Feature {
    pub id: &'static str,                       // "prompts" — also the Lua module and action prefix
    pub title: &'static str,
    pub lua: &'static str,                      // include_str!("../lua/prompts.lua")
    pub actions: &'static [ActionSpec],
}
pub struct ActionSpec {
    pub name: &'static str,                     // "open" → Rex action "hemlock_prompts_open"
    pub default_key: Option<&'static str>,      // Some("cmd+'")
}
pub const FEATURES: &[Feature] = &[prompts::FEATURE];

// config.rs — user overrides; absent = defaults from FEATURES
pub struct Config {
    pub features: BTreeMap<String, FeatureConfig>,   // keyed by Feature::id
}
pub struct FeatureConfig {
    pub enabled: bool,                               // default true
    pub keys: BTreeMap<String, Option<String>>,      // action name → key; None unbinds
}

// prompts/model.rs
pub struct PromptId(String);                         // file stem, slug
pub struct Prompt {
    pub id: PromptId,
    pub title: String,
    pub tags: Vec<String>,
    pub apps: Vec<App>,                              // ranking hint, never a filter
    pub submit: bool,                                // press Enter after paste
    pub pinned: Option<u8>,                          // 1..=9 quick slot
    pub body: Template,
}
pub enum App { Claude, Codex, Shell, Other(String) } // from `process.foreground.argv0`

// prompts/template.rs
pub struct Template(Vec<Segment>);
pub enum Segment { Text(String), Var(Var) }
pub enum Var { Builtin(Builtin), User(String) }      // {{cwd}} vs {{focus}}
pub enum Builtin { Cwd, Branch, Clipboard, Date }
pub fn user_vars(t: &Template) -> Vec<&str>;         // fields the fill form asks for, in order, deduped
pub fn render(t: &Template, b: &Bindings) -> String; // total: every Var is bound before this is called

// rex/paste.rs
pub struct Target {
    pub session: SessionId,
    pub block: BlockId,
    pub app: App,
    pub cwd: Option<PathBuf>,
    pub bracketed: bool,
}
pub enum PasteMode { Bracketed, Raw }                // from Target::bracketed
pub fn encode(text: &str, mode: PasteMode, submit: bool) -> Encoded;
pub enum Encoded { Ready(Vec<u8>), NeedsConfirm(Vec<u8>) } // Raw + multi-line → confirm first

// prompts/picker/state.rs
pub enum Screen {
    Browse { query: String, selected: usize },
    Fill   { prompt: PromptId, fields: Vec<(String, String)>, focus: usize, submit: bool },
    Confirm{ bytes: Vec<u8> },                       // raw multi-line warning
}
pub enum Effect { None, OpenEditor(PathBuf), Deliver { bytes: Vec<u8> }, Quit }
pub fn update(screen: Screen, ev: Event, lib: &Library, target: &Target) -> (Screen, Effect);
```

## Runtime flow (prompts)

```
⌘' in pane B
 └ Lua hemlock_prompts_open(ctx)
     ├ ctx.server ~= nil → error "HemLock prompts work in local sessions only (for now)"
     ├ popup already open (block labelled "hemlock:prompts" in session) → close it, return
     └ session.new_layer running: hemlock prompts pick --session S --target B
          └ Rust: parse ids → Target (process, pwd, modes; three calls in parallel)
             → load Library (prompts dir + state.json), rank by Target.app, pins, frecency
             → picker loop (Browse → Fill if user vars → Confirm if raw multi-line)
             → Deliver: write(B, bytes); focus_block(B); bump usage; exit
          └ process exits → Rex closes the layer
```

`hemlock_prompts_paste{name}` takes the same path without the TUI, through `hemlock prompts paste <name> --session S --target B`. A prompt with user variables still needs the form, so `paste` opens the popup straight on its Fill screen.

## Lua plugin

`hemlock rex install` writes `~/.config/rex/plugins/hemlock/{init.lua, prompts.lua}` from `include_str!` and splices this into `init.lua`:

```lua
-- >>> hemlock >>>
-- Managed by `hemlock rex install`; `hemlock rex uninstall` removes it.
dofile("<home>/.config/rex/plugins/hemlock/init.lua").setup({ bin = "<abs path to hemlock>" })
-- <<< hemlock <<<
```

`init.lua` asks the binary for its plan (`hemlock rex plan --json`). The plan lists the enabled features and their resolved keys, so config parsing has a single owner: Rust. Then `init.lua` calls each feature module:

```lua
function M.setup(opts)
  local plan = exec_json(opts.bin, "rex", "plan", "--json")   -- {features=[{id, actions=[{name, key}]}]}
  for _, f in ipairs(plan.features) do
    dofile(DIR .. "/" .. f.id .. ".lua").setup({ bin = opts.bin, actions = f.actions })
  end
end
```

Each feature module registers `rex.action{ name = "hemlock_<feature>_<action>", category = "HemLock", … }` and binds the keys from the plan. If the binary is missing or the plan fails, the plugin logs with `rex.log` and registers nothing. Rex config loading must never break.

Install is idempotent: it replaces an existing managed block, writes files to a temp location and renames them into place, then runs `rex config reload`. Uninstall removes both.

## CLI

Every feature is a top-level command that runs in the current pane, like leaf's (`leaf pr`, `leaf diff`). The Rex palette actions and shortcuts run the same commands, using the placement from `docs/pull-requests.md` decision 6. The short name is `hl` (decided 2026-12-05):

- **`hl` is a link, not a second binary.** Every installer ships only `hemlock`. Homebrew's main repository already has a log viewer named `hl` (pamburus/hl), and a formula that also installed `bin/hl` would fail to link for anyone who has it, `hemlock` included. `hemlock rex install` and `hemlock upgrade` create `hl → hemlock` (a relative link) in the folder where `hemlock` is found on `PATH`. For Homebrew that is `/opt/homebrew/bin`, never the Cellar, so the link survives upgrades. If an `hl` that isn't HemLock's already exists, HemLock leaves it alone, says so, and suggests `alias hl=hemlock`; doctor reports it as the `short-name` check. `hemlock rex uninstall` removes the link only if it points to `hemlock`.
- **Help uses the name you typed.** clap takes the binary name from argv0, so `hl --help` shows `hl`.
- **Bare `hl` opens a feature menu:** PRs and issues, diff, prompts, agents, and later ports, tasks and layouts. Enter runs the selected feature in this pane.
- **In `hl diff`, `@` asks an agent** about the line or selection (ctrl+enter too, where the terminal has the kitty keyboard protocol), sending it fenced with its file, side, lines and source, plus the function or type it sits in. In a PR's diff the ask is about the PR: it goes to the agent on the PR's head branch, names that branch instead of this directory, and continues that PR's agent. ⇧⌘A does the same from any pane in the viewer's tab. `t` and `T` show the file's outline, as a sidebar or an overlay.

```
hl                                        feature menu
hl pr [number | owner/repo#number | url]  PRs and issues: repo view (queue outside a repo); a link opens that PR or issue
hl diff [--staged | --branch | --base <ref> | --range <spec> | --patch <file> | --inline]
        [path | revision | PR url | owner/repo#n | #n]
                                          diff viewer (default: uncommitted changes); comments
                                          post to the PR, or a local diff's to its branch's
                                          open PR when the lines match there (ctrl+g, or p in m)
hl comments [--json]                      saved diff comments, for tools and agents
hl ask --title <name> [--question <text>] ask the agent pane about text on stdin (routing: pull-requests.md decision 9)
hl send [--title <name>] [--yes] [file | -]  send text or output to the agent pane (roadmap item 2)
hl agents [--list [--json] | --set <cli> | --unset | --candidates [--json]]
                                          choose the agent CLI that receives sends; --candidates shows the ranking
hl prompts                                prompt picker in this pane; the chosen prompt is typed at its prompt
hl prompts list [--json] | new | edit <id> | rm <id> | dir
hl rex install | uninstall | plan --json | doctor
hl config [path | check | keys] [--json]
hl upgrade [--check | --dry-run]
hl version

# Internal, run by the Lua plugin, hidden from help:
hemlock prompts pick  --session S --target B
hemlock prompts paste <id> --session S --target B
hemlock rex place <block> <label> [--session S] -- <args>   open a viewer for a pane (decision 6)
hemlock rex tell <block> ask [--session S]                   ⇧⌘A: the viewer in this pane or tab asks
```

The PR list, diff and comments commands work in any terminal. Commands that send to an agent need Rex; outside Rex they copy the text to the clipboard and say so.

## Storage

```
~/.config/hemlock/config.toml            optional overrides
~/.config/hemlock/prompts/<id>.md        one prompt per file: YAML frontmatter + body
~/.local/state/hemlock/usage.json        {id: {count, last_used}} — kept out of prompt files
```

## Distribution

- `dist init` with `installers = ["shell", "homebrew"]`, a `tap` repo, `publish-jobs = ["homebrew"]`, and macOS and Linux targets.
- `cargo publish`. The crate name `hemlock` must be checked on crates.io and may need to be `hemlock-rex`; the binary name stays `hemlock`.
- The Homebrew caveat and the end of the shell installer both tell users to run `hemlock rex install`.

## Out of v1

Remote sessions (the popup would run on the remote host, where the library doesn't exist), the palette fallback (`rex.ui.pick`), `{{selection}}`, folders, team-shared libraries.

## Open questions

- Is `{{clipboard}}` read through the terminal's `clipboard_read` method or the local system clipboard? Settle this by probing during the build.
- Does `rex api call` per call (~4 per paste) feel instant? Measure it; switch to the socket only if it's slow.

## Accepted deviations

Accepted 2026-12-05 by Claude (parent review of the scaffold, branch `scaffold`):

1. The managed block passes `dir` as well as `bin` to `setup()`; a `dofile`d file can't find its own directory.
2. `hemlock_prompts_paste` runs the binary detached; when a prompt needs the form or a confirmation, Rust opens the popup itself, so the popup label and bounds live in both `lua/prompts.lua` and `src/prompts/picker/mod.rs`.
3. Extra files: `src/paths.rs` (env-derived paths, `HEMLOCK_HOME`, PATH lookup, atomic writes), `src/prompts/rank.rs`, `scripts/` (install check, e2e).
4. `HEMLOCK_HOME`, when set, holds `config.toml`, `prompts/` and `state/usage.json`; otherwise XDG paths.
5. Picker: `update` takes a `Context { lib, target, builtins, now }`; paste payloads are `String` (Rex `write` takes a JSON string); `Confirm`/`Deliver` carry the `PromptId` for usage; `Effect` gained `NewPrompt`, `OpenEditor` takes a `PromptId`.
6. No `LayerId` newtype (unused).
7. config.toml: an empty string unbinds a key; a key for an unknown action is an error; an unknown feature is skipped.
8. `encode` strips `ESC[201~` from prompt text so a prompt can't end the bracketed paste early.
9. Digits 1–9 paste pins only while the search box is empty.
10. `rex.log` is a no-op during config load, so a failed plan is silent. A visible "HemLock: setup problem" action would contradict "register nothing"; `hemlock rex doctor` surfaces it instead.

Open questions settled: `{{clipboard}}` reads the system clipboard (`pbpaste`; wl-paste/xclip/xsel on Linux) because Rex's `clipboard_read` only sees OSC 52 copies. One `rex api call` is ~10 ms; a full `prompts paste` is 0.05–0.07 s, so no socket client is needed.

Accepted 2026-12-05 by Claude (parent review of 0.1.1):

11. A failed paste copies the plain text to the clipboard (`vars.rs` owns the clipboard tools in both directions) and keeps the popup open on a `Failed` screen until a key is pressed. The direct `prompts paste` path copies first, then opens a popup running the hidden `hemlock prompts undelivered <file>`, where the file is a 0600 temp file, so the prompt text stays out of the process list.
12. Picker library edits are one effect, `Effect::Change(Edit | New | Delete | SetPin | Duplicate)`, each followed by the existing reload. A failed change shows a `Notice` instead of ending the picker.
13. Keys: `^D` delete (asks first), `^P` pin to the lowest free slot or unpin, `^Y` duplicate to `<id>-copy` and open the editor, PageUp/PageDown, Home/End, `^U` clear, `^W` delete word.
14. Search covers the body as plain words, not fuzzy (fuzzy matching over a whole body matched almost anything); any title, id or tag match outranks a body-only match.
15. Known test gap: the form popup that `prompts paste` opens doesn't inherit `HEMLOCK_HOME`, so in e2e it points at the default library location (the test only presses Esc there). No effect for users.

