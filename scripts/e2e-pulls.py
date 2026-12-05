#!/usr/bin/env python3
"""Drives `hl pr` end to end in a throwaway Rex session, against live GitHub.

Reads only: the repo view lists cli/cli (a temp git repo whose origin is
https://github.com/cli/cli), the queue view lists the logged-in account's
PRs. Creates its own session (labelled hemlock-e2e-pulls), checks what the
panes show, and destroys it. Uses a temp HEMLOCK_HOME, and puts fake pbcopy
and open first on PATH, so the clipboard and the browser are never touched.
Viewers' control sockets go where real ones do, /tmp/hemlock-<uid>, one per
block, removed when each viewer quits.

    python3 scripts/e2e-pulls.py [path/to/hemlock]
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
BIN = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/hemlock"))
SHELL = "com.superlogical.terminal.shell"
TMP = tempfile.mkdtemp(prefix="hl-e2e.", dir="/tmp")
HOME = os.path.join(TMP, "h")
REPO = os.path.join(TMP, "repo")
FAKEBIN = os.path.join(TMP, "bin")
HLBIN = os.path.join(TMP, "hl-bin")
CLIPBOARD = os.path.join(TMP, "clipboard")
OPENED = os.path.join(TMP, "opened")
PATH = f"{FAKEBIN}:{HLBIN}:{os.environ['PATH']}"
ENV = dict(os.environ, HEMLOCK_HOME=HOME, PATH=PATH)
ROW = re.compile(r"#(\d+)\s*$")
failures = []
timings = {}


def setup():
    for d in (HOME, REPO, FAKEBIN, HLBIN):
        os.makedirs(d)
    fakes = {"pbcopy": f"cat > '{CLIPBOARD}'", "open": f"echo \"$1\" >> '{OPENED}'"}
    for name, body in fakes.items():
        path = os.path.join(FAKEBIN, name)
        with open(path, "w") as f:
            f.write(f"#!/bin/sh\n{body}\n")
        os.chmod(path, 0o755)
    os.symlink(BIN, os.path.join(HLBIN, "hl"))
    os.symlink(BIN, os.path.join(HLBIN, "hemlock"))
    subprocess.run(["git", "-C", REPO, "init", "-q", "-b", "e2e"], check=True)
    subprocess.run(["git", "-C", REPO, "remote", "add", "origin", "https://github.com/cli/cli"], check=True)


def rex(method, args):
    out = subprocess.run(["rex", "api", "call", method, "-"], input=json.dumps(args),
                         capture_output=True, text=True, check=True)
    return json.loads(out.stdout) if out.stdout.strip() else {}


def write(session, block, data):
    rex("block.method", {"session_id": session, "block_id": block, "method": "write", "args": {"data": data}})


def screen(session, block):
    return subprocess.run(["rex", "capture", "-s", session, "-b", block],
                          capture_output=True, text=True).stdout


def wait_for(session, block, test, timeout=20.0):
    """The pane's screen once `test(screen)` holds, or the last screen seen."""
    deadline = time.time() + timeout
    while True:
        shown = screen(session, block)
        if test(shown) or time.time() > deadline:
            return shown
        time.sleep(0.05)


def numbers(shown):
    return {int(m.group(1)) for line in shown.splitlines() if (m := ROW.search(line))}


def gh_numbers(*args):
    out = subprocess.run(["gh", *args, "--json", "number"], capture_output=True, text=True, check=True)
    return {item["number"] for item in json.loads(out.stdout)}


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + ("" if ok else f": {detail}"))
    if not ok:
        failures.append(name)


def zsh_pane(session, path=PATH):
    zsh = ["/usr/bin/env", f"HEMLOCK_HOME={HOME}", f"PATH={path}", "PS1=e2e%# ", "/bin/zsh", "-f", "-i"]
    pane = rex("session.new_window", {"session_id": session, "layout": {"block": {
        "flavor": SHELL, "label": "zsh", "options": {"cwd": REPO, "command": zsh}}}})["block_ids"][0]
    wait_for(session, pane, lambda s: "e2e%" in s)
    return pane


