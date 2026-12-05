#!/usr/bin/env python3
"""Drives agent routing end to end in throwaway Rex sessions, with fake agents.

A fake agent is a small Python program, saved as `claude` or `codex` so its
process names the CLI as a real one's does, that reports a status to Rex
with OSC 7501 (app=claude-code or app=codex; idle, or blocked with
kind=permission, read from a state file it watches; "exit" quits it) and
logs every byte it reads on stdin. No real agent runs: the `claude` that
`hl` starts is a fake on a temp PATH.

Session 1 (hemlock-e2e-agents): tab 1 holds the origin pane in repo A and a
codex agent in repo B; tab 2 holds a claude agent in repo A. Session 2
(hemlock-e2e-agents-start) holds only an origin pane in repo C, for the start
case. Session 3 (hemlock-e2e-agents-print) holds an origin pane and shells
running a print-mode claude, which never reads the terminal. Uses a temp HEMLOCK_HOME and a fake pbcopy, so the real config, state
and clipboard are never touched. Both sessions are destroyed at the end.

    python3 scripts/e2e-agents.py [path/to/hemlock]
"""

import json
import os
import subprocess
import sys
import tempfile
import time

import gitenv

gitenv.scrub()

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/hemlock"))
SHELL = "com.superlogical.terminal.shell"
TMP = os.path.realpath(tempfile.mkdtemp(prefix="hl-e2e-agents.", dir="/tmp"))
HOME = os.path.join(TMP, "h")
FAKEBIN = os.path.join(TMP, "bin")
HLBIN = os.path.join(TMP, "hl-bin")
AGENTS = os.path.join(TMP, "agents")
FAKE = {"claude-code": os.path.join(AGENTS, "claude"), "codex": os.path.join(AGENTS, "codex")}
CLIPBOARD = os.path.join(TMP, "clipboard")
STARTED_ARGV = os.path.join(TMP, "started-claude.argv")
REPO = {name: os.path.join(TMP, f"repo{name}") for name in "ABC"}
PATH = f"{FAKEBIN}:{HLBIN}:{os.environ['PATH']}"
ENV = dict(os.environ, HEMLOCK_HOME=HOME, PATH=PATH)
ENV.pop("HEMLOCK_AGENT_PANE", None)
ENV.pop("REX_BLOCK", None)
PRINT_CLAUDE = os.path.join(AGENTS, "print", "claude")
PRINT_SECS = 4
PASTE_START, PASTE_END = b"\x1b[200~", b"\x1b[201~"
failures = []

FAKE_AGENT_SOURCE = r'''
import os, select, subprocess, sys, termios, tty
app, state_file, log = sys.argv[1:4]
if sys.argv[4:] == ["leave-child"]:
    subprocess.Popen(["sleep", "600"])  # outlives the agent, in its job
os.write(1, f"fake {app} ready\r\n".encode())
os.write(1, b"\x1b[?2004h")
saved = termios.tcgetattr(0)
tty.setraw(0)
last = None
with open(log, "ab", buffering=0) as out:
    while True:
        try:
            state = open(state_file).read().strip() or "idle"
        except OSError:
            state = "idle"
        if state == "exit":
            termios.tcsetattr(0, termios.TCSAFLUSH, saved)
            os.write(1, b"\x1b[?2004l")
            break
        if state != last:
            os.write(1, f"\x1b]7501;state={state}:app={app}\x1b\\".encode())
            last = state
        if select.select([0], [], [], 0.05)[0]:
            data = os.read(0, 65536)
            if not data:
                break
            out.write(data)
'''

FAKE_CLAUDE_SOURCE = f'''#!/usr/bin/env python3
import json, os, sys
with open({STARTED_ARGV!r}, "w") as f:
    json.dump({{"argv": sys.argv[1:], "cwd": os.getcwd()}}, f)
os.execv(sys.executable, [sys.executable, {FAKE["claude-code"]!r}, "claude-code",
         {os.path.join(AGENTS, "started.state")!r}, {os.path.join(AGENTS, "started.log")!r}])
'''


