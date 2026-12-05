#!/usr/bin/env python3
"""Drives `hl diff` end to end in a throwaway Rex session, on a temp repo.

Checks every source (uncommitted, staged, branch, base, range, revision,
patch, a path filter), a rename, a binary file, an untracked file, changed
word emphasis, a comment saved and listed by `hl comments --json`, an edit
appearing while the viewer is open with no key pressed, and ⇧⌘D placement
through `rex do` with a temp REX_CONFIG. Then times opening a 20k-line
diff. Creates its own session (labelled hemlock-e2e-diff) and destroys it.
Uses a temp HEMLOCK_HOME under /tmp and a fake pbcopy first on PATH, so the
clipboard and your config are never touched.

    python3 scripts/e2e-diff.py [path/to/hemlock]
"""

import json
import os
import re
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/hemlock"))
SHELL = "com.superlogical.terminal.shell"
TMP = tempfile.mkdtemp(prefix="hl-e2e-diff.", dir="/tmp")
HOME = os.path.join(TMP, "h")
REPO = os.path.join(TMP, "repo")
BIG = os.path.join(TMP, "big")
FAKEBIN = os.path.join(TMP, "bin")
HLBIN = os.path.join(TMP, "hl-bin")
CLIPBOARD = os.path.join(TMP, "clipboard")
PATH = f"{FAKEBIN}:{HLBIN}:{os.environ['PATH']}"
ENV = dict(os.environ, HEMLOCK_HOME=HOME, PATH=PATH)
GIT_ENV = dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1")
failures = []
timings = {}


def git(*args, cwd=REPO):
    subprocess.run(["git", "-C", cwd, *args], check=True, capture_output=True, env=GIT_ENV)


def write(path, text, mode="w"):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, mode) as f:
        f.write(text)


APP = """use std::fmt;

fn total(items: &[u32]) -> u32 {
    let mut sum = 0;
    for item in items {
        sum += item;
    }
    sum
}

fn one() {}
fn two() {}
fn three() {}
fn four() {}
fn five() {}
fn six() {}

fn main() {
    let retries = 3;
    println!("{}", retries);
}
"""


def setup():
    for d in (HOME, REPO, FAKEBIN, HLBIN):
        os.makedirs(d)
    write(os.path.join(FAKEBIN, "pbcopy"), f"#!/bin/sh\ncat > '{CLIPBOARD}'\n")
    os.chmod(os.path.join(FAKEBIN, "pbcopy"), 0o755)
    os.symlink(BIN, os.path.join(HLBIN, "hl"))
    git("init", "-q", "-b", "main")
    git("config", "user.email", "e2e@example.com")
    git("config", "user.name", "e2e")
    write(os.path.join(REPO, "app.rs"), APP)
    write(os.path.join(REPO, "old.txt"), "one\ntwo\nthree\nfour\n")
    with open(os.path.join(REPO, "logo.bin"), "wb") as f:
        f.write(b"\x89PNG\0\0\x01")
    git("add", "-A")
    git("commit", "-qm", "init")
    git("checkout", "-q", "-b", "feature")
    write(os.path.join(REPO, "app.rs"), APP.replace("fn six() {}", "fn six() { branch_work(); }"))
    git("commit", "-qam", "feature work")
    git("mv", "old.txt", "new.txt")
    with open(os.path.join(REPO, "logo.bin"), "wb") as f:
        f.write(b"\x89PNG\0\0\x02")
    git("add", "-A")
    text = open(os.path.join(REPO, "app.rs")).read()
    write(os.path.join(REPO, "app.rs"), text.replace("let retries = 3;", "let retries = 5;"))
    write(os.path.join(REPO, "fresh.md"), "an untracked file\nwith two lines\n")
    out = subprocess.run(["git", "-C", REPO, "diff", "main..feature"], capture_output=True, text=True,
                         check=True, env=GIT_ENV).stdout
    write(os.path.join(TMP, "change.diff"), out)


def rex(method, args):
    out = subprocess.run(["rex", "api", "call", method, "-"], input=json.dumps(args),
                         capture_output=True, text=True, check=True)
    return json.loads(out.stdout) if out.stdout.strip() else {}


