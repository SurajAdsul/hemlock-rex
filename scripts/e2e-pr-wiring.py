#!/usr/bin/env python3
"""Drives the PR wiring end to end in a throwaway Rex session: PR diffs,
the Code tab, send to agent, and posting comments.

- `hl diff cli/cli#15223` against `gh pr diff`: every file in order, the
  totals, and the line numbers and text of each file's first added line.
  Then times loading cli/cli#14278 (252 files).
- The Code tab of SurajAdsul/hemlock-sandbox#7 pushes its diff, at the
  picked file, and q or esc comes back to the Detail screen.
- "Fix failing check" on sandbox #3 and "Address review comments" on #7,
  sent from `hl pr` to fake agents. Each PR's head branch is checked out
  in its own worktree of a sandbox clone, with a fake claude in it; a
  decoy fake claude sits in the clone on main, in the origin's own tab.
  The agent on the PR's branch must get the prompt, and nothing else must.
- ctrl+s on a list row opens the same menu.
- With --write: a line comment and a two-line selection posted from
  `hl diff` on sandbox #7 show up in `gh api .../pulls/7/comments` at
  their lines, then are deleted again so #7 keeps its two threads.

A fake agent is a small Python program, saved as `claude` so its process
names the CLI as the real one does, that reports a status to Rex with
OSC 7501 (app=claude-code) and logs every byte it reads; no real agent
runs. HEMLOCK_HOME is a temp dir under /tmp, and fake pbcopy and open come
first on PATH, so the config, state, clipboard and browser are never
touched. `gh` writes go only to the sandbox, and only with --write.

    python3 scripts/e2e-pr-wiring.py [--write] [path/to/hemlock]
"""

import json
import os
import re
import subprocess
import sys
import tempfile
import time

import gitenv

gitenv.scrub()

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ARGS = [a for a in sys.argv[1:] if a != "--write"]
WRITE = "--write" in sys.argv[1:]
BIN = os.path.abspath(ARGS[0] if ARGS else os.path.join(ROOT, "target/debug/hemlock"))
SANDBOX = "SurajAdsul/hemlock-sandbox"
PUBLIC_PR = ("cli/cli", 15223)
BIG_PR = ("cli/cli", 14278)
SHELL = "com.superlogical.terminal.shell"
TMP = os.path.realpath(tempfile.mkdtemp(prefix="hl-e2e-prw.", dir="/tmp"))
HOME = os.path.join(TMP, "h")
FAKEBIN = os.path.join(TMP, "bin")
HLBIN = os.path.join(TMP, "hl-bin")
AGENTS = os.path.join(TMP, "agents")
FAKE_AGENT = os.path.join(AGENTS, "claude")
CLONE = os.path.join(TMP, "sandbox")
PATH = f"{FAKEBIN}:{HLBIN}:{os.environ['PATH']}"
GIT_ENV = dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1")
STAMP = time.strftime("%Y%m%d-%H%M%S")
failures = []

FAKE_AGENT_SOURCE = r'''
import os, select, sys, tty
app, log = sys.argv[1:3]
os.write(1, f"fake {app} ready\r\n".encode())
os.write(1, b"\x1b[?2004h")
os.write(1, f"\x1b]7501;state=idle:app={app}\x1b\\".encode())
tty.setraw(0)
with open(log, "ab", buffering=0) as out:
    while True:
        if select.select([0], [], [], 0.05)[0]:
            data = os.read(0, 65536)
            if not data:
                break
            out.write(data)
'''


def setup():
    for d in (HOME, FAKEBIN, HLBIN, AGENTS):
        os.makedirs(d)
    fakes = {"pbcopy": f"cat > '{TMP}/clipboard'", "open": f"echo \"$1\" >> '{TMP}/opened'"}
    for name, body in fakes.items():
        path = os.path.join(FAKEBIN, name)
        with open(path, "w") as f:
            f.write(f"#!/bin/sh\n{body}\n")
        os.chmod(path, 0o755)
    with open(FAKE_AGENT, "w") as f:
        f.write(FAKE_AGENT_SOURCE)
    os.symlink(BIN, os.path.join(HLBIN, "hl"))
    gh("repo", "clone", SANDBOX, CLONE, "--", "-q")