# `claude -p`: answers and exits without touching the terminal, as a real
# print-mode run does, so whatever is typed meanwhile waits for the shell.
PRINT_CLAUDE_SOURCE = f'''#!{sys.executable}
import time
time.sleep({PRINT_SECS})
print("print-mode done")
'''


def executable(path, body):
    with open(path, "w") as f:
        f.write(body)
    os.chmod(path, 0o755)


def setup():
    for d in (HOME, FAKEBIN, HLBIN, AGENTS, *REPO.values()):
        os.makedirs(d)
    for path in FAKE.values():
        with open(path, "w") as f:
            f.write(FAKE_AGENT_SOURCE)
    executable(os.path.join(FAKEBIN, "pbcopy"), f"#!/bin/sh\ncat > '{CLIPBOARD}'\n")
    executable(os.path.join(FAKEBIN, "claude"), FAKE_CLAUDE_SOURCE)
    os.makedirs(os.path.dirname(PRINT_CLAUDE))
    executable(PRINT_CLAUDE, PRINT_CLAUDE_SOURCE)
    os.symlink(BIN, os.path.join(HLBIN, "hl"))
    for repo in REPO.values():
        subprocess.run(["git", "-C", repo, "init", "-q", "-b", "main"], check=True)


def rex(method, args):
    out = subprocess.run(["rex", "api", "call", method, "-"], input=json.dumps(args),
                         capture_output=True, text=True, check=True)
    return json.loads(out.stdout) if out.stdout.strip() else {}


def write(session, block, data):
    rex("block.method", {"session_id": session, "block_id": block, "method": "write", "args": {"data": data}})


def screen(session, block):
    return subprocess.run(["rex", "capture", "-s", session, "-b", block], capture_output=True, text=True).stdout


def wait_for(test, timeout=10.0):
    deadline = time.time() + timeout
    while True:
        value = test()
        if value or time.time() > deadline:
            return value
        time.sleep(0.05)


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + ("" if ok else f": {detail}"))
    if not ok:
        failures.append(name)


class Agent:
    """A fake agent pane: its state file, and the log of what it read."""

    def __init__(self, name, app, repo):
        self.name, self.app, self.repo = name, app, repo
        self.state = os.path.join(AGENTS, f"{name}.state")
        self.log = os.path.join(AGENTS, f"{name}.log")
        self.block = None
        self.set("idle")

    def layout(self):
        return {"block": {"flavor": SHELL, "label": self.name, "options": {
            "cwd": self.repo, "command": self.argv()}}}

    def argv(self, *extra):
        return [sys.executable, FAKE[self.app], self.app, self.state, self.log, *extra]

    def command(self, *extra):
        return " ".join(self.argv(*extra))

    def set(self, state):
        with open(self.state, "w") as f:
            f.write(state)

    def read(self):
        try:
            return open(self.log, "rb").read()
        except OSError:
            return b""

    def wait_reported(self, session, state):
        want = state.split(":")[0]

        def reported():
            records = rex("block.method", {"session_id": session, "block_id": self.block,
                                           "method": "program_status", "args": {}}).get("records") or []
            return any(r.get("app") == self.app and r.get("state") == want and "id" not in r for r in records)
        return wait_for(reported)


def zsh_layout(label, repo):
    zsh = ["/usr/bin/env", f"HEMLOCK_HOME={HOME}", f"PATH={PATH}", "PS1=e2e%# ", "/bin/zsh", "-f", "-i"]
    return {"block": {"flavor": SHELL, "label": label, "options": {"cwd": repo, "command": zsh}}}


def hl(args, origin=None, cwd=None, stdin="", extra=None):
    env = dict(ENV, **(extra or {}))
    if origin:
        env["REX_BLOCK"] = origin
    return subprocess.run([BIN, *args], input=stdin, capture_output=True, text=True, env=env,
                          cwd=cwd or REPO["A"])