def all_numbers(session, pane):
    """Every #number in the list, paging down until nothing new shows."""
    seen = numbers(screen(session, pane))
    for _ in range(20):
        write(session, pane, "\x1b[6~")
        time.sleep(0.15)
        more = numbers(screen(session, pane))
        if more <= seen:
            break
        seen |= more
    write(session, pane, "\x1b[H")
    return seen


def quit_viewer(session, pane):
    write(session, pane, "\x03")
    wait_for(session, pane, lambda s: s.rstrip().endswith("e2e%"), timeout=5)


def listed(shown):
    return bool(numbers(shown))


def main():
    setup()
    created = rex("session.create", {"label": "hemlock-e2e-pulls", "initial_windows": [
        {"window_label": "busy", "layout": {"block": {"flavor": SHELL, "label": "busy",
                                                       "options": {"cwd": REPO, "command": ["sleep", "600"]}}}}]})
    session = created["session_id"]
    busy = created["initial_windows"][0]["block_ids"][0]
    try:
        pane = zsh_pane(session)
        repo_view(session, pane)
        cached_launch(session, pane)
        placement(session, pane, busy)
        script_pane(session)
        script_children(session)
        gh_missing(session)
        lua_action(session)
    finally:
        rex("session.destroy", {"session_id": session})
    for name, seconds in timings.items():
        print(f"     {name}: {seconds:.2f}s")
    print("all passed" if not failures else f"{len(failures)} failed")
    sys.exit(1 if failures else 0)