def own_target(screen):
    """The `→ claude` target line, when it names a pane in this throwaway
    session; another session's pane reads "tab N of <session>". Enter is
    pressed only then, so a test whose fake agent went unrecognised can't
    deliver to a real pane that works in a sandbox clone."""
    line = next((l.strip() for l in screen.splitlines() if "→ claude" in l), "")
    return line if line and not re.search(r"tab \d+ of ", line) else ""

def worktree(branch):
    path = os.path.join(TMP, f"wt-{branch}")
    subprocess.run(["git", "-C", CLONE, "worktree", "add", "-q", path, branch], check=True,
                   capture_output=True, env=GIT_ENV)
    return path


def rex(method, args):
    out = subprocess.run(["rex", "api", "call", method, "-"], input=json.dumps(args),
                         capture_output=True, text=True, check=True)
    return json.loads(out.stdout) if out.stdout.strip() else {}


def gh(*args):
    out = subprocess.run(["gh", *args], capture_output=True, text=True)
    if out.returncode != 0:
        raise RuntimeError(f"gh {' '.join(args)}: {out.stderr.strip()}")
    return out.stdout


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + ("" if ok else f": {detail}"))
    if not ok:
        failures.append(name)


def excerpt(title, shown, lines=12):
    print(f"     --- {title} ---")
    print("\n".join("     " + line.rstrip() for line in shown.splitlines()[:lines] if line.strip()))


class Pane:
    def __init__(self, session, block):
        self.session, self.block = session, block

    def write(self, data):
        rex("block.method", {"session_id": self.session, "block_id": self.block, "method": "write",
                             "args": {"data": data}})

    def screen(self):
        return subprocess.run(["rex", "capture", "-s", self.session, "-b", self.block],
                              capture_output=True, text=True).stdout

    def wait(self, test, timeout=20.0):
        """The screen once `test(screen)` holds, or the last screen seen."""
        deadline = time.time() + timeout
        while True:
            shown = self.screen()
            if test(shown) or time.time() > deadline:
                return shown
            time.sleep(0.05)

    def wait_for(self, text, timeout=20.0):
        return self.wait(lambda s: text in s, timeout)

    def keys(self, keys, settle=0.25):
        for k in keys:
            self.write(k)
            time.sleep(settle)

    def run(self, command):
        self.write("clear\r")
        time.sleep(0.2)
        self.write(command + "\r")

    def quit(self):
        self.write("\x03")
        self.wait(lambda s: s.rstrip().endswith("e2e%"), timeout=5)


class Agent:
    """A fake claude: where it runs, and the log of what it read."""

    def __init__(self, name, cwd):
        self.name, self.cwd = name, cwd
        self.log = os.path.join(AGENTS, f"{name}.log")
        self.block = None
        self.seen = 0

    def layout(self):
        return {"block": {"flavor": SHELL, "label": self.name, "options": {
            "cwd": self.cwd, "command": [sys.executable, FAKE_AGENT, "claude-code", self.log]}}}

    def read(self):
        """What the agent read since the last `mark`."""
        try:
            return open(self.log, "rb").read()[self.seen:].decode(errors="replace")
        except OSError:
            return ""

    def mark(self):
        self.seen += len(self.read().encode())


def zsh_layout(cwd):
    zsh = ["/usr/bin/env", f"HEMLOCK_HOME={HOME}", f"PATH={PATH}", "PS1=e2e%# ", "/bin/zsh", "-f", "-i"]
    return {"block": {"flavor": SHELL, "label": "origin", "options": {"cwd": cwd, "command": zsh}}}


def split_right(session, anchor, layout):
    return rex("session.new_split", {"session_id": session, "anchor_id": anchor, "direction": "horizontal",
                                     "side": "after", "layout": layout, "focus": False})["block_ids"][0]