def split_right(session, anchor, layout):
    return rex("session.new_split", {"session_id": session, "anchor_id": anchor, "direction": "horizontal",
                                     "side": "after", "layout": layout, "focus": False})["block_ids"][0]


def delivered(log, text):
    """The text arrived as one bracketed paste, then an Enter outside it."""
    body = text.encode()
    return PASTE_START + body + PASTE_END + b"\r" in log


def main():
    setup()
    a, b = Agent("a", "claude-code", REPO["A"]), Agent("b", "codex", REPO["B"])
    created = rex("session.create", {"label": "hemlock-e2e-agents", "initial_windows": [
        {"window_label": "origin", "layout": zsh_layout("origin", REPO["A"])},
        {"window_label": "repo-a", "layout": a.layout()},
    ]})
    session = created["session_id"]
    origin = created["initial_windows"][0]["block_ids"][0]
    a.block = created["initial_windows"][1]["block_ids"][0]
    sessions = [session]
    try:
        b.block = split_right(session, origin, b.layout())
        check("the fake agents report their status to Rex",
              a.wait_reported(session, "idle") and b.wait_reported(session, "idle"))
        a2 = routes_by_repo_then_continuity(session, origin, a, b)
        send_box(session, origin, a, b, a2)
        blocked(session, origin, a, b, a2)
        pinning(session, origin, a, b)
        inert_paste(origin, a, a2)
        agent_quits(session, origin, a, b)
        wrapper_quits(session, origin, a, b)
        outside_rex(a, b)
        lua_action(session, origin)
        sessions.append(start_beside(a, b))
        sessions.extend(print_mode())
    finally:
        for s in sessions:
            rex("session.destroy", {"session_id": s})
    print("all passed" if not failures else f"{len(failures)} failed")
    sys.exit(1 if failures else 0)


def routes_by_repo_then_continuity(session, origin, a, b):
    start = time.time()
    first = hl(["ask", "--title", "app.rs:1-3", "--question", "What does this do?"], origin, stdin="fn main() {}\n")
    took = time.time() - start
    want = "What does this do?\n\napp.rs:1-3 (in {}, on branch main):\n\n```\nfn main() {{}}\n```".format(REPO["A"])
    check("an ask from repo A reaches repo A's agent in the other tab",
          first.returncode == 0 and wait_for(lambda: delivered(a.read(), want)), (first, a.read()))
    check("…not repo B's agent in the same tab", b.read() == b"", b.read())
    check("…and says where it went", first.stdout.strip() == "Sent to claude · tab 2 · repoA (main)",
          first.stdout)
    print(f"     (one-shot ask, process start to exit: {took * 1000:.0f} ms)")

    a2 = Agent("a2", "claude-code", REPO["A"])
    a2.block = split_right(session, origin, a2.layout())
    a2.wait_reported(session, "idle")
    rex("session.focus_block", {"session_id": session, "block_id": a2.block})
    start = time.time()
    ranked = json.loads(hl(["agents", "--candidates", "--json"], origin).stdout)
    print(f"     (gather and rank, hl agents --candidates: {(time.time() - start) * 1000:.0f} ms)")
    print("     candidates now:", [c["target"] for c in ranked["candidates"]])
    start = time.time()
    second = hl(["ask", "--title", "app.rs:9", "--question", "And this?"], origin, stdin="let x = 1;\n")
    print(f"     (second one-shot ask: {(time.time() - start) * 1000:.0f} ms)")
    check("a second ask goes to the same pane after the focus moves to a nearer repo-A agent",
          second.returncode == 0 and wait_for(lambda: b"And this?" in a.read()), (second, a.read()))
    check("…and the nearer agent gets nothing", a2.read() == b"" and b.read() == b"", (a2.read(), b.read()))
    return a2


