#!/usr/bin/env python3
"""Drives the prompt picker end to end in a throwaway Rex session.

Creates its own session (labelled hemlock-e2e) whose panes record exactly
what they receive, opens the picker the way the Lua action does, sends it
keys through Rex, checks the bytes that arrive, and destroys the session.
Uses a temp HEMLOCK_HOME; never touches your library or Rex config.

    python3 scripts/e2e-picker.py [path/to/hemlock]
"""

import json
import os
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target/debug/hemlock"))
SHELL = "com.superlogical.terminal.shell"
TMP = tempfile.mkdtemp(prefix="hemlock-e2e.")
HOME = os.path.join(TMP, "home")
REPO = os.path.join(TMP, "repo")
ENV = dict(os.environ, HEMLOCK_HOME=HOME)
failures = []


def rex(method, args):
    out = subprocess.run(["rex", "api", "call", method, "-"], input=json.dumps(args),
                         capture_output=True, text=True, check=True)
    return json.loads(out.stdout) if out.stdout.strip() else {}


def recorder(name, bracketed):
    """A pane that records its input byte for byte, optionally in bracketed-paste mode."""
    out = os.path.join(TMP, name + ".out")
    mode = "printf '\\033[?2004h'; " if bracketed else ""
    # Rex runs a bare command under login, whose cwd it can't read, so the
    # pane reports its directory the way shells do, with OSC 7.
    osc7 = "printf '\\033]7;file://%s%s\\007' \"$(hostname)\" \"$PWD\"; "
    script = f"{osc7}{mode}stty raw -echo; exec cat >> '{out}'"
    return out, {"block": {"flavor": SHELL, "label": name,
                           "options": {"shell": "none", "cwd": REPO, "command": ["/bin/sh", "-c", script]}}}


def key(name, text="", mods="", code=0):
    return {"key": name, "mods": mods, "consumed_mods": "", "text": text,
            "unshifted_codepoint": code, "composing": False, "action": "press"}


def press(session, block, *keys):
    for k in keys:
        rex("block.event", {"session_id": session, "block_id": block, "event": {"type": "key", "payload": k}})
        time.sleep(0.03)


def typing(session, block, text):
    keys = []
    for c in text:
        if c == " ":
            keys.append(key("space", " ", code=32))
        elif c.isdigit():
            keys.append(key("digit_" + c, c, code=ord(c)))
        else:
            keys.append(key("key_" + c, c, code=ord(c)))
    press(session, block, *keys)


ENTER = key("enter", code=13)
SHIFT_ENTER = key("enter", mods="shift", code=13)
ESC = key("escape", code=27)


def popup_blocks(session):
    blocks = rex("session.list_blocks", {"session_id": session})["blocks"]
    return [b["block_id"] for b in blocks if b.get("label") == "hemlock:prompts"]


def open_picker(session, target, *extra):
    command = ["/usr/bin/env", f"HEMLOCK_HOME={HOME}", BIN, "prompts", "pick",
               "--session", session, "--target", target, *extra]
    reply = rex("session.new_layer", {
        "session_id": session, "bounds": [0.2, 0.15, 0.6, 0.65], "focus": True,
        "layout": {"block": {"flavor": SHELL, "label": "hemlock:prompts",
                             "options": {"shell": "none", "command": command}}}})
    time.sleep(0.8)
    return reply["block_ids"][0]


def wait_closed(session, block, timeout=3.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if block not in popup_blocks(session):
            return True
        time.sleep(0.1)
    return False


def recorded(path):
    time.sleep(0.3)
    with open(path, "rb") as f:
        data = f.read()
    open(path, "wb").close()  # the recorder appends from here on
    return data


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + ("" if ok else f": {detail}"))
    if not ok:
        failures.append(name)