def main():
    setup()
    shout = worktree("shout-trim")
    multiply = worktree("add-multiply")
    decoy = Agent("decoy", CLONE)
    on_multiply = Agent("on-add-multiply", multiply)
    on_shout = Agent("on-shout-trim", shout)
    created = rex("session.create", {"label": "hemlock-e2e-pr-wiring", "initial_windows": [
        {"window_label": "origin", "layout": zsh_layout(TMP)},
        {"window_label": "agents", "layout": on_multiply.layout()},
    ]})
    session = created["session_id"]
    origin = created["initial_windows"][0]["block_ids"][0]
    on_multiply.block = created["initial_windows"][1]["block_ids"][0]
    pane = Pane(session, origin)
    try:
        decoy.block = split_right(session, origin, decoy.layout())
        on_shout.block = split_right(session, on_multiply.block, on_shout.layout())
        pane.wait_for("e2e%")
        pr_diff(pane)
        load_time(pane)
        code_tab(pane)
        pr_structure_and_ask(pane, decoy, on_multiply, on_shout)
        send_actions(pane, decoy, on_multiply, on_shout)
        list_row(pane)
        if WRITE:
            post_comments(pane)
    finally:
        rex("session.destroy", {"session_id": session})
    print("all passed" if not failures else f"{len(failures)} failed")
    sys.exit(1 if failures else 0)


def patch_files(repo, number):
    """Each file of `gh pr diff`: its path, counts, and first added line with
    its new line number."""
    text = gh("pr", "diff", str(number), "-R", repo, "--color", "never")
    files = []
    for chunk in re.split(r"^diff --git ", text, flags=re.M)[1:]:
        lines = chunk.splitlines()
        path = re.search(r" b/(.*)$", lines[0]).group(1)
        added = sum(1 for l in lines if l.startswith("+") and not l.startswith("+++"))
        removed = sum(1 for l in lines if l.startswith("-") and not l.startswith("---"))
        first, new_no = None, None
        for line in lines:
            m = re.match(r"@@ -\d+(?:,\d+)? \+(\d+)", line)
            if m:
                new_no = int(m.group(1))
                continue
            if new_no is None or line.startswith("\\"):
                continue
            if line.startswith("+") and first is None:
                first = (new_no, line[1:])
            if not line.startswith("-"):
                new_no += 1
        files.append({"path": path, "added": added, "removed": removed, "first": first})
    return files


def open_diff(pane, target, count):
    pane.run(f"hl diff --inline {target}")
    return pane.wait(lambda s: f"{count} file" in s and "Loading" not in s, timeout=60)


def pr_diff(pane):
    repo, number = PUBLIC_PR
    files = patch_files(repo, number)
    shown = open_diff(pane, f"{repo}#{number}", len(files))
    added = sum(f["added"] for f in files)
    removed = sum(f["removed"] for f in files)
    check(f"hl diff {repo}#{number} shows gh pr diff's {len(files)} files and +{added} −{removed}",
          f"{len(files)} files +{added} −{removed}" in shown, shown[-300:])
    excerpt(f"hl diff {repo}#{number}", shown)

    listed = []
    pane.keys(["f"])
    for _ in range(len(files)):
        page = pane.screen()
        listed += [p for p in re.findall(r"[▸ ] [MADRC] (\S+)", page) if p not in listed]
        if len(listed) >= len(files):
            break
        pane.keys(["\x1b[B"] * 10, settle=0.02)
    pane.keys(["\x1b"])
    want = [f["path"] for f in files]
    check("…its file list holds every file in gh pr diff's order", listed[:len(want)] == want,
          [p for p in want if p not in listed][:5])

    wrong = []
    for f in [f for f in files if f["first"]][:6]:
        pane.keys(["f", *f["path"], "\r"], settle=0.03)
        no, text = f["first"]
        words = text.strip()[:16]
        pattern = re.compile(rf"\b{no}\s+[^\n]*{re.escape(words)}")
        page = pane.wait(lambda s: pattern.search(s) is not None, timeout=3)
        if not pattern.search(page):
            wrong.append((f["path"], no, words))
    check("…and each file's first added line at gh pr diff's line number, with its text", not wrong, wrong)
    pane.quit()