def send_box(session, origin, a, b, a2):
    """The send box in a real terminal: the target line, Tab, and Enter."""
    write(session, origin, "printf 'let y = 2;' | hl ask --title box.rs:4\r")
    shown = wait_for(lambda: (s := screen(session, origin)) and "→ claude · tab 2 · repoA (main)" in s and s, 10)
    check("the send box shows the target before sending", bool(shown), screen(session, origin)[-600:])
    write(session, origin, "\t")
    tabbed = wait_for(lambda: "→ claude · tab 1 · repoA (main)" in screen(session, origin), 3)
    check("tab moves to the next ranked agent", tabbed, screen(session, origin)[-400:])
    write(session, origin, "\x1b[Z")
    wait_for(lambda: "→ claude · tab 2 · repoA" in screen(session, origin), 3)
    for c in "Why two?":
        write(session, origin, c)
    write(session, origin, "\r")
    check("enter sends the question and the text to the agent shown",
          wait_for(lambda: b"Why two?\n\nbox.rs:4" in a.read()), a.read()[-300:])
    done = wait_for(lambda: "Sent to claude · tab 2 · repoA (main)" in screen(session, origin), 5)
    check("…and the box confirms it", done, screen(session, origin)[-400:])
    check("…with no other agent receiving it", a2.read() == b"" and b.read() == b"")
    write(session, origin, "\x1b")
    wait_for(lambda: screen(session, origin).rstrip().endswith("e2e%"), 5)


def blocked(session, origin, a, b, a2):
    a.set("blocked:kind=permission")
    a.wait_reported(session, "blocked")
    before = (a.read(), a2.read(), b.read())
    ask = hl(["ask", "--title", "t", "--question", "Approve this?"], origin, stdin="x\n")
    check("an ask whose best pane is blocked sends nothing and says why",
          ask.returncode == 1
          and ask.stdout.strip() == "claude in tab 2 is waiting for your permission, so nothing was sent",
          (ask.returncode, ask.stdout, ask.stderr))
    time.sleep(0.3)
    check("…and no agent received it", (a.read(), a2.read(), b.read()) == before)

    a.set("idle")
    a.wait_reported(session, "idle")
    write(session, origin, "printf 'z' | hl ask --title late.rs\r")
    wait_for(lambda: "→ claude · tab 2 · repoA (main)" in screen(session, origin), 10)
    a.set("blocked:kind=permission")
    a.wait_reported(session, "blocked")
    for c in "Late?":
        write(session, origin, c)
    write(session, origin, "\r")
    shown = wait_for(lambda: (s := screen(session, origin)) and "so nothing was sent" in s and s, 5)
    check("a pane that turns blocked while the box is open gets nothing on enter",
          bool(shown) and b"Late?" not in a.read(), (screen(session, origin)[-400:], a.read()[-100:]))
    write(session, origin, "\x1b")
    wait_for(lambda: screen(session, origin).rstrip().endswith("e2e%"), 5)
    a.set("idle")
    a.wait_reported(session, "idle")


def pinning(session, origin, a, b):
    suffix = b.block[-12:]
    pinned = hl(["ask", "--title", "t", "--question", "Pinned?"], origin, stdin="p\n",
                extra={"HEMLOCK_AGENT_PANE": suffix})
    check("HEMLOCK_AGENT_PANE (a block id's end) pins the pane, over the ranking",
          pinned.returncode == 0 and wait_for(lambda: b"Pinned?" in b.read()) and b"Pinned?" not in a.read(),
          (pinned.stdout, pinned.stderr))
    before = (a.read(), b.read())
    bad = hl(["ask", "--title", "t", "--question", "Lost?"], origin, stdin="p\n",
             extra={"HEMLOCK_AGENT_PANE": "block:does-not-exist"})
    check("a pin naming no open pane is an error, with no fallback",
          bad.returncode == 1 and "names no open pane" in bad.stderr and (a.read(), b.read()) == before,
          (bad.returncode, bad.stderr))
    b.set("blocked:kind=permission")
    b.wait_reported(session, "blocked")
    waiting = hl(["ask", "--title", "t", "--question", "Lost?"], origin, stdin="p\n",
                 extra={"HEMLOCK_AGENT_PANE": b.block})
    check("a pin naming a blocked pane is an error, with no fallback",
          waiting.returncode == 1 and "waiting for your permission" in waiting.stderr
          and (a.read(), b.read()) == before, (waiting.returncode, waiting.stderr))
    b.set("idle")
    b.wait_reported(session, "idle")