def repo_view(session, pane):
    start = time.time()
    write(session, pane, "hl pr\r")
    first = wait_for(session, pane, lambda s: "Loading" in s or listed(s))
    timings["no cache: first frame"] = time.time() - start
    check("with no cache, the first frame says it's loading", "Loading open pull requests in cli/cli" in first,
          first[:600])
    shown = wait_for(session, pane, listed, timeout=30)
    timings["no cache: rows on screen"] = time.time() - start
    check("hl pr in a cli/cli clone lists cli/cli's open PRs", "cli/cli" in shown and listed(shown), shown[:900])
    print("     --- first rows, from the quick listing ---")
    print("\n".join("     " + line for line in shown.splitlines()[:8]))
    shown = wait_for(session, pane, lambda s: "updated just now" in s, timeout=30)
    timings["no cache: full listing"] = time.time() - start
    check("rows show CI", "✓ CI" in shown or "✗ CI" in shown or "● CI" in shown, shown)
    check("rows show review state", any(s in shown for s in ("review required", "approved", "changes requested")),
          shown)
    check("rows show size", re.search(r"\+\d+ −\d+", shown) is not None, shown)
    print("     --- repo view, first rows ---")
    print("\n".join("     " + line for line in shown.splitlines()[:16]))

    mine = all_numbers(session, pane)
    want = gh_numbers("pr", "list", "-R", "cli/cli", "--limit", "50", "--search", "sort:updated-desc")
    requested = gh_numbers("pr", "list", "-R", "cli/cli", "--search", "review-requested:@me")
    check("the PR numbers match gh pr list's 50 most recently updated, plus your review requests",
          mine == want | requested, f"only hl: {sorted(mine - want - requested)}, only gh: {sorted(want - mine)}")
    newest = gh_numbers("pr", "list", "-R", "cli/cli", "--limit", "50")
    print(f"     (plain gh pr list --limit 50, newest created first, differs by {len(newest ^ mine)} numbers)")
    threads = wait_for(session, pane, lambda s: "unresolved" in s, timeout=1)
    print(f"     ('unresolved' on the first page: {'unresolved' in threads})")

    write(session, pane, "\r")
    shown = wait_for(session, pane, lambda s: "Summary" in s and "Timeline" in s and "Branch" in s, timeout=20)
    check("enter opens the selected PR's Detail", "Summary" in shown and "Branch" in shown, shown[:600])
    write(session, pane, "q")
    shown = wait_for(session, pane, lambda s: "Filter by title" in s, timeout=5)
    check("q goes back to the list", "Filter by title" in shown, shown[:400])
    write(session, pane, "\x0f")
    time.sleep(0.5)
    opened = open(OPENED).read().split() if os.path.exists(OPENED) else []
    check("^o opens the selected PR in the browser", len(opened) == 1 and "/cli/cli/pull/" in opened[0], opened)
    write(session, pane, "\x19")
    deadline = time.time() + 3
    clip = ""
    while not clip and time.time() < deadline:
        time.sleep(0.1)
        clip = open(CLIPBOARD).read() if os.path.exists(CLIPBOARD) else ""
    check("^y copies the PR's link", clip == (opened[0] if opened else None), clip)
    shown = wait_for(session, pane, lambda s: "Copied link" in s, timeout=2)
    check("the status bar says what was copied", "Copied link" in shown, shown[-300:])

    write(session, pane, "\x1b[C")
    shown = wait_for(session, pane, lambda s: listed(s) and "comment" in s or "No open issues" in s)
    issues = all_numbers(session, pane)
    want = gh_numbers("issue", "list", "-R", "cli/cli", "--limit", "50", "--search", "sort:updated-desc")
    check("→ shows cli/cli's open issues", issues == want,
          f"only hl: {sorted(issues - want)}, only gh: {sorted(want - issues)}")
    write(session, pane, "\x1b[D\t")
    shown = wait_for(session, pane, lambda s: "◆" in s, timeout=30)
    check("tab shows closed and merged PRs", "◆" in shown and listed(shown), shown[:900])
    closed = all_numbers(session, pane)
    want = gh_numbers("pr", "list", "-R", "cli/cli", "--state", "closed", "--limit", "50",
                      "--search", "sort:updated-desc")
    merged = gh_numbers("pr", "list", "-R", "cli/cli", "--state", "merged", "--limit", "50",
                        "--search", "sort:updated-desc")
    check("the closed PRs are closed or merged ones from gh", closed and closed <= want | merged,
          sorted(closed - want - merged))
    write(session, pane, "\t")

    start = time.time()
    write(session, pane, "\x14")
    shown = wait_for(session, pane, lambda s: "Your queue" in s and ("updated" in s or "No open" in s), timeout=30)
    timings["queue view: loaded"] = time.time() - start
    check("^t loads the queue view for the logged-in account",
          "Your queue" in shown and "error" not in shown.lower(), shown[:900])
    print("     --- queue view ---")
    print("\n".join("     " + line for line in shown.splitlines()[:10]))
    write(session, pane, "\x14")
    for c in "zzzq":
        write(session, pane, c)
    shown = wait_for(session, pane, lambda s: "Nothing matches" in s, timeout=3)
    check("typing filters the rows", "Nothing matches “zzzq”." in shown, shown[:600])
    write(session, pane, "\x15")
    quit_viewer(session, pane)
    write(session, pane, "clear\r")


def cached_launch(session, pane):
    start = time.time()
    write(session, pane, "hl pr\r")
    shown = wait_for(session, pane, listed)
    timings["cache: rows on screen"] = time.time() - start
    check("a second launch paints from the cache first", listed(shown) and "refreshing" in shown, shown[-400:])
    shown = wait_for(session, pane, lambda s: "updated just now" in s, timeout=30)
    timings["cache: refreshed"] = time.time() - start
    check("then refreshes", "updated just now" in shown, shown[-300:])
    quit_viewer(session, pane)


def blocks(session):
    return rex("session.list_blocks", {"session_id": session})["blocks"]


def place(session, block, extra=None):
    return subprocess.run([BIN, "rex", "place", block, "hemlock:pulls", "--session", session, "--", "pr"],
                          env=dict(ENV, **(extra or {})), capture_output=True, text=True)