def send(session, block, data):
    rex("block.method", {"session_id": session, "block_id": block, "method": "write", "args": {"data": data}})


def screen(session, block, fmt="text"):
    return subprocess.run(["rex", "capture", "-s", session, "-b", block, "--format", fmt],
                          capture_output=True, text=True).stdout


def wait_for(session, block, test, timeout=10.0, fmt="text"):
    """The pane's screen once `test(screen)` holds, or the last screen seen."""
    deadline = time.time() + timeout
    while True:
        shown = screen(session, block, fmt)
        if test(shown) or time.time() > deadline:
            return shown
        time.sleep(0.03)


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + ("" if ok else f": {detail}"))
    if not ok:
        failures.append(name)


def zsh_pane(session, cwd=REPO):
    zsh = ["/usr/bin/env", f"HEMLOCK_HOME={HOME}", f"PATH={PATH}", "PS1=e2e%# ", "/bin/zsh", "-f", "-i"]
    pane = rex("session.new_window", {"session_id": session, "layout": {"block": {
        "flavor": SHELL, "label": "zsh", "options": {"cwd": cwd, "command": zsh}}}})["block_ids"][0]
    wait_for(session, pane, lambda s: "e2e%" in s)
    return pane


def at_prompt(shown):
    return shown.rstrip().endswith("e2e%")


def quit_viewer(session, pane):
    """Quits and clears the pane; returns the screen seen at the prompt."""
    send(session, pane, "q")
    shown = wait_for(session, pane, at_prompt, timeout=5)
    send(session, pane, "clear\r")
    wait_for(session, pane, lambda s: s.strip() == "e2e%", timeout=5)
    return shown


def header(path):
    """Whether a screen shows `path`'s file header (▌ when the cursor is on it)."""
    return lambda s: re.search(r"[▎▌] " + re.escape(path) + r" ", s) is not None


def file_list(session, pane):
    """The paths the `f` list shows, with its count line."""
    send(session, pane, "f")
    shown = wait_for(session, pane, lambda s: " of " in s and "esc close" in s, timeout=5)
    send(session, pane, "\x1b")
    paths = re.findall(r"[▸ ] [MADRC] (\S+)", shown)
    return paths, shown


def loaded(shown):
    return re.search(r"(split|inline) · \d+ files? ", shown) is not None


def open_diff(session, pane, args):
    send(session, pane, f"hl diff {args}\r")
    return wait_for(session, pane, lambda s: loaded(s) or "error" in s.lower() or "isn't" in s, timeout=10)


def main():
    setup()
    created = rex("session.create", {"label": "hemlock-e2e-diff", "initial_windows": [
        {"window_label": "idle", "layout": {"block": {"flavor": SHELL, "label": "idle",
                                                       "options": {"cwd": REPO, "command": ["sleep", "600"]}}}}]})
    session = created["session_id"]
    try:
        pane = zsh_pane(session)
        sources(session, pane)
        reading(session, pane)
        comments(session, pane)
        live_reload(session, pane)
        lua_action(session)
        big_diff(session)
    finally:
        rex("session.destroy", {"session_id": session})
    for name, seconds in timings.items():
        print(f"     {name}: {seconds * 1000:.0f} ms")
    print("all passed" if not failures else f"{len(failures)} failed")
    sys.exit(1 if failures else 0)


SOURCES = [
    ("", ["app.rs", "fresh.md", "logo.bin", "new.txt"]),
    ("--staged", ["logo.bin", "new.txt"]),
    ("--branch", ["app.rs", "fresh.md", "logo.bin", "new.txt"]),
    ("--base main", ["app.rs", "fresh.md", "logo.bin", "new.txt"]),
    ("--range main..feature", ["app.rs"]),
    ("HEAD", ["app.rs"]),
    (f"--patch {os.path.join(TMP, 'change.diff')}", ["app.rs"]),
    ("app.rs", ["app.rs"]),
]


def sources(session, pane):
    for args, want in SOURCES:
        open_diff(session, pane, args)
        paths, shown = file_list(session, pane)
        check(f"hl diff {args or '(uncommitted)'} lists {', '.join(want)}", paths == want, (paths, shown[-900:]))
        quit_viewer(session, pane)