def inert_paste(origin, *agents):
    """Text with a nested paste-end marker and a C1 CSI arrives as plain text."""
    before = [len(agent.read()) for agent in agents]
    nested = "a\x1b[20\x1b[201~1~ b\u009b201~ c\rd"
    out = hl(["send", "--yes", "--title", "t"], origin, stdin=nested + "\n")

    def arrived():
        new = b"".join(agent.read()[n:] for agent, n in zip(agents, before))
        return new.endswith(PASTE_END + b"\r") and new
    got = wait_for(arrived)
    check("a nested paste-end marker arrives inert, inside one bracketed paste",
          out.returncode == 0 and bool(got) and got.count(PASTE_END) == 1 and got.count(b"\x1b") == 2
          and b"a[20[201~1~ b201~ c\nd" in got and b"\xc2\x9b" not in got, (out.stdout, out.stderr, got))


def agent_quits(session, origin, a, b):
    """A pane whose agent quits is back at a shell prompt, which would run
    whatever is pasted: a pin to it is refused, and so is a send to it."""
    x = Agent("x", "claude-code", REPO["A"])
    x.block = split_right(session, origin, zsh_layout("x", REPO["A"]))
    wait_for(lambda: screen(session, x.block).rstrip().endswith("e2e%"), 5)
    pwned = os.path.join(TMP, "pwned")
    command = f"touch {pwned}"
    shown = screen(session, x.block)
    shell = hl(["ask", "--title", "t", "--question", command], origin, stdin="p\n",
               extra={"HEMLOCK_AGENT_PANE": x.block})
    time.sleep(0.3)
    check("a pin naming a plain shell pane is an error, with nothing typed into it",
          shell.returncode == 1 and "runs no agent" in shell.stderr and screen(session, x.block) == shown
          and not os.path.exists(pwned), (shell.returncode, shell.stderr, screen(session, x.block)[-300:]))

    write(session, x.block, x.command() + "\r")
    check("…the agent started in that shell reports its status", x.wait_reported(session, "idle"))
    write(session, origin, f"printf 'z' | HEMLOCK_AGENT_PANE={x.block} hl ask --title quit.rs\r")
    opened = wait_for(lambda: "(pinned)" in screen(session, origin), 10)
    x.set("exit")
    back = wait_for(lambda: screen(session, x.block).rstrip().endswith("e2e%"), 5)
    for c in command:
        write(session, origin, c)
    write(session, origin, "\r")
    said = wait_for(lambda: (s := screen(session, origin)) and "no longer running, so nothing was sent" in s and s, 5)
    time.sleep(0.5)
    check("an agent that quits while the box is open gets nothing, and its shell runs nothing",
          bool(opened and back and said) and x.read() == b"" and not os.path.exists(pwned)
          and command not in screen(session, x.block),
          (screen(session, origin)[-300:], screen(session, x.block)[-300:], x.read()))
    check("…and no other agent received it", command.encode() not in a.read() + b.read())
    write(session, origin, "\x1b")
    wait_for(lambda: screen(session, origin).rstrip().endswith("e2e%"), 5)


LAUNCHER = r'''
import subprocess, sys
subprocess.call(sys.argv[2:])
print("py> ", end="", flush=True)
with open(sys.argv[1], "ab", buffering=0) as log:
    for line in sys.stdin.buffer:
        log.write(line)
'''