def load_time(pane):
    repo, number = BIG_PR
    count = len(patch_files(repo, number))
    took = []
    for _ in range(3):
        pane.write("clear\r")
        time.sleep(0.3)
        start = time.time()
        pane.write(f"hl diff {repo}#{number}\r")
        shown = pane.wait(lambda s: f"{count} files" in s, timeout=60)
        took.append(time.time() - start)
        expanded = "unmodified lines" in shown
        pane.quit()
    check(f"hl diff {repo}#{number} loads all {count} files with their full contents", expanded, shown[-300:])
    print(f"     (load to first paint, 3 runs: {', '.join(f'{t:.2f}' for t in took)} s)")


def code_tab(pane):
    pane.run(f"hl pr {SANDBOX}#7")
    pane.wait(lambda s: "Summary" in s and "Loading" not in s and "Code 1" in s, timeout=30)
    pane.keys(["5"])
    detail = pane.wait_for("enter review", 5)
    check("the Code tab lists the PR's files with a picker", "▌ 1 file changed" in detail
          and "M  src/app.rs" in detail, detail)
    pane.keys(["\r"])
    diff = pane.wait(lambda s: f"PR {SANDBOX}#7 ·" in s and "text.trim().to_uppercase()" in s, 30)
    check("enter on the Code tab pushes the PR's diff", f"PR {SANDBOX}#7" in diff
          and re.search(r"\b10\s+text\.trim\(\)\.to_uppercase\(\)", diff) is not None, diff[-600:])
    excerpt("the Code tab's diff", diff)
    pane.keys(["q"])
    back = pane.wait_for("enter review", 5)
    check("q comes back to the Detail screen on its Code tab", "▌ 1 file changed" in back, back[-400:])
    pane.keys(["j", "\r"])
    at_file = pane.wait(lambda s: f"PR {SANDBOX}#7 · src/app.rs" in s, 30)
    check("enter on a file opens the diff at it", f"PR {SANDBOX}#7 · src/app.rs" in at_file, at_file[-300:])
    pane.keys(["\x1b"])
    back = pane.wait_for("enter review", 5)
    check("esc comes back too, with the file still picked", "▌ M  src/app.rs" in back, back[-400:])
    pane.quit()


def pr_structure_and_ask(pane, decoy, on_multiply, on_shout):
    """From a directory outside any repo, so the PR alone says where an ask goes."""
    pane.run(f"hl diff {SANDBOX}#7")
    shown = pane.wait(lambda s: "text.trim().to_uppercase()" in s, 30)
    vt = subprocess.run(["rex", "capture", "-s", pane.session, "-b", pane.block, "--format", "vt"],
                        capture_output=True, text=True).stdout
    colours = {name: re.search(r"\x1b\[[0-9;]*38;5;" + code + r"[;m][^\x1b]*" + word, vt) is not None
               for name, code, word in [("keyword", "5", "pub"), ("type", "3", "String")]}
    print(f"     colours found: {colours}")
    check("a PR's Rust file shows syntax colours from its blobs (keyword, type)", all(colours.values()),
          repr(vt[:600]))
    check("the fold is labelled with the function above it, from the PR blob's parse tree",
          re.search(r"⋯ 6 unmodified lines · pub fn add\(a: i32, b: i32\) -> i32", shown) is not None, shown[:400])
    pane.keys(["T"])
    outline = pane.wait(lambda s: re.search(r"ƒ .*fn whisper", s) is not None, 5)
    check("the outline lists the PR file's functions", re.search(r"ƒ .*fn shout", outline) is not None
          and re.search(r"ƒ .*fn whisper", outline) is not None, outline[-600:])
    pane.keys([*"shout", "\r"])
    pane.wait_for("src/app.rs:9", 5)
    pane.keys(["@"])
    target = pane.wait(lambda s: "→ claude" in s, 30)
    line = own_target(target)
    check("@ in a PR's diff aims at the agent on the PR's head branch", "wt-shout-trim" in line, target[-600:])
    if not line:
        pane.keys(["\x1b"], settle=0.3)
        return
    pane.keys([*"Why trim?", "\r"], settle=0.05)
    deadline = time.time() + 10
    while time.time() < deadline and "\x1b[201~" not in on_shout.read():
        time.sleep(0.1)
    prompt = prompt_of(on_shout.read())
    print("     --- the ask the agent on shout-trim received ---")
    print("\n".join("     " + l for l in prompt.splitlines()))
    check("…and delivers the question with the PR, its head branch and the enclosing function",
          prompt.startswith(f"Why trim?\n\nsrc/app.rs line 9 (new side) · PR {SANDBOX}#7 (on branch shout-trim):") and "pub fn shout" in prompt, prompt)
    check("…and no other agent receives it", decoy.read() == "" and on_multiply.read() == "",
          (decoy.read()[-200:], on_multiply.read()[-200:]))
    pane.wait_for("Sent to claude", 5)
    pane.keys(["\x1b"], settle=0.5)
    pane.quit()
    on_shout.mark()