def reading(session, pane):
    shown = open_diff(session, pane, "")
    print("     --- split, first screen ---")
    print("\n".join("     " + line for line in shown.splitlines()[:24]))
    check("the header shows the file and its counts", re.search(r"[▎▌] app\.rs \+1 −1", shown) is not None, shown[:300])
    check("an unchanged run folds with git's function context",
          re.search(r"⋯ \d+ unmodified lines · fn \w+", shown) is not None, shown)
    vt = screen(session, pane, "vt")
    emphasis = re.search(r"\x1b\[7m\x1b\[38;5;1m3|\x1b\[48;2;[0-9;]+m3\b", vt) is not None
    check("the changed word is emphasised (3 → 5)", emphasis, repr(vt[:400]))

    send(session, pane, "G")
    shown = wait_for(session, pane, lambda s: "renamed from old.txt" in s, timeout=5)
    check("a rename says so", "▎ new.txt  renamed from old.txt" in shown, shown[-800:])
    check("a binary file says so", "logo.bin" in shown and "binary file, not shown" in shown, shown[-800:])
    check("an untracked file shows as a new file", "▎ fresh.md +2  new file" in shown
          and "an untracked file" in shown, shown[-800:])

    send(session, pane, "gi")
    shown = wait_for(session, pane, lambda s: "inline ·" in s, timeout=5)
    print("     --- inline ---")
    print("\n".join("     " + line for line in shown.splitlines()[:24]))
    check("i switches to the inline layout", re.search(r"▌\s*19\s+let retries = 3;", shown) is not None
          and re.search(r"▌\s+19\s+let retries = 5;", shown) is not None, shown)

    send(session, pane, "i")
    wait_for(session, pane, lambda s: "split ·" in s, timeout=5)
    send(session, pane, "gj")
    wait_for(session, pane, lambda s: "enter shows them" in s, timeout=5)
    send(session, pane, "\r")
    shown = wait_for(session, pane, lambda s: "fn one() {}" in s and "fn three() {}" in s, timeout=5)
    check("enter on a fold shows the unchanged lines", "fn three() {}" in shown, shown)
    send(session, pane, "y")
    clip = ""
    deadline = time.time() + 3
    while time.time() < deadline and not clip:
        clip = open(CLIPBOARD).read() if os.path.exists(CLIPBOARD) else ""
        time.sleep(0.05)
    check("y copies the line with its place", clip.startswith("app.rs:") and "(uncommitted changes)" in clip, clip)
    quit_viewer(session, pane)


def comments(session, pane):
    open_diff(session, pane, "")
    send(session, pane, "f")
    time.sleep(0.2)
    send(session, pane, "fresh\r")
    time.sleep(0.2)
    send(session, pane, "j")
    time.sleep(0.2)
    send(session, pane, "c")
    wait_for(session, pane, lambda s: "comment on fresh.md:1" in s, timeout=5)
    send(session, pane, "is this file needed?\r")
    shown = wait_for(session, pane, lambda s: "▍ is this file needed?" in s, timeout=5)
    check("c saves a comment shown under its line", "▍ is this file needed?" in shown, shown)
    quit_viewer(session, pane)
    out = subprocess.run([BIN, "comments", "--json"], env=ENV, capture_output=True, text=True)
    listed = json.loads(out.stdout or "[]")
    ok = (len(listed) == 1 and listed[0]["file"] == "fresh.md" and listed[0]["start"] == 1
          and listed[0]["body"] == "is this file needed?" and listed[0]["key"].endswith(".git uncommitted"))
    check("hl comments --json lists it with its diff key", ok, out.stdout + out.stderr)

    open_diff(session, pane, "")
    send(session, pane, "G")
    shown = wait_for(session, pane, lambda s: "is this file needed?" in s, timeout=5)
    check("the comment is back on the next run", "▍ is this file needed?" in shown, shown)
    quit_viewer(session, pane)