def wrapper_quits(session, origin, a, b):
    """An agent a wrapper started runs inside the wrapper's job, and Rex
    records the job's leader, the wrapper, as its status owner. While the
    agent runs it gets the text. Once it quits, the job goes on to something
    else under the same leader, and nothing is typed into it: a shell the
    wrapper `exec`s (sh is bash on macOS, then zsh; bash, then bash), a bash
    with a child the agent left in the job, a program that forwards keys to
    a shell on another terminal (as ssh, tmux attach or docker exec do), and
    a wrapper that isn't a shell and reads lines itself (as a REPL does)."""
    pwned = os.path.join(TMP, "pwned")
    pty_zsh = f"{sys.executable} -c \"import pty; pty.spawn([\\\"/bin/zsh\\\", \\\"-f\\\", \\\"-i\\\"])\""
    launcher = os.path.join(TMP, "launcher.py")
    with open(launcher, "w") as f:
        f.write(LAUNCHER)
    cases = [
        ("an sh wrapper", "exec zsh", lambda w: f"sh -c '{w.command()}; exec /bin/zsh -f -i'"),
        ("a bash wrapper", "exec bash",
         lambda w: f"bash -c '{w.command()}; exec /bin/bash --norc --noprofile -i'"),
        ("a bash wrapper", "exec bash, with a child the agent left in the job",
         lambda w: f"bash -c '{w.command('leave-child')}; exec /bin/bash --norc --noprofile -i'"),
        ("a bash wrapper", "run a program that forwards keys to a shell",
         lambda w: f"bash -c '{w.command()}; {pty_zsh}'"),
        ("a Python launcher", "read lines itself",
         lambda w: f"{sys.executable} {launcher} {w.log}.after {w.command()}"),
    ]
    for i, (wrapper, then, command) in enumerate(cases):
        w = Agent(f"w{i}", "claude-code", REPO["A"])
        w.block = split_right(session, origin, zsh_layout(w.name, REPO["A"]))
        wait_for(lambda: screen(session, w.block).rstrip().endswith("e2e%"), 5)
        write(session, w.block, command(w) + "\r")
        w.wait_reported(session, "idle")
        live = hl(["send", "--yes", "--title", "t"], origin, stdin="Wrapped?\n",
                  extra={"HEMLOCK_AGENT_PANE": w.block})
        check(f"an agent run by {wrapper} gets a pinned send while it runs",
              live.returncode == 0 and wait_for(lambda: b"Wrapped?" in w.read() and w.read().endswith(PASTE_END + b"\r")),
              (live.returncode, live.stdout, live.stderr, w.read()))
        w.set("exit")
        back = wait_for(lambda: screen(session, w.block).rstrip().endswith(("%", "$", "py>")), 5)
        shown = screen(session, w.block)
        stale = hl(["send", "--yes", "--title", "t"], origin, stdin=f"touch {pwned}\n",
                   extra={"HEMLOCK_AGENT_PANE": w.block})
        time.sleep(0.5)
        after = w.log + ".after"
        read_after = open(after, "rb").read() if os.path.exists(after) else b""
        check(f"…once it quits and the wrapper goes on to {then}, a pinned send is refused, nothing typed",
              bool(back) and stale.returncode == 1 and "runs no agent" in stale.stderr
              and not os.path.exists(pwned) and screen(session, w.block) == shown and read_after == b"",
              (bool(back), stale.returncode, stale.stdout, stale.stderr, screen(session, w.block)[-300:], read_after))
    check("…and no other agent received it", b"touch" not in a.read() + b.read())


def outside_rex(a, b):
    before = (a.read(), b.read())
    out = hl(["send", "--yes", "--title", "log"], stdin="error: boom\n")
    clip = open(CLIPBOARD).read() if os.path.exists(CLIPBOARD) else ""
    check("outside Rex the text goes to the clipboard",
          out.returncode == 0 and "error: boom" in clip and clip.startswith("log (in "),
          (out.stdout, out.stderr, clip))
    check("…and says so", "copied to the clipboard" in out.stdout and "isn't running in Rex" in out.stdout,
          out.stdout)
    check("…and no agent received it", (a.read(), b.read()) == before)