def send(pane, number, action, agent):
    pane.run(f"hl pr {SANDBOX}#{number}")
    pane.wait(lambda s: "Summary" in s and "Loading" not in s and re.search(r"Code \d", s), timeout=30)
    time.sleep(1.5)
    pane.keys(["s"])
    menu = pane.wait_for(f"Send {SANDBOX}#{number} to an agent", 10)
    line = next((l for l in menu.splitlines() if action in l), "")
    index = re.search(r"(\d)  " + re.escape(action), line)
    check(f"s on #{number} opens the send menu with \"{action}\"", index is not None, menu[-600:])
    if not index:
        pane.quit()
        return menu, ""
    pane.keys([index.group(1)])
    target = pane.wait(lambda s: "→ claude" in s, 30)
    if not own_target(target):
        check(f"the send for #{number} aims at a claude pane in the test session", False, target[-600:])
        pane.keys(["\x1b"], settle=0.3)
        pane.quit()
        return target, ""
    pane.keys(["\r"])
    received = ""
    deadline = time.time() + 10
    while time.time() < deadline and "\x1b[201~" not in received:
        received = agent.read()
        time.sleep(0.1)
    done = pane.wait_for("Sent to claude", 5)
    pane.keys(["\x1b"], settle=0.5)
    pane.quit()
    return target + "\n" + done, received


def prompt_of(received):
    m = re.search(r"\x1b\[200~(.*?)\x1b\[201~", received, re.S)
    return m.group(1) if m else received


def send_actions(pane, decoy, on_multiply, on_shout):
    shown, received = send(pane, 3, "Fix failing check", on_multiply)
    target = next((l.strip() for l in shown.splitlines() if "→ claude" in l), "")
    check("the send box targets the agent on #3's branch, add-multiply", "wt-add-multiply" in target
          and "add-multiply" in target, target)
    prompt = prompt_of(received)
    check("\"Fix failing check\" on #3 delivers the failing log to that agent",
          "test_parse_rows failed" in prompt and "`add-multiply`" in prompt, received[-500:])
    check("…and no other agent receives it", decoy.read() == "" and on_shout.read() == "",
          (decoy.read()[-200:], on_shout.read()[-200:]))
    print("     --- prompt the agent on add-multiply received ---")
    print("\n".join("     " + l for l in prompt.splitlines()))

    shown, received = send(pane, 7, "Address review comments", on_shout)
    target = next((l.strip() for l in shown.splitlines() if "→ claude" in l), "")
    check("the send box targets the agent on #7's branch, shout-trim", "wt-shout-trim" in target, target)
    prompt = prompt_of(received)
    check("\"Address review comments\" on #7 delivers both threads' path:line",
          "src/app.rs:10" in prompt and "src/app.rs:14" in prompt, received[-500:])
    check("…and no other agent receives it", decoy.read() == "" and "src/app.rs:10" not in on_multiply.read(),
          decoy.read()[-200:])
    print("     --- prompt the agent on shout-trim received ---")
    print("\n".join("     " + l for l in prompt.splitlines()))