def main():
    os.makedirs(REPO)
    subprocess.run(["git", "-C", REPO, "init", "-q", "-b", "e2e-branch"], check=True)
    bracketed_out, bracketed_layout = recorder("bracketed", True)
    raw_out, raw_layout = recorder("raw", False)
    created = rex("session.create", {"label": "hemlock-e2e", "initial_windows": [
        {"window_label": "bracketed", "layout": bracketed_layout},
        {"window_label": "raw", "layout": raw_layout}]})
    session = created["session_id"]
    bracketed = created["initial_windows"][0]["block_ids"][0]
    raw = created["initial_windows"][1]["block_ids"][0]
    try:
        time.sleep(0.5)
        start = time.time()
        popup = open_picker(session, bracketed)
        typing(session, popup, "review")
        press(session, popup, ENTER)
        closed = wait_closed(session, popup)
        got = recorded(bracketed_out)
        want = f"\x1b[200~Review the changes on branch e2e-branch in {REPO} against".encode()
        check("enter pastes into the pane, bracketed, with cwd and branch filled", got.startswith(want), got[:120])
        check("enter doesn't submit a prompt without submit: true", got.endswith(b"\x1b[201~"), got[-20:])
        check("the popup closes after pasting", closed)
        print(f"     (open, type, paste and close took {time.time() - start:.2f}s, including fixed waits)")

        popup = open_picker(session, bracketed)
        typing(session, popup, "review")
        press(session, popup, SHIFT_ENTER)
        wait_closed(session, popup)
        got = recorded(bracketed_out)
        check("shift+enter pastes and presses enter", got.endswith(b"\x1b[201~\r"), got[-20:])

        popup = open_picker(session, bracketed)
        typing(session, popup, "1")
        wait_closed(session, popup)
        check("1 pastes the prompt pinned to slot 1", recorded(bracketed_out).startswith(b"\x1b[200~Review"))

        popup = open_picker(session, bracketed)
        typing(session, popup, "explain")
        press(session, popup, ENTER)
        typing(session, popup, "testing")
        press(session, popup, ENTER)
        wait_closed(session, popup)
        got = recorded(bracketed_out)
        check("the form fills a user variable", got.startswith(b"\x1b[200~I hit this error while testing:"), got[:60])

        popup = open_picker(session, raw)
        typing(session, popup, "explain")
        press(session, popup, ENTER)
        typing(session, popup, "x")
        press(session, popup, ENTER)
        time.sleep(0.3)
        check("raw multi-line text waits for confirmation", recorded(raw_out) == b"")
        typing(session, popup, "y")
        wait_closed(session, popup)
        got = recorded(raw_out)
        check("confirmed raw text arrives unwrapped, lines ended with CR",
              got.startswith(b"I hit this error while x:\r") and b"\x1b[200~" not in got, got[:60])

        popup = open_picker(session, bracketed)
        press(session, popup, ESC)
        check("esc closes the popup", wait_closed(session, popup))
        check("esc pastes nothing", recorded(bracketed_out) == b"")

        subprocess.run([BIN, "prompts", "paste", "recent-commits", "--session", session, "--target", raw],
                       env=ENV, check=True)
        got = recorded(raw_out)
        check("prompts paste sends a prompt without variables at once, submitting it",
              got == b"git log --oneline --decorate -n 15\r", got)

        subprocess.run([BIN, "prompts", "paste", "explain-error", "--session", session, "--target", bracketed],
                       env=ENV, check=True)
        time.sleep(0.8)
        opened = popup_blocks(session)
        check("prompts paste opens the form for a prompt with variables", len(opened) == 1, opened)
        for block in opened:
            press(session, block, ESC, ESC)
            wait_closed(session, block)

        with open(os.path.join(HOME, "state/usage.json")) as f:
            usage = json.load(f)
        check("usage counts each paste", usage.get("review-branch", {}).get("count") == 3, usage)

        lua_toggle(session, bracketed)
    finally:
        rex("session.destroy", {"session_id": session})
    print("all passed" if not failures else f"{len(failures)} failed")
    sys.exit(1 if failures else 0)


def lua_toggle(session, target):
    """Runs the installed Lua action with `rex do`: open, then toggle closed."""
    rex_dir = os.path.join(TMP, "rex")
    os.makedirs(rex_dir)
    env = dict(ENV, REX_CONFIG=os.path.join(rex_dir, "init.lua"))
    subprocess.run([BIN, "rex", "install", "--no-reload"], env=env, check=True, capture_output=True)
    plugin = os.path.join(rex_dir, "plugins/hemlock")
    script = os.path.join(TMP, "toggle.lua")
    with open(script, "w") as f:
        f.write(f'dofile({json.dumps(plugin + "/init.lua")}).setup({{ bin = {json.dumps(BIN)}, dir = {json.dumps(plugin)} }})\n'
                'local _, err = rex.invoke("hemlock_prompts_open")\n'
                'if err then error(err, 0) end\n')
    run = lambda: subprocess.run(["rex", "do", "-s", session, "-b", target, script], env=env,
                                 capture_output=True, text=True)
    first = run()
    time.sleep(0.8)
    opened = popup_blocks(session)
    check("the Lua action opens the picker", first.returncode == 0 and len(opened) == 1,
          first.stderr or opened)
    second = run()
    time.sleep(0.5)
    check("running the Lua action again closes it", second.returncode == 0 and not popup_blocks(session),
          second.stderr or popup_blocks(session))


if __name__ == "__main__":
    main()