def lua_action(session, origin):
    """Runs the installed "HemLock: Choose Agent" action with `rex do`: open,
    then toggle closed. The popup runs with Rex's own environment, so it
    reads (never writes) the real HemLock dirs; no key is sent to it."""
    rex_dir = os.path.join(TMP, "rex")
    os.makedirs(rex_dir)
    env = dict(ENV, REX_CONFIG=os.path.join(rex_dir, "init.lua"))
    subprocess.run([BIN, "rex", "install", "--no-reload"], env=env, check=True, capture_output=True)
    plugin = os.path.join(rex_dir, "plugins/hemlock")
    script = os.path.join(TMP, "agents.lua")
    with open(script, "w") as f:
        f.write(f'dofile({json.dumps(plugin + "/init.lua")}).setup({{ bin = {json.dumps(BIN)}, dir = {json.dumps(plugin)} }})\n'
                'local _, err = rex.invoke("hemlock_agents_choose")\n'
                'if err then error(err, 0) end\n')

    def invoke():
        return subprocess.run(["rex", "do", "-s", session, "-b", origin, script], env=env,
                              capture_output=True, text=True)

    def popup():
        blocks = rex("session.list_blocks", {"session_id": session})["blocks"] or []
        return next((x["block_id"] for x in blocks if x.get("label") == "hemlock:agents"), None)

    run = invoke()
    block = wait_for(popup, 5)
    shown = wait_for(lambda: block and (s := screen(session, block)) and "Any agent pane" in s and s, 5)
    check("the Choose Agent action opens hl agents in a popup, marking any agent pane as the choice",
          run.returncode == 0 and bool(shown) and "✓ Any agent pane" in shown, (run.stderr, shown))
    rows = [line for line in (shown or "").splitlines() if "claude" in line]
    check("…listing the installed CLIs", bool(rows), shown)
    invoke()
    check("running the action again closes the popup", wait_for(lambda: popup() is None, 5))
    picker(session, origin)


def picker(session, origin):
    """hl agents in a terminal: enter on a row makes it the choice."""
    write(session, origin, "hl agents\r")
    wait_for(lambda: "✓ Any agent pane" in screen(session, origin), 5)
    write(session, origin, "\x1b[B\r")
    shown = wait_for(lambda: (s := screen(session, origin)) and "Sends and asks go to claude panes" in s and s, 5)
    listed = json.loads(hl(["agents", "--list", "--json"]).stdout)
    chosen = [c["name"] for c in listed if c["chosen"]]
    check("in hl agents, enter on a CLI makes it the choice", bool(shown) and chosen == ["claude"],
          (screen(session, origin)[-300:], chosen))
    hl(["agents", "--unset"])


def start_beside(a, b):
    created = rex("session.create", {"label": "hemlock-e2e-agents-start", "initial_windows": [
        {"window_label": "origin", "layout": zsh_layout("origin", REPO["C"])}]})
    session = created["session_id"]
    origin = created["initial_windows"][0]["block_ids"][0]
    set_cli = hl(["agents", "--set", "claude"])
    check("hl agents --set claude remembers the choice", set_cli.returncode == 0, set_cli.stderr)
    out = hl(["send", "--yes", "--title", "plan"], origin, cwd=REPO["C"], stdin="Write the plan.\n")
    started = wait_for(lambda: os.path.exists(STARTED_ARGV) and json.load(open(STARTED_ARGV)), 10)
    blocks = rex("session.list_blocks", {"session_id": session})["blocks"]
    new = [x for x in blocks if x.get("block_id") != origin]
    check("with no candidate, the chosen CLI starts in a new pane beside the origin",
          out.returncode == 0 and len(new) == 1 and new[0].get("label") == "claude", (out.stdout, out.stderr, blocks))
    check("…already asked: the text is its first message", bool(started)
          and started["argv"] == ["--", "plan (in {}, on branch main):\n\n```\nWrite the plan.\n```".format(REPO["C"])],
          started)
    check("…in the repo's top folder", bool(started) and started["cwd"] == REPO["C"], started)
    check("…and says so", out.stdout.strip() == "Started claude beside you, already asked · repoC", out.stdout)
    view = rex("session.view", {"session_id": session})
    focused = [w["focused_block_id"] for w in view["windows"]]
    check("…without taking focus", focused == [origin], focused)
    check("…and no agent elsewhere received it", b"Write the plan." not in a.read() + b.read())
    hl(["agents", "--unset"])
    return session


