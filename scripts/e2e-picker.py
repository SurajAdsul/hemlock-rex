#!/usr/bin/env python3
"""Drives the prompt picker end to end in a throwaway Rex session.

Creates its own session (labelled hemlock-e2e) whose panes record exactly
what they receive, opens the picker the way the Lua action does, sends it
keys through Rex, checks the bytes that arrive, and destroys the session.
Uses a temp HEMLOCK_HOME and puts a fake pbcopy/pbpaste first on PATH that
keep the "clipboard" in a temp file; never touches your library, clipboard
or Rex config.

    python3 scripts/e2e-picker.py [path/to/hemlock]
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
TMP = tempfile.mkdtemp(prefix="hemlock-e2e.")
HOME = os.path.join(TMP, "home")
REPO = os.path.join(TMP, "repo")
FAKEBIN = os.path.join(TMP, "bin")
BROKENBIN = os.path.join(TMP, "broken-bin")
CLIPBOARD = os.path.join(TMP, "clipboard")
PATH = f"{FAKEBIN}:{os.environ['PATH']}"
ENV = dict(os.environ, HEMLOCK_HOME=HOME, PATH=PATH)
failures = []


def fake_clipboard():
    """pbcopy/pbpaste that use a temp file, and a pbcopy that always fails."""
    for d in (FAKEBIN, BROKENBIN):
        os.makedirs(d)
    scripts = {
        os.path.join(FAKEBIN, "pbcopy"): f"#!/bin/sh\ncat > '{CLIPBOARD}'\n",
        os.path.join(FAKEBIN, "pbpaste"): f"#!/bin/sh\ncat '{CLIPBOARD}'\n",
        os.path.join(BROKENBIN, "pbcopy"): "#!/bin/sh\nexit 1\n",
        os.path.join(BROKENBIN, "pbpaste"): f"#!/bin/sh\ncat '{CLIPBOARD}'\n",
    }
    for path, body in scripts.items():
        with open(path, "w") as f:
            f.write(body)
        os.chmod(path, 0o755)
    with open(CLIPBOARD, "w") as f:
        f.write("e2e clipboard")


def clipboard():
    with open(CLIPBOARD) as f:
        return f.read()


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


def ctrl(c):
    return key("key_" + c, mods="ctrl", code=ord(c))


ENTER = key("enter", code=13)
END_KEY, HOME_KEY, PAGE_UP, PAGE_DOWN = key("end"), key("home"), key("page_up"), key("page_down")
SHIFT_ENTER = key("enter", mods="shift", code=13)
ESC = key("escape", code=27)


def popup_blocks(session):
    blocks = rex("session.list_blocks", {"session_id": session})["blocks"]
    return [b["block_id"] for b in blocks if b.get("label") == "hemlock:prompts"]


def open_picker(session, target, *extra, path=PATH):
    return open_popup(session, ["prompts", "pick", "--session", session, "--target", target, *extra], path)


def open_popup(session, args, path=PATH):
    # EDITOR=true stands in for the editor that ^e, ^n and ^y open.
    command = ["/usr/bin/env", f"HEMLOCK_HOME={HOME}", f"PATH={path}", "VISUAL=", "EDITOR=true", BIN, *args]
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


def screen(session, block):
    out = subprocess.run(["rex", "capture", "-s", session, "-b", block, "--unwrap"],
                         capture_output=True, text=True)
    return out.stdout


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
    fake_clipboard()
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
        check("pastes that land leave the clipboard alone", clipboard() == "e2e clipboard", clipboard())

        failed_paste(session, bracketed)
        library_changes(session, bracketed)

        lua_toggle(session, bracketed)
        in_pane(session)
    finally:
        rex("session.destroy", {"session_id": session})
    print("all passed" if not failures else f"{len(failures)} failed")
    sys.exit(1 if failures else 0)


def failed_paste(session, anchor):
    """Closes the target while the picker is open, then picks."""
    want = f"Review the changes on branch e2e-branch in {REPO} against"

    for path, copied in ((PATH, True), (f"{BROKENBIN}:{os.environ['PATH']}", False)):
        doomed_out, doomed_layout = recorder("doomed", True)
        doomed = rex("session.new_split", {"session_id": session, "anchor_id": anchor,
                                           "direction": "horizontal", "side": "after",
                                           "layout": doomed_layout})["block_ids"][0]
        time.sleep(0.5)
        popup = open_picker(session, doomed, path=path)
        rex("block.close", {"session_id": session, "block_id": doomed})
        time.sleep(0.3)
        typing(session, popup, "review")
        press(session, popup, ENTER)
        time.sleep(0.8)
        shown = screen(session, popup)
        label = "copied" if copied else "not copied"
        check(f"a failed paste ({label}) keeps the popup open on the failure screen",
              "Couldn't paste into that pane (the pane has closed)." in shown, shown[-600:])
        if copied:
            check("a failed paste says the text was copied", "Copied to your clipboard." in shown, shown[-600:])
            got = clipboard()
            check("a failed paste puts the plain prompt text on the clipboard",
                  got.startswith(want) and "\x1b" not in got, got[:120])
        else:
            check("when the copy fails too, the failure screen shows the text",
                  "Couldn't copy it to the clipboard either." in shown
                  and "Review the changes on branch e2e-branch" in shown, shown[-600:])
        typing(session, popup, "q")
        check(f"any key closes the failure screen ({label})", wait_closed(session, popup))

    undelivered = os.path.join(TMP, "undelivered.json")
    with open(undelivered, "w") as f:
        json.dump({"reason": "the pane has closed", "text": "select me", "copied": False}, f)
    popup = open_popup(session, ["prompts", "undelivered", undelivered])
    shown = screen(session, popup)
    check("prompts paste's failure popup shows the reason and the text",
          "the pane has closed" in shown and "select me" in shown, shown[-400:])
    check("the failure popup removes its hand-off file", not os.path.exists(undelivered))
    press(session, popup, ESC)
    check("any key closes prompts paste's failure popup", wait_closed(session, popup))


def prompt_file(id):
    return os.path.join(HOME, "prompts", id + ".md")


def library_changes(session, target):
    """Delete, pin and duplicate from the picker, checked on disk and on screen."""
    with open(prompt_file("unused"), "w") as f:
        f.write("---\ntitle: Never picked\n---\nbody\n")
    popup = open_picker(session, target)
    shown = screen(session, popup)
    check("list rows show only the pin slot and title", "1 Review this branch  cc" not in shown
          and "1 Review this branch" in shown, shown[:900])
    check("the preview shows tags, apps and usage",
          all(s in shown for s in ("tags: review, git", "apps: claude, codex", "used 3× · last just now")),
          shown[-900:])
    typing(session, popup, "never picked")
    shown = screen(session, popup)
    check("an unused prompt's preview says so", "never used" in shown, shown[-600:])
    press(session, popup, ctrl("w"))
    shown = screen(session, popup)
    check("^w deletes the last word of the search", "│> never " in shown, shown[:400])
    press(session, popup, ctrl("u"))
    shown = screen(session, popup)
    check("^u clears the search", "│>  " in shown and "Review this branch" in shown, shown[:400])
    press(session, popup, ESC)
    wait_closed(session, popup)

    # The list reads: Review this branch, Explain an error, Recent commits,
    # Never picked, and a page holds all four. ^d's question names the
    # selected prompt without changing anything; n backs out.
    popup = open_picker(session, target)
    for keys, want, name in (((END_KEY,), "Never picked", "end"), ((HOME_KEY,), "Review this branch", "home"),
                             ((PAGE_DOWN,), "Never picked", "page down"),
                             ((PAGE_UP,), "Review this branch", "page up")):
        press(session, popup, *keys, ctrl("d"))
        shown = screen(session, popup)
        check(f"{name} moves the selection", f"Delete '{want}'? y/n" in shown, shown[-600:])
        typing(session, popup, "n")
    press(session, popup, ESC)
    wait_closed(session, popup)
    os.remove(prompt_file("unused"))

    popup = open_picker(session, target)
    typing(session, popup, "recent")
    press(session, popup, ctrl("d"))
    time.sleep(0.3)
    shown = screen(session, popup)
    check("^d asks before deleting", "Delete 'Recent commits'? y/n" in shown, shown[-600:])
    check("nothing is deleted before y", os.path.exists(prompt_file("recent-commits")))
    typing(session, popup, "y")
    time.sleep(0.3)
    shown = screen(session, popup)
    check("y deletes the prompt's file", not os.path.exists(prompt_file("recent-commits")))
    check("the list refreshes after a delete", "Recent commits" not in shown, shown[-600:])
    press(session, popup, ESC)
    wait_closed(session, popup)

    with open(prompt_file("explain-error")) as f:
        original = f.read()
    popup = open_picker(session, target)
    typing(session, popup, "explain")
    press(session, popup, ctrl("p"))
    time.sleep(0.3)
    with open(prompt_file("explain-error")) as f:
        unpinned = f.read()
    check("^p unpins a pinned prompt, leaving its other lines alone",
          unpinned == original.replace("pinned: 2\n", ""), unpinned)
    press(session, popup, ctrl("p"))
    time.sleep(0.3)
    with open(prompt_file("explain-error")) as f:
        repinned = f.read()
    shown = screen(session, popup)
    check("^p pins it to the lowest free slot", "\npinned: 2\n---\n" in repinned, repinned)
    check("the list shows the new slot", "2 Explain an error" in shown, shown[-600:])
    press(session, popup, ESC)
    wait_closed(session, popup)

    for slot in range(3, 10):
        with open(prompt_file(f"slot-{slot}"), "w") as f:
            f.write(f"---\npinned: {slot}\n---\nslot {slot}\n")
    with open(prompt_file("loose"), "w") as f:
        f.write("loose\n")
    popup = open_picker(session, target)
    typing(session, popup, "loose")
    press(session, popup, ctrl("p"))
    time.sleep(0.3)
    shown = screen(session, popup)
    check("with all nine slots taken, ^p says so", "All nine pin slots are taken." in shown, shown[-600:])
    with open(prompt_file("loose")) as f:
        check("with all nine slots taken, ^p changes nothing", f.read() == "loose\n")
    press(session, popup, ESC, ESC)
    wait_closed(session, popup)
    for slot in range(3, 10):
        os.remove(prompt_file(f"slot-{slot}"))

    popup = open_picker(session, target)
    typing(session, popup, "explain")
    press(session, popup, ctrl("y"))
    time.sleep(0.5)
    copy = prompt_file("explain-error-copy")
    with open(prompt_file("explain-error")) as f:
        source = f.read()
    copied = ""
    if os.path.exists(copy):
        with open(copy) as f:
            copied = f.read()
    want = source.replace("title: Explain an error\n", 'title: "Explain an error (copy)"\n').replace("pinned: 2\n", "")
    check("^y copies the prompt to <id>-copy, retitled and unpinned", copied == want, copied)
    shown = screen(session, popup)
    check("the picker comes back from the editor with the copy listed",
          "Explain an error (copy)" in shown, shown[-600:])
    press(session, popup, ESC)
    wait_closed(session, popup)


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


def wait_for(session, block, text, timeout=5.0):
    """The pane's screen once it shows `text`, or the last screen seen."""
    deadline = time.time() + timeout
    while True:
        shown = screen(session, block)
        if text in shown or time.time() > deadline:
            return shown
        time.sleep(0.1)


