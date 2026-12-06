# OpenTUI evaluation for HemLock

Researched 2026-12-06 against OpenTUI v0.9.13 (commit `7a04471`) and OpenCode v2.4.5 (commit `0dd5b35`). Bracketed numbers point to the Sources list.

**Summary**

1. OpenTUI is a Zig renderer core with a C ABI, Yoga flexbox layout, and a retained node tree. It has TypeScript bindings for Bun and Node, plus React and Solid reconcilers. Since 0.9.4 (19 Nov 2026) it also ships Rust crates on crates.io. The licence is MIT, but the native library links FFmpeg under LGPL [1][2][5].
2. Because the Rust crates exist, HemLock would not need Bun or a JS process. A TypeScript rewrite would replace about 34k lines of working Rust and add a Bun runtime without gaining any feature.
3. The Rust crate is 2.5 weeks old and pre-1.0. Its C ABI is marked experimental, and 5 of the 13 releases since 0.9.0 broke the API. A crates.io build fails unless the native archive is fetched by hand first [3][4][14].
4. The Diff widget does unified and split layouts with tree-sitter colours, but it lacks HemLock's word-level highlights, comment threads and outline. The Markdown and Table widgets are the real gains.
5. On the Rust path, Rex still sees the process as `hemlock`. The risks for Rex are extra terminal probes at startup, a host that refuses a piped stdin, and different kitty keyboard defaults.

**Verdict: don't adopt now, not even for one part.** Re-check when the conditions in section 7 hold.

## 1. What OpenTUI is

- **Language and runtime.** The README says it "is written in Zig, with a C API", and that you write Rust, TypeScript, React or Solid [1]. `@opentui/core` is described as "a TypeScript library on a native Zig core" [6]. It needs Bun 1.3.14 or later, or Node 26.4 or later with `--experimental-ffi` [7].
- **Architecture.** The native library "keeps a retained scene of nodes, lays it out with Yoga, paints cells, and encodes terminal output" [8]. The React and Solid packages are reconcilers on top of Core [6]. The Rust crate `opentui` provides the framework (event loop, focus, timers, widgets, a headless test harness). `opentui-sys` holds the raw FFI bindings [2][8].
- **Components.** The Rust crate has View, Text, Input, Textarea, Select, TabSelect, Slider, ScrollBox, Table, TextTable, Code, LineNumbers, Diff, Markdown, TerminalView (a pty), ImageView, VideoView, FrameBuffer and Custom [8]. Core's TypeScript renderables include Box, Text, ScrollBox, Code, Diff, Markdown, TextTable, EmbeddedTerminal and Image [9].
- **Terminal features.**
  - Colours can be RGB, an indexed palette slot, or the terminal default. `Theme::terminal()` uses only the 16-colour palette and the default colours [10].
  - The default kitty keyboard flags are DISAMBIGUATE and ALTERNATE_KEYS, and both can be changed [11].
  - The host enables the alternate screen and mouse tracking by default [11].
  - Bracketed paste is always turned on [12].
  - At startup it queries OSC 10/11, XTVERSION, DA1, XTGETTCAP, kitty graphics, OSC 66 width and OSC 7501 [12].
  - It can show images (kitty graphics and sixel) and play video [12][1].
- **Maturity.**
  - Created July 2025; 40 releases from v0.5.6 (20 Aug 2026) to v0.9.13 (3 Dec 2026), often several a week [13].
  - 0.9.0, 0.9.1, 0.9.4, 0.9.6 and 0.9.8 list "Breaking changes"; 0.9.4 renamed the crate, renamed back after 0.9.5 [14]. The C ABI is "experimental" [15].
  - macOS arm64 has a release archive and a Rust target, and Core's tests run on it. The Rust tests run on "macOS", architecture unstated [3][7][16].

## 2. How OpenCode uses it