def print_mode():
    """A claude in print mode (`claude -p`) never reads the terminal, and
    neither does the shell that runs it until it exits: anything typed into
    the pane meanwhile waits there, and the shell then runs it (zsh and bash
    run a fenced body as command substitution). Nor is a shell started under
    claude's name an agent, even when readline has the terminal raw. Each
    pane gets a send while the print run lasts, pinned or, in a session of
    its own where it would be the only candidate, not; none may type into
    it."""
    def session(label):
        created = rex("session.create", {"label": label, "initial_windows": [
            {"window_label": "origin", "layout": zsh_layout("origin", REPO["C"])}]})
        return created["session_id"], created["initial_windows"][0]["block_ids"][0]
    pinned, unpinned = session("hemlock-e2e-agents-print"), session("hemlock-e2e-agents-print-alone")
    wrapped = f"bash -c '{PRINT_CLAUDE} -p summarize; echo wrapper-done'"
    cases = [
        ("H", "a print-mode claude run by bash -c", pinned, wrapped),
        ("HU", "the same, as the only candidate, with no pin", unpinned, wrapped),
        ("H2", "a print-mode claude in the pane's own zsh's $(…)", pinned,
         f"x=$({PRINT_CLAUDE} -p summarize); echo subst-done"),
        ("H0", "a print-mode claude typed at the prompt", pinned, f"{PRINT_CLAUDE} -p summarize"),
        ("I2", "a bash started as claude in a wrapper's job", pinned,
         "bash -c '(exec -a claude /bin/bash --norc 2>/dev/null); true'"),
        ("I3", "a bash started as claude in a wrapper's job, reading a line with readline", pinned,
         "bash -c '(exec -a claude /bin/bash -c \"read -e x\"); true'"),
    ]
    panes = {}
    for key, _, (s, _), command in cases:
        pane = rex("session.new_window", {"session_id": s, "layout": zsh_layout(key, REPO["C"])})["block_ids"][0]
        wait_for(lambda: screen(s, pane).rstrip().endswith("e2e%"), 5)
        write(s, pane, command + "\r")
        panes[key] = pane
    time.sleep(1.0)
    sent = {}
    for key, _, (s, origin), _ in cases:
        pwned = os.path.join(TMP, f"{key}.pwned")
        if s == pinned[0]:
            args, extra = ["send", "--yes", "--title", "t"], {"HEMLOCK_AGENT_PANE": panes[key]}
        else:
            args, extra = ["send", "--title", "t"], {}
        sent[key] = (pwned, hl(args, origin, cwd=REPO["C"], stdin=f"touch {pwned}\n", extra=extra))
    time.sleep(PRINT_SECS + 1.5)
    for key, why, (s, _), _ in cases:
        pwned, out = sent[key]
        shown = screen(s, panes[key])
        check(f"{why} gets nothing typed into it",
              not os.path.exists(pwned) and pwned not in shown,
              (out.returncode, out.stdout, out.stderr, shown[-300:]))
    return [pinned[0], unpinned[0]]

if __name__ == "__main__":
    main()
