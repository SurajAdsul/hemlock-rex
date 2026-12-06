# Design preview (for HemLock developers)

`hemlock dev preview` draws the real PR list, PR page and diff from a snapshot, with no network calls, so you can try designs in your own Rex pane with your own font and theme. It's a hidden command: `hemlock --help` doesn't list it.

Every visual choice the three screens make that you might want to vary lives in one struct, `Design` in `src/view/design.rs`. The drawing code reads it, so what the preview shows is what the viewer ships. The viewer ships with the preset named by `SHIPPED` in that file; change that one line to ship another.

## Try it

Run it from a build, with no install:

```sh
cargo build --release
target/release/hemlock dev preview            # starts on the list
target/release/hemlock dev preview page --preset exceptions
```

Every key does what it does in the real screen: digits type into the list's filter, Tab and 1-5 pick the page's tabs, and so on. The preview's own keys follow Ctrl+X, which no screen uses:

| Keys | Action |
|---|---|
| Ctrl+X, then 1 2 3 4 | Pick a preset: current, minimal, dense, exceptions |
| Ctrl+X, then Tab or Shift+Tab | Go to the list, the PR page or its diff |
| Esc, or any other key | Leave the preview's keys; any other key also goes to the screen |

After Ctrl+X, the preview's keys stay on, so Ctrl+X 1 2 3 4 shows each preset in turn. The line under the screen lists them while they're on. Otherwise it names the preset, `ui.toml` and the snapshot.

The preview is read only. Merge, approve and the other actions, and posting diff comments, are refused. Sending to an agent (`s` on the page, Ctrl+S on the list, `@` in the diff) says "Sending is off in the preview". Opening a link in the browser and copying still work.

## Tune a preset with ui.toml

`ui.toml` sits in HemLock's config dir (`~/.config/hemlock/ui.toml`, or `$HEMLOCK_HOME/ui.toml`). Its keys override the preset you picked, and the preview redraws within about 200 ms of a save. A file that doesn't parse, or names a key or value the design doesn't have, shows its error in the preview's line and the last good look stays up.

Start from a preset:

```sh
target/release/hemlock dev preview --print-config minimal > ~/.config/hemlock/ui.toml
```

The file names the preset (`preset = "minimal"`) and lists every key, commented out at that preset's value, with the values it takes. Uncomment a line to change it. A `preset` line in the file picks the base when the file is saved; keys 1-4 pick it afterwards, and the file's other keys still apply.

Only the preview reads `ui.toml`. The viewer itself always draws with `SHIPPED`.

## Preview your own repo

```sh
target/release/hemlock dev preview --record owner/repo
```

`--record` reads, through `gh`, the repo's open PRs and issues, then the first PR's page, threads, checks, diff and file contents, and the steps of five of its Actions jobs, failed ones first (one REST call each; opening another job says the snapshot has no steps for it). It writes nothing to GitHub. The snapshot goes to `<cache dir>/preview/<owner>--<repo>.json` (for example `~/.cache/hemlock/preview/`), in a folder only you can read, and the five newest are kept. It can hold a private repo's titles and code, so it never goes in the repo.

Later runs use the snapshot saved last. `--snapshot owner/repo` picks a saved one and `--snapshot bundled` the built-in one: cli/cli#15111's page, threads and checks from the test fixtures, sixteen made-up PRs in every state around it, and a two-file diff.

While it runs, the viewer's own page, patch and comment caches go to a private temp folder (`hemlock-preview-*`), so nothing from a snapshot lands in the real caches. The folder is removed on exit, and on a crash. A preview whose pane is killed can't remove it, so the next preview removes any such folder a day old.