def placement(session, idle, busy):
    before = len(blocks(session))
    result = place(session, idle)
    shown = wait_for(session, idle, listed)
    fg = rex("block.method", {"session_id": session, "block_id": idle, "method": "process", "args": {}})
    check("place types hemlock pr into an idle shell, not hl, when hemlock on PATH is this binary",
          result.returncode == 0 and fg["foreground"]["argv0"] == "hemlock", (result.stderr, fg["foreground"]))
    check("…which then shows the list", "cli/cli" in shown and listed(shown), shown[:400])
    check("…and opens no new pane", len(blocks(session)) == before)

    for c in "zzzq":
        write(session, idle, c)
    wait_for(session, idle, lambda s: "Nothing matches" in s, timeout=3)
    result = place(session, idle)
    shown = wait_for(session, idle, lambda s: listed(s), timeout=5)
    fg = rex("block.method", {"session_id": session, "block_id": idle, "method": "process", "args": {}})
    check("place switches a running viewer in place over its socket",
          result.returncode == 0 and listed(shown) and "Nothing matches" not in shown
          and fg["foreground"]["name"] in ("hl", "hemlock") and len(blocks(session)) == before,
          (result.stderr, shown[:400], fg["foreground"]["name"]))
    socket = os.path.join(os.path.realpath("/tmp"), f"hemlock-{os.geteuid()}", idle + ".sock")
    check("the viewer listens on its control socket", os.path.exists(socket), socket)
    split_beside_viewer(session, idle)
    quit_viewer(session, idle)
    check("the socket is removed when the viewer quits", not os.path.exists(socket))

    result = place(session, busy)
    time.sleep(1.0)
    after = blocks(session)
    split = [b for b in after if b.get("label") == "hemlock:pulls"]
    check("place splits a busy pane", result.returncode == 0 and len(split) == 1, (result.stderr, after))
    if split:
        shown = wait_for(session, split[0]["block_id"], listed)
        check("…and the split shows the list from the pane's directory", "cli/cli" in shown and listed(shown),
              shown[:400])
        view = rex("session.view", {"session_id": session})
        focused = [w["focused_block_id"] for w in view["windows"]]
        check("…focused", split[0]["block_id"] in focused, focused)
        write(session, split[0]["block_id"], "\x03")


def labelled(session):
    return [b["block_id"] for b in blocks(session) if b.get("label") == "hemlock:pulls"]


def close(session, block):
    write(session, block, "\x03")
    deadline = time.time() + 5
    while block in labelled(session) and time.time() < deadline:
        time.sleep(0.05)


def split_beside_viewer(session, viewer):
    """With open = "split", place leaves a running viewer alone."""
    for c in "zzzq":
        write(session, viewer, c)
    shown = wait_for(session, viewer, lambda s: "Nothing matches" in s, timeout=3)
    config = os.path.join(HOME, "config.toml")
    with open(config, "w") as f:
        f.write('[pulls]\nopen = "split"\n')
    before = blocks(session)
    result = place(session, viewer)
    time.sleep(1.0)
    new = [b["block_id"] for b in blocks(session) if b not in before]
    check('with open = "split" and a viewer in the pane, place opens exactly one new pane',
          result.returncode == 0 and len(new) == 1, (result.stderr, new))
    check("…and leaves the viewer's screen unchanged", screen(session, viewer) == shown,
          screen(session, viewer)[:400])
    os.remove(config)
    for block in new:
        close(session, block)
    write(session, viewer, "\x1b")


def script_pane(session):
    """A shell running a script that waits on `read -p` is busy."""
    answer = os.path.join(TMP, "answer")
    script = os.path.join(TMP, "deploy.sh")
    with open(script, "w") as f:
        f.write(f'read -p "Deploy? " reply\necho "$reply" > {answer}\nsleep 600\n')
    pane = rex("session.new_window", {"session_id": session, "layout": {"block": {
        "flavor": SHELL, "label": "deploy", "options": {"cwd": REPO, "command": ["bash", script]}}}})["block_ids"][0]
    shown = wait_for(session, pane, lambda s: "Deploy?" in s, timeout=5)
    fg = rex("block.method", {"session_id": session, "block_id": pane, "method": "process", "args": {}})
    before = labelled(session)
    result = place(session, pane)
    time.sleep(1.0)
    new = [b for b in labelled(session) if b not in before]
    check("a script waiting on read -p gets nothing typed into it",
          result.returncode == 0 and not os.path.exists(answer) and screen(session, pane) == shown,
          (result.stderr, fg["foreground"], screen(session, pane)[:200]))
    check("…and place splits beside it instead", len(new) == 1, new)
    for block in new:
        close(session, block)