- The shipping TUI is TypeScript and Solid. `packages/tui` depends on `@opentui/core`, `@opentui/solid` and `@opentui/keymap`, pinned to 0.9.13 [17]. Its `.tsx` files use `<box>` 619 times, `<text>` 577 times and `<scrollbox>` 34 times, with a few `<markdown>`, `<code>`, `<diff>`, `<textarea>` and `<line_number>` elements (counted with grep).
- The binary is built with `Bun.build({ compile: …, bytecode: true, minify: true })` per target, with `--smol` in `execArgv` [18]. The npm `bin` is a Node shim that spawns the platform binary [18].
- The v2.4.5 `opencode-darwin-arm64.zip` is 117 MB. That bundles far more than OpenTUI [19].
- OpenCode publishes no startup time. **Unconfirmed.**
- OpenCode is also building `cli-rs`, a Rust client on the `opentui` crate. Its README says it "does not ship yet" [20]. It pins `opentui = "=0.9.13"` and uses a Bun script to download and sha256-check the native archive before every cargo build [20][21]. So no shipping product uses the Rust crates yet.

## 3. Can HemLock use it?

**Yes, from Rust, without JS.** The `opentui` crate links the Zig library into the process [2][8]. A Bun-compiled TypeScript HemLock is possible, but it would be a full rewrite. It would also need a Bun toolchain in CI. A binary named `hemlock` would still pass `is_hemlock` (`src/rex/place.rs:103`), but startup cost and size are **unconfirmed**.

The costs on the Rust path:

- **Build.**
  - The crates "link the native library, but they do not build it". `opentui-sys`'s `build.rs` panics when `OPENTUI_LIB_DIR` is unset outside an OpenTUI checkout [3][4]. As a result, `cargo install hemlock-rex` would fail for users.
  - cargo-dist CI would need a step that fetches and verifies the archive, as OpenCode's script does [21]. Whether cargo-dist supports such a step is **unconfirmed**.
  - Every OpenTUI upgrade must move the crate and the archive together. A header hash check enforces this [4].
- **Licence.** The library "statically includes a decode-only FFmpeg build, licensed under LGPL-2.1-or-later, even if your app never plays video". Static linking obliges HemLock to ship those notices plus relinking instructions [5][3]. Dropping FFmpeg means building the library yourself with Zig (`-Dvideo=false`) [5].
- **Size.** The darwin-arm64 `libopentui.dylib` is 6.9 MB and `libopentui.a` is 36 MB [28]; today's `target/release/hemlock` is 18.2 MiB. Static linking also pulls in AppKit, CoreAudio and VideoToolbox [4]. Growth of several MB is likely but **unconfirmed** (nothing was built).
- **Toolchain.** The `tree-sitter` feature needs Rust 1.90 and tree-sitter 0.27; HemLock is on 1.88 and 0.26 [3][22].
- **Programming model.** The widget tree is retained and built from `Rc`/`RefCell` [8]. HemLock is immediate-mode ratatui with pure `Screen` state and `Effect`s (`src/view/app.rs`). Every screen would be rewritten, not ported.

## 4. Would it make future features faster?

OpenTUI provides several things HemLock builds by hand today:

- **Markdown.** HemLock has its own renderer on pulldown-cmark (`src/view/markdown.rs`, 1,171 lines). OpenTUI has a native Markdown engine with tables, concealment and highlighted code blocks [23].
- **Layout and editing.** OpenTUI has flexbox, ScrollBox, TextTable, and Textarea/Input with selection and undo [8]; HemLock uses ratatui `Layout` and hand-rolled fields.

Some things HemLock needs are missing from OpenTUI:

- **Diff features.** HemLock has word-level changed-word tints (`src/diff/words.rs`, theme `WORD_TINT`), comment threads (`comments.rs`), an outline and folds (`screen.rs`), and tints blended from Rex's theme (`theme.rs`). OpenTUI's `Diff` takes a unified patch string and offers a layout choice, line numbers, a gutter, colours and tree-sitter highlighting [22]. It has no intra-line word diff (its only "word" option is wrap mode) and no line annotations.
- **Grammars.** HemLock compiles in 16 grammars. OpenTUI bundles 7 and lets you add more with `syntax::register` [3][22].
- **Fuzzy matching.** HemLock uses nucleo for the prompt picker. OpenTUI's Select does no fuzzy matching: `src/widget/select.rs` contains no filter, search or fuzzy code.

