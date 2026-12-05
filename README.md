# HemLock

HemLock adds features to the [Rex](https://www.superlogical.com/rex) terminal. Every feature ships in one binary, `hemlock`, and one Rex plugin.

The first feature is **prompts**. Press ⌘' in a Rex pane to open your prompt library in a floating window. Pick a prompt, fill in its variables, and HemLock pastes it into the pane you were in.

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

It also links the short name `hl` to `hemlock`, in the folder where `PATH` finds `hemlock` (for Homebrew, `/opt/homebrew/bin`). If another program already owns `hl`, such as Homebrew's log viewer, HemLock leaves it alone and suggests `alias hl=hemlock`. Run `hl` on its own for a menu of HemLock's features.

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

Every frontmatter field is optional. The title defaults to the id.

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

`~/.config/hemlock/config.toml` is optional:

```toml
[features.prompts]
enabled = true
keys = { open = "cmd+shift+p", paste = "" }   # "" removes a key
```

Run `hemlock rex plan` to see the features and keys that Rex will load. After you change this file, reload Rex's config with `rex config reload`.

```sh
hemlock config              # where each file is, and whether it exists (same as `hemlock config path`)
hemlock config check        # parse config.toml; exits with 1 on an error
hemlock config keys         # each action, its key, and whether Rex binds the key to it
```

Each takes `--json`. `hemlock config keys` asks the running Rex for its keymap. If Rex doesn't answer, it lists the configured keys only.

## When something doesn't work

Rex loads its config without showing errors, so a broken HemLock setup does nothing: ⌘' has no effect and the HemLock actions are missing. To find out why, run:

```sh
hemlock rex doctor          # add --json for a machine-readable report
```

Doctor checks the managed block in `init.lua`, the `hemlock` binary it runs, the plugin files, the Rex server, `config.toml`, the actions and keys Rex registered, the control-socket folder, and your prompt files. It prints one line per check. Under each problem it prints the command that fixes it, often `hemlock rex install` or `rex config reload`. It exits with status 1 if a check fails, and it changes no files.

## Where files live

| Path | Contents |
|---|---|
| `~/.config/hemlock/config.toml` | Optional settings |
| `~/.config/hemlock/prompts/<id>.md` | One file per prompt |
| `~/.local/state/hemlock/usage.json` | How often and when you used each prompt |
| `/tmp/hemlock-<uid>/<block>.sock` | A running viewer's control socket |

`hemlock config path` prints these paths, and Rex's `init.lua` and plugin folder. `$XDG_CONFIG_HOME` and `$XDG_STATE_HOME` move these. `$HEMLOCK_HOME` puts all of them in one directory, which the tests use. Nothing moves the sockets: a Rex action runs with launchd's environment, not your shell's, and still has to find them. HemLock refuses the socket folder unless it's yours with mode 700.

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
sh scripts/check-rex-install.sh     # install into a throwaway Rex config, run `rex config check`, and break it for doctor
python3 scripts/e2e-picker.py       # drive the picker, bare hl and hl prompts in a throwaway Rex session
sh scripts/check-upgrade.sh         # hemlock upgrade against fake installs, with fake curl, brew and cargo
```

None of these scripts touches your Rex config, prompt library or installed binary.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.