RAW_AGENT = r"""
import os, sys, tty
log = sys.argv[1]
os.write(1, b"\x1b]7501;state=idle:app=claude-code\x1b\\agent ready\r\n")
tty.setraw(0)
with open(log, "ab", buffering=0) as out:
    while data := os.read(0, 65536):
        out.write(data)
"""


PICKER = r"""
import os, sys, tty
sys.stderr.write("picker> ")
sys.stderr.flush()
tty.setraw(0)
data = os.read(0, 65536)
with open(sys.argv[1], "ab") as out:
    out.write(data)
print("picked")
"""


def command_pane(session, argv):
    """A pane whose command Rex starts with no shell of the user's around it."""
    return rex("session.new_window", {"session_id": session, "layout": {"block": {
        "flavor": SHELL, "label": "command", "options": {"cwd": REPO, "command": argv}}}})["block_ids"][0]


def typed_into_zsh(command):
    def pane(session):
        pane = zsh_pane(session)
        write(session, pane, command)
        return pane
    return pane


def script_children(session):
    """A shell reads keys the way a prompt does while its line editor, or a
    child in raw mode, has the terminal: a script's `read -e`, an agent a
    wrapper started without exec, a picker the pane's own zsh runs in a
    command substitution (as fzf's key bindings do). Typed at zsh's prompt
    or run as the pane's own command, all are busy; the pane's own zsh at
    its prompt isn't. With COMMAND_MODE=legacy in the environment, macOS
    `ps -g` takes no argument and lists only the leader, so place must not
    pass it on."""
    answer = os.path.join(TMP, "answer-read-e")
    agent = os.path.join(TMP, "raw_agent.py")
    log = os.path.join(TMP, "raw_agent")
    picker = os.path.join(TMP, "picker.py")
    picked = os.path.join(TMP, "picker.log")
    picked_legacy = os.path.join(TMP, "picker-legacy.log")
    for path, body in ((agent, RAW_AGENT), (picker, PICKER)):
        with open(path, "w") as f:
            f.write(body)
    read_e = f'read -e -p "deploy to? " x; echo "$x" > {answer}; sleep 600'
    no_answer = lambda: not os.path.exists(answer)

    def agent_read_nothing(log):
        return lambda: not os.path.exists(log) or open(log, "rb").read() == b""
    cases = [
        ("bash -c 'read -e' typed at zsh's prompt", typed_into_zsh(f"bash -c '{read_e}'\r"), "deploy to?",
         no_answer),
        ("an agent a wrapper typed at zsh's prompt runs without exec", typed_into_zsh(
            f"sh -c '{sys.executable} {agent} {log}.typed; true'\r"), "agent ready",
         agent_read_nothing(f"{log}.typed")),
        ("a pane whose command is bash -c 'read -e'",
         lambda s: command_pane(s, ["/bin/bash", "-c", read_e]), "deploy to?", no_answer),
        ("a pane whose command is a wrapper running an agent without exec",
         lambda s: command_pane(s, ["/bin/bash", "-c", f"{sys.executable} {agent} {log}.command; true"]),
         "agent ready", agent_read_nothing(f"{log}.command")),
        ("a picker the pane's own zsh runs in $(…)", typed_into_zsh(
            f"x=$({sys.executable} {picker} {picked}); echo $x\r"), "picker>",
         lambda: not os.path.exists(picked)),
        ("a picker the pane's own zsh runs in $(…), placed with COMMAND_MODE=legacy", typed_into_zsh(
            f"x=$({sys.executable} {picker} {picked_legacy}); echo $x\r"), "picker>",
         lambda: not os.path.exists(picked_legacy), {"COMMAND_MODE": "legacy"}),
    ]
    for name, make, ready, untouched, *extra in cases:
        if os.path.exists(answer):
            os.remove(answer)
        pane = make(session)
        shown = wait_for(session, pane, lambda s: ready in s, timeout=5)
        before = labelled(session)
        result = place(session, pane, *extra)
        time.sleep(1.0)
        new = [b for b in labelled(session) if b not in before]
        # The split narrows the pane, which rewraps long lines.
        unwrapped = lambda text: "".join(text.split())
        check(f"{name} gets nothing typed into it",
              result.returncode == 0 and untouched() and unwrapped(screen(session, pane)) == unwrapped(shown),
              (result.stderr, screen(session, pane)[-300:]))
        check("…and place splits beside it instead", len(new) == 1, new)
        for block in new:
            close(session, block)