def live_reload(session, pane):
    open_diff(session, pane, "")
    with open(os.path.join(REPO, "app.rs"), "a") as f:
        f.write("fn added_while_reading() {}\n")
    start = time.time()
    shown = wait_for(session, pane, lambda s: "app.rs +2 −1" in s, timeout=10)
    timings["edit to screen"] = time.time() - start
    check("an edit shows up while the viewer is open, with no key pressed", "app.rs +2 −1" in shown, shown[:400])
    quit_viewer(session, pane)


def lua_action(session):
    """Runs the installed ⇧⌘D action with `rex do`, which runs place."""
    rex_dir = os.path.join(TMP, "rex")
    os.makedirs(rex_dir)
    env = dict(ENV, REX_CONFIG=os.path.join(rex_dir, "init.lua"))
    subprocess.run([BIN, "rex", "install", "--no-reload"], env=env, check=True, capture_output=True)
    plugin = os.path.join(rex_dir, "plugins/hemlock")
    plan = json.loads(subprocess.run([BIN, "rex", "plan", "--json"], env=env, capture_output=True,
                                     text=True, check=True).stdout)
    diff = next(f for f in plan["features"] if f["id"] == "diff")
    keys = {a["name"]: a["key"] for a in diff["actions"]}
    check("the diff feature binds ⇧⌘D and lists staged and branch",
          keys == {"open": "shift+cmd+d", "staged": None, "branch": None}, keys)
    script = os.path.join(TMP, "diff.lua")
    with open(script, "w") as f:
        f.write(f'dofile({json.dumps(plugin + "/init.lua")}).setup({{ bin = {json.dumps(BIN)}, dir = {json.dumps(plugin)} }})\n'
                'local _, err = rex.invoke("hemlock_diff_open")\n'
                'if err then error(err, 0) end\n')
    pane = zsh_pane(session)
    run = subprocess.run(["rex", "do", "-s", session, "-b", pane, script], env=env, capture_output=True, text=True)
    shown = wait_for(session, pane, header("app.rs"))
    check("the ⇧⌘D action opens the diff in an idle pane", run.returncode == 0 and header("app.rs")(shown),
          (run.stderr, shown[:400]))
    shown = quit_viewer(session, pane)
    check("…by typing hl diff at its prompt", "e2e% hl diff" in shown, shown[-400:])


def big_diff(session):
    """A 20k-line diff: 200 files of 50 changed lines each, uncommitted."""
    os.makedirs(BIG)
    git("init", "-q", "-b", "main", cwd=BIG)
    git("config", "user.email", "e2e@example.com", cwd=BIG)
    git("config", "user.name", "e2e", cwd=BIG)
    line = "    let value_{i} = compute({w}_{i}, {i});\n"
    for f in range(200):
        write(os.path.join(BIG, f"src/f{f:03}.rs"),
              f"fn f{f}() {{\n" + "".join(line.format(i=i, w="old") for i in range(50)) + "}\n")
    git("add", "-A", cwd=BIG)
    git("commit", "-qm", "init", cwd=BIG)
    for f in range(200):
        write(os.path.join(BIG, f"src/f{f:03}.rs"),
              f"fn f{f}() {{\n" + "".join(line.format(i=i, w="new") for i in range(50)) + "}\n")
    lines = subprocess.run(["git", "-C", BIG, "diff"], capture_output=True, text=True, env=GIT_ENV).stdout.count("\n")
    pane = zsh_pane(session, BIG)
    runs = []
    for _ in range(5):
        start = time.time()
        send(session, pane, "hl diff\r")
        shown = wait_for(session, pane, header("src/f000.rs"), timeout=30)
        runs.append(time.time() - start)
        quit_viewer(session, pane)
    check(f"a {lines}-line diff opens", header("src/f000.rs")(shown), shown[:400])
    timings[f"open a {lines}-line diff (best of 5; runs {', '.join(f'{r * 1000:.0f}' for r in runs)} ms)"] = min(runs)
    send(session, pane, "hl diff\r")
    wait_for(session, pane, header("src/f000.rs"), timeout=30)
    start = time.time()
    send(session, pane, "G")
    wait_for(session, pane, lambda s: "f199.rs" in s and "value_49" in s, timeout=10)
    timings["G to the end of it"] = time.time() - start
    quit_viewer(session, pane)


if __name__ == "__main__":
    main()