def list_row(pane):
    pane.write("clear\r")
    time.sleep(0.2)
    pane.write(f"cd {CLONE} && hl pr\r")
    # Only the full listing knows the row's CI and threads; a quick one,
    # or one whose full fetch failed, offers both actions.
    listed = pane.wait(lambda s: "Add multiply" in s and " updated " in s, timeout=40)
    footer = listed.rstrip().splitlines()[-1:]
    pane.keys([*"multiply"], settle=0.05)
    pane.keys(["\x13"])
    menu = pane.wait_for(f"Send {SANDBOX}#3 to an agent", 10)
    check("ctrl+s on a list row opens the send menu for that PR", "Fix failing check" in menu
          and "Address review comments" not in menu,
          [l.strip("│ ") for l in menu.splitlines() if re.search(r"\d  \S", l)] + footer)
    pane.keys(["\x1b"])
    pane.quit()
    pane.write(f"cd {TMP}\r")


def post_comments(pane):
    pane.run(f"hl diff {SANDBOX}#7")
    pane.wait(lambda s: "1 file" in s and "Loading" not in s, timeout=30)
    for _ in range(20):
        if f"#7 · src/app.rs:10 " in pane.screen():
            break
        pane.keys(["j"], settle=0.1)
    body = f"e2e line comment {STAMP}"
    pane.keys(["c", *body, "\x07"], settle=0.03)
    line = pane.wait_for("Posted the comment on src/app.rs:10", 20)
    pane.keys(["v", "j", "c", *f"e2e selection {STAMP}", "\x07"], settle=0.03)
    # Split view's row 10 holds the removed and the added line 10, so the
    # selection runs from the removed one (LEFT) to added line 11 (RIGHT).
    selection = pane.wait_for("Posted the comment on src/app.rs:10 (old)-11", 20)
    pane.keys(["m"])
    managed = pane.wait_for("✓ posted", 5)
    pane.keys(["\x1b"])
    pane.quit()
    comments = json.loads(gh("api", f"repos/{SANDBOX}/pulls/7/comments"))
    ours = [c for c in comments if STAMP in c["body"]]
    by_body = {c["body"]: c for c in ours}
    one = by_body.get(body, {})
    two = by_body.get(f"e2e selection {STAMP}", {})
    check("ctrl+g posts a line comment on #7, shown in gh api at src/app.rs:10 RIGHT",
          "Posted the comment on src/app.rs:10" in line and one.get("path") == "src/app.rs"
          and one.get("line") == 10 and one.get("side") == "RIGHT", (line[-300:], one))
    check("…and a selection as lines 10 LEFT to 11 RIGHT", "src/app.rs:10 (old)-11" in selection
          and (two.get("start_line"), two.get("start_side")) == (10, "LEFT")
          and (two.get("line"), two.get("side")) == (11, "RIGHT"), two)
    check("…marked posted in the comments list", "✓ posted" in managed, managed[-400:])
    for c in ours:
        print(f"     gh api: {c['path']} line {c.get('start_line')}..{c['line']} {c['side']} "
              f"commit {c['commit_id'][:10]} {c['body']!r} {c['html_url']}")
    for comment in ours:
        gh("api", "-X", "DELETE", f"repos/{SANDBOX}/pulls/comments/{comment['id']}")
    left = [c for c in json.loads(gh("api", f"repos/{SANDBOX}/pulls/7/comments")) if STAMP in c["body"]]
    check("…and both are deleted again", not left, left)


if __name__ == "__main__":
    main()