The features HemLock adds most often are new screens built from lists, text and markdown. Those would get somewhat faster to build. The diff viewer, which holds most of the complexity, would not.

## 5. Feature fit

| HemLock feature | What it uses now | OpenTUI equivalent | Fit |
|---|---|---|---|
| Prompt picker popup (⌘') | `prompts/picker`, nucleo fuzzy matching, variable form | Select, Input, Textarea, ScrollBox | Good, but no fuzzy matcher. The popup's startup is a risk (section 6) |
| PR/issue list (`hl pr`) | `pulls/list.rs`, tabs, filter, columns | TabSelect, TextTable/Table, Input | Good. Modest gain |
| PR detail with markdown | `pulls/detail`, `view/markdown.rs` | Markdown (tables, code blocks), ScrollBox | Best fit. Would replace the hand-built renderer |
| Diff viewer, split/inline, syntax colours | `diff/render.rs`, `layout.rs`, `syntax.rs` (16 grammars) | Diff (unified/split), Code, LineNumbers | Partial. No word-level highlights. Grammars must be registered |
| Diff comments and outline | `diff/comments.rs`, `screen.rs` | None. Would need Custom widgets or extmarks | Poor |
| Agent send box (`hl send`, `hl ask`) | `agent/sendbox.rs`, crossterm with `use-dev-tty` | Textarea | Blocked as is: the host needs stdin to be a tty, so `git diff \| hl send` fails [25] |
| Agent chooser (`hl agents`) | ratatui list | Select | Good. Trivial either way |
| Bare `hl` menu | `menu.rs` | Select | Good. Trivial either way |
| `doctor` / config CLI output | Plain stdout | Not applicable (OpenTUI is for interactive screens) | None needed |

## 6. Rex impact

- **Process name.** On the Rust path the process stays `hemlock`, with the `hl` link and `argv0` unchanged. Agent detection, `is_hemlock` and the end-to-end tests are unaffected. A Bun-compiled binary takes its output file name. Running it through `bun run` would show up as `bun` and break `is_hemlock`.
- **Startup.**
  - `App::new` waits up to 250 ms for the terminal's colours unless the app sets a single theme with `with_theme` and leaves `palette_size` at 0 [26].
  - Host setup sends many probes, including OSC 66 width probes drawn on row 2 [12]. The first frame does not wait for their replies (a test asserts this) [27].
  - How Rex answers XTGETTCAP, kitty graphics, OSC 66 and OSC 7501 queries is **unconfirmed**. Popup first paint must be measured in Rex against today's numbers before any switch.
- **Colours.** `Theme::terminal()` uses the 16-colour palette and default colours, which matches HemLock's approach. Indexed colours stay palette slots on the wire [10]. HemLock's Rex-derived RGB tints would carry over as RGB colours. OpenTUI's own `DiffColors` and `Theme::dark` hard-code hex colours, so HemLock would have to override them [10][22].
- **Keyboard and input.**
  - HemLock pushes only DISAMBIGUATE (`src/view/app.rs:274`). OpenTUI also adds ALTERNATE_KEYS, but this is configurable [11].
  - Bracketed paste matches HemLock's [12].
  - OpenTUI enables mouse tracking by default, which HemLock doesn't (`AppOptions::default`, [24]). It would need turning off to keep Rex's own selection.
  - Raw mode is the same, so Rex's `input_mode` still reports `canonical: false`.
  - Ctrl+Z suspends by default [24].
- **Unchanged.** The Lua plugin, control socket, `rex place` and `tell` are HemLock code. Control-socket requests would reach the UI thread through `AppProxy` [8].

## 7. Verdict

**Don't adopt, neither as a replacement nor alongside ratatui.** Running two renderers in one binary means two terminal setups, two input parsers and two theme paths, all to gain one widget. The TypeScript route costs a full rewrite plus Bun. The Rust route costs a rewrite of every screen, a hand-fetched native archive that breaks `cargo install`, LGPL obligations, a larger binary, and churn from a pre-1.0 crate with an experimental ABI. In exchange HemLock would get a Markdown widget, flexbox and a Textarea. The diff viewer, HemLock's hardest code, gains nothing.

All of the following would have to be true to change the verdict:

1. The `opentui` crate has gone about three months without breaking changes, or has reached 1.0.
2. A crates.io build works without a manual native archive, or cargo-dist provably handles it, and a release archive without FFmpeg exists.
3. Measured in a Rex popup, first paint is no slower than ratatui's, and piped stdin works.
4. HemLock needs something ratatui lacks and OpenTUI has, such as an embedded terminal (`TerminalView`), images, or rich text editing. A Diff widget with word highlights and line annotations would also count.

If only item 4 holds, prototype that one feature as a separate `opentui` binary before touching the main one.

## Sources

Repository links are pinned to the commits read. The opentui.com docs pages were read from their source in `packages/web/src/content/docs/`; the live pages were not fetched.

1. OpenTUI README, lines 15-21: https://github.com/anomalyco/opentui/blob/7a04471bebac0fb6be29cad2243a88d6d28690e3/README.md
2. Rust workspace README and crate manifests: https://github.com/anomalyco/opentui/tree/7a04471bebac0fb6be29cad2243a88d6d28690e3/packages/rust (`README.md`; `Cargo.toml`, version 0.9.13, rust-version 1.88)
3. Install, link, and ship: https://opentui.com/docs/bindings/rust/install (`bindings/rust/install.mdx`: lines 8-10, no build; 13, Rust 1.88/1.90; 81-92, platforms; 107, bundled grammars; 109-117, static linking; 127-153, FFmpeg/LGPL)
4. `opentui-sys` build script: https://github.com/anomalyco/opentui/blob/7a04471bebac0fb6be29cad2243a88d6d28690e3/packages/rust/crates/opentui-sys/build.rs (lines 92-97, panic without `OPENTUI_LIB_DIR`; 115-126, header hash; 143-164, macOS frameworks)
5. `opentui-sys` README (licences) and `Cargo.toml` line 7 (`license = "MIT AND LGPL-2.1-or-later"`): https://github.com/anomalyco/opentui/tree/7a04471bebac0fb6be29cad2243a88d6d28690e3/packages/rust/crates/opentui-sys
6. `packages/core/package.json` (description, version 0.9.13); `packages/react/package.json`; `packages/solid/package.json`: https://github.com/anomalyco/opentui/tree/7a04471bebac0fb6be29cad2243a88d6d28690e3/packages
7. Runtime and platform support: https://opentui.com/docs/getting-started/runtime-support (`getting-started/runtime-support.mdx`: lines 15-18, runtimes; 56-76, artifacts and tested platforms)
8. `packages/rust/crates/opentui/src/lib.rs`, lines 1-43 (architecture, widget list, layers) and prelude: https://github.com/anomalyco/opentui/blob/7a04471bebac0fb6be29cad2243a88d6d28690e3/packages/rust/crates/opentui/src/lib.rs
9. Core renderables directory: https://github.com/anomalyco/opentui/tree/7a04471bebac0fb6be29cad2243a88d6d28690e3/packages/core/src/renderables
10. `crates/opentui/src/style.rs`, lines 8-30 (colour intents) and `src/theme.rs`, lines 45-66 (`dark`) and 96-119 (`terminal`)
11. `crates/opentui/src/host.rs`, lines 112-159 (`HostOptions`, kitty flags, alternate screen, mouse); `src/native/session.rs`, lines 53-60 and 121-131
12. `packages/native/src/terminal.zig`, lines 387-427 (startup queries), 446-469 (feature enabling), 729-730 (bracketed paste always on); `src/ansi.zig`, lines 321, 349-351, 371, 389-398
13. GitHub releases API and repository metadata, `gh api repos/anomalyco/opentui/releases`, fetched 2026-12-06: https://github.com/anomalyco/opentui/releases
14. Release notes: `packages/web/src/content/docs/releases/0.9.0.md` through `0.9.13.md` ("Breaking changes" headings); `0.9.4.md`, lines 3-21 (crate rename); https://opentui.com/docs/releases/0.9.13
15. `packages/web/src/content/docs/native/overview.mdx`, line 137, and `native/c.mdx`, line 29 ("The C application binary interface (ABI) is experimental")
16. `packages/rust/README.md`, "Test" section (`sh test.sh` runs on x86_64 Linux, macOS and x86_64 Windows; other targets compile-checked only)
17. OpenCode `packages/tui/package.json`, lines 62-64, and root `package.json`, lines 55-57: https://github.com/anomalyco/opencode/blob/0dd5b3568b7ad2cc1839520a0b38ace3eb1a8872/packages/tui/package.json
18. OpenCode `packages/cli/script/build.ts`, lines 203-240, and `packages/cli/bin/opencode.cjs`: https://github.com/anomalyco/opencode/blob/0dd5b3568b7ad2cc1839520a0b38ace3eb1a8872/packages/cli/script/build.ts
19. OpenCode v2.4.5 release assets (`opencode-darwin-arm64.zip`, 117,406,524 bytes): https://github.com/anomalyco/opencode/releases/tag/v2.4.5
20. OpenCode `packages/cli-rs/README.md`, lines 3-4, and `Cargo.toml`, lines 45-47: https://github.com/anomalyco/opencode/tree/0dd5b3568b7ad2cc1839520a0b38ace3eb1a8872/packages/cli-rs
21. OpenCode `packages/cli-rs/script/opentui-native.ts`, lines 1-40, and `packages/cli-rs/.cargo/config.toml`
22. `crates/opentui/src/widget/diff.rs`, lines 1-60 and 447-549 (Diff API); `crates/opentui/Cargo.toml`, lines 33-42 (tree-sitter feature, tree-sitter 0.27); `src/syntax/highlight.rs`, lines 199 and 260-288 (bundled grammars, `register`)
23. `crates/opentui/docs/markdown.md` and `src/widget/markdown.rs`; native engine `packages/native/src/markdown.zig`
24. `crates/opentui/src/app/mod.rs`, lines 76-133 (`AppOptions` defaults: mouse motion, Ctrl+Z, copy-on-select)
25. `crates/opentui/src/term/unix.rs`, lines 52-56 ("Fails unless stdin and stdout are terminals")
26. `crates/opentui/src/app/mod.rs`, lines 81-84 and 413-433 (`COLOR_QUERY_WAIT` of 250 ms)
27. `crates/opentui/src/host.rs`, lines 1144-1168 (test: the first frame doesn't wait for a poll)
28. OpenTUI v0.9.13 release (notes; asset `opentui-native-v0.9.13-darwin-arm64.zip`, 14.4 MB, which holds `libopentui.dylib` at 6,896,128 bytes and `libopentui.a` at 36,346,560 bytes): https://github.com/anomalyco/opentui/releases/tag/v0.9.13

HemLock facts come from this repo: `Cargo.toml` (ratatui 0.30, crossterm 0.29 with `use-dev-tty`, 15 grammar crates covering 16 grammars), `dist-workspace.toml` (shell and Homebrew installers), `README.md` lines 24-42 (install, `hl` link), `src/view/app.rs` lines 250-303 (terminal setup, control socket), `src/diff/theme.rs` lines 1-7 and 145-200 (palette and tints), `src/rex/place.rs` lines 103-109 (`is_hemlock`), and `docs/pull-requests-architecture.md`. The 0.16 s local diff first paint comes from the brief and was not re-measured.