def in_pane(session):
    """Bare hl opens the menu; Enter runs `hl prompts` in the same pane, whose
    pick waits at zsh's prompt. Esc in `hl prompts` types nothing."""
    hl_dir = os.path.join(TMP, "hl-bin")
    os.makedirs(hl_dir)
    os.symlink(BIN, os.path.join(hl_dir, "hl"))
    zsh = ["/usr/bin/env", f"HEMLOCK_HOME={HOME}", f"PATH={hl_dir}:{PATH}", "PS1=e2e%# ",
           "/bin/zsh", "-f", "-i"]
    pane = rex("session.new_window", {"session_id": session, "layout": {"block": {
        "flavor": SHELL, "label": "zsh", "options": {"shell": "none", "cwd": REPO, "command": zsh}}}})
    pane = pane["block_ids"][0]
    wait_for(session, pane, "e2e%")

    rex("block.method", {"session_id": session, "block_id": pane, "method": "write", "args": {"data": "hl\r"}})
    shown = wait_for(session, pane, "pick a prompt")
    check("bare hl opens the feature menu", " HemLock " in shown and "Prompts" in shown, shown[:600])
    typing(session, pane, "j")
    press(session, pane, ENTER)
    shown = wait_for(session, pane, "HemLock prompts")
    check("enter in the menu runs the prompt picker in the same pane",
          "HemLock prompts → shell" in shown, shown[:600])
    typing(session, pane, "review")
    press(session, pane, ENTER)
    want = "e2e% Review the changes on branch e2e-branch in"
    shown = wait_for(session, pane, want)
    check("the chosen prompt waits at zsh's prompt", want in shown, shown[-600:])
    fg = rex("block.method", {"session_id": session, "block_id": pane, "method": "process", "args": {}})
    check("zsh is back in the foreground, the prompt not run",
          fg["foreground"]["name"] == "zsh" and "command not found" not in shown, (fg["foreground"], shown[-400:]))
    press(session, pane, ctrl("c"))
    rex("block.method", {"session_id": session, "block_id": pane, "method": "write", "args": {"data": "clear\r"}})
    time.sleep(0.3)

    rex("block.method", {"session_id": session, "block_id": pane, "method": "write",
                         "args": {"data": "hl prompts\r"}})
    wait_for(session, pane, "HemLock prompts")
    press(session, pane, ESC)
    time.sleep(0.5)
    shown = screen(session, pane)
    last = [line for line in shown.splitlines() if line.strip()][-1]
    check("esc in hl prompts leaves an empty prompt", last.strip() == "e2e%", shown[-400:])


if __name__ == "__main__":
    main()