def gh_missing(session):
    path = ":".join(p for p in PATH.split(":") if not os.path.exists(os.path.join(p, "gh")))
    pane = zsh_pane(session, path)
    subprocess.run(["rm", "-rf", os.path.join(HOME, "cache")], check=True)
    write(session, pane, "hl pr\r")
    shown = wait_for(session, pane, lambda s: "isn't installed" in s, timeout=10)
    check("without gh, the list says to install it", "gh isn't installed; install it with: brew install gh" in shown,
          shown[:600])
    quit_viewer(session, pane)


def lua_action(session):
    """Runs the installed Lua action with `rex do`, which runs place."""
    rex_dir = os.path.join(TMP, "rex")
    os.makedirs(rex_dir)
    env = dict(ENV, REX_CONFIG=os.path.join(rex_dir, "init.lua"))
    subprocess.run([BIN, "rex", "install", "--no-reload"], env=env, check=True, capture_output=True)
    plugin = os.path.join(rex_dir, "plugins/hemlock")
    script = os.path.join(TMP, "pulls.lua")
    with open(script, "w") as f:
        f.write(f'dofile({json.dumps(plugin + "/init.lua")}).setup({{ bin = {json.dumps(BIN)}, dir = {json.dumps(plugin)} }})\n'
                'local _, err = rex.invoke("hemlock_pulls_open")\n'
                'if err then error(err, 0) end\n')
    pane = zsh_pane(session)
    run = subprocess.run(["rex", "do", "-s", session, "-b", pane, script], env=env, capture_output=True, text=True)
    shown = wait_for(session, pane, listed)
    check("the ⇧⌘G action opens the list in an idle pane", run.returncode == 0 and listed(shown),
          (run.stderr, shown[:400]))
    quit_viewer(session, pane)
    shown = screen(session, pane)
    check("…by typing hemlock pr at its prompt, not hl, as the hemlock on its PATH is this binary",
          "e2e% hemlock pr" in shown, shown[-400:])
    # A bin whose place fails, as one would with no Rex to call back.
    failing = os.path.join(TMP, "hemlock-failing-place")
    with open(failing, "w") as f:
        f.write(f'#!/bin/sh\n[ "$2" = place ] && {{ echo "Error: no rex to call" >&2; exit 1; }}\nexec "{BIN}" "$@"\n')
    os.chmod(failing, 0o755)
    with open(script, "w") as f:
        f.write(f'dofile({json.dumps(plugin + "/init.lua")}).setup({{ bin = {json.dumps(failing)}, dir = {json.dumps(plugin)} }})\n'
                'local _, err = rex.invoke("hemlock_pulls_open")\n'
                'if err then error(err, 0) end\n')
    run = subprocess.run(["rex", "do", "-s", session, "-b", pane, script], env=env, capture_output=True, text=True)
    check("…and when place fails, the action reports why instead of doing nothing",
          run.returncode != 0 and "couldn't open pull requests: no rex to call" in run.stderr,
          (run.returncode, run.stderr))


if __name__ == "__main__":
    main()
