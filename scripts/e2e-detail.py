#!/usr/bin/env python3
"""Drives the PR and issue Detail screen end to end in a throwaway Rex
session, against live GitHub.

Without --write it only reads: a public cli/cli PR, and PRs and an issue in
the private sandbox SurajAdsul/hemlock-sandbox. With --write it also runs
every action through the screen's keys, against the sandbox only, and shows
each item's state before and after with gh:

- a comment and a thread reply on #7
- approve and request changes on #2, which GitHub refuses on your own PR
- ready, then back to draft, on #6
- close, then reopen, on #4
- close issue #9 as completed and #10 as not planned, then reopen both
- re-run the failed job of #3
- merge three fresh PRs, one per method, which it creates first; the
  squash one gets a commit pushed after it loads, so its first merge is
  refused as pinned to a stale head, and the merge after R goes through

It creates its own session (labelled hemlock-e2e-detail) and destroys it.
HEMLOCK_HOME is a temp dir under /tmp, and fake pbcopy and open come first
on PATH, so the clipboard and the browser are never touched.

    python3 scripts/e2e-detail.py [--write] [path/to/hemlock]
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
SHELL = "com.superlogical.terminal.shell"
TMP = tempfile.mkdtemp(prefix="hl-e2e-d.", dir="/tmp")
HOME = os.path.join(TMP, "h")
FAKEBIN = os.path.join(TMP, "bin")
HLBIN = os.path.join(TMP, "hl-bin")
CLIPBOARD = os.path.join(TMP, "clipboard")
OPENED = os.path.join(TMP, "opened")
PATH = f"{FAKEBIN}:{HLBIN}:{os.environ['PATH']}"
STAMP = time.strftime("%Y%m%d-%H%M%S")
failures = []


def setup():
    for d in (HOME, FAKEBIN, HLBIN):
        os.makedirs(d)
    fakes = {"pbcopy": f"cat > '{CLIPBOARD}'", "open": f"echo \"$1\" >> '{OPENED}'"}
    for name, body in fakes.items():
        path = os.path.join(FAKEBIN, name)
        with open(path, "w") as f:
            f.write(f"#!/bin/sh\n{body}\n")
        os.chmod(path, 0o755)
    os.symlink(BIN, os.path.join(HLBIN, "hl"))


def rex(method, args):
    out = subprocess.run(["rex", "api", "call", method, "-"], input=json.dumps(args),
                         capture_output=True, text=True, check=True)
    return json.loads(out.stdout) if out.stdout.strip() else {}


def gh(*args):
    out = subprocess.run(["gh", *args], capture_output=True, text=True)
    if out.returncode != 0:
        raise RuntimeError(f"gh {' '.join(args)}: {out.stderr.strip()}")
    return out.stdout


def gh_json(*args):
    return json.loads(gh(*args))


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

    def keys(self, keys, settle=0.3):
        for k in keys:
            self.write(k)
            time.sleep(settle)

    def open(self, target, ready="Summary"):
        self.write("clear\r")
        time.sleep(0.2)
        self.write(f"hl pr {target}\r")
        # A saved copy paints at once and says "Refreshing…"; actions wait
        # for the fresh one.
        return self.wait(lambda s: ready in s and not re.search("Loading|Refreshing", s), timeout=30)

    def quit(self):
        self.write("\x03")
        self.wait(lambda s: s.rstrip().endswith("e2e%"), timeout=5)


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + ("" if ok else f": {detail}"))
    if not ok:
        failures.append(name)


def excerpt(title, shown, lines=14):
    print(f"     --- {title} ---")
    print("\n".join("     " + line.rstrip() for line in shown.splitlines()[:lines] if line.strip()))


def main():
    setup()
    zsh = ["/usr/bin/env", f"HEMLOCK_HOME={HOME}", f"PATH={PATH}", "PS1=e2e%# ", "/bin/zsh", "-f", "-i"]
    created = rex("session.create", {"label": "hemlock-e2e-detail", "initial_windows": [
        {"window_label": "detail", "layout": {"block": {"flavor": SHELL, "label": "zsh",
                                                         "options": {"cwd": TMP, "command": zsh}}}}]})
    session = created["session_id"]
    pane = Pane(session, created["initial_windows"][0]["block_ids"][0])
    try:
        pane.wait_for("e2e%")
        public_pr(pane)
        sandbox_reads(pane)
        if WRITE:
            writes(pane)
    finally:
        rex("session.destroy", {"session_id": session})
    print("all passed" if not failures else f"{len(failures)} failed")
    sys.exit(1 if failures else 0)


def public_pr(pane):
    start = time.time()
    shown = pane.open("cli/cli#15111", ready="Branch")
    print(f"     (cli/cli#15111 Summary on screen after {time.time() - start:.2f}s)")
    check("hl pr owner/repo#n opens Detail on Summary",
          all(t in shown for t in ("Status", "Branch", "Reviewers", "Labels", "Fixes #14946")), shown)
    excerpt("cli/cli#15111 Summary", shown, 22)
    pane.keys("2")
    shown = pane.wait_for("opened this pull request")
    check("Timeline lists the events", "lazerg opened this pull request" in shown and "f743d78" in shown, shown)
    pane.keys("3")
    shown = pane.wait_for("Comments")
    check("Comments shows the review thread with its file:line and hunk",
          re.search(r"develop_test\.go:\d+", shown) is not None, shown)
    pane.keys("4")
    shown = pane.wait_for("LINT")
    check("Checks tallies the checks and groups them by workflow, failing first",
          "1 failing · " in shown and "▌ ✗  govulncheck" in shown, shown)
    pane.keys("\r")
    shown = pane.wait(lambda s: "Check Go vulnerabilities" in s and "Loading the log" not in s)
    check("Enter opens the job: its failed step's own log, at the last error",
          "▾ ✗  Check Go vulnerabilities" in shown and "Process completed with exit code 1." in shown
          and "Current runner version" not in shown, shown)
    excerpt("cli/cli#15111 govulncheck job", shown, 30)
    pane.keys("n")
    shown = pane.wait_for("#1: internal/codespaces", timeout=5)
    check("n goes round to the first error line", "#1: internal/codespaces" in shown, shown)
    pane.keys("\x1b")
    shown = pane.wait_for("1 failing · ", timeout=5)
    check("esc goes back to the list on the same check", "▌ ✗  govulncheck" in shown, shown)
    pane.keys("5")
    shown = pane.wait_for("files changed")
    check("Code lists the changed files", "develop_test.go" in shown, shown)
    pane.keys("y", settle=0.6)
    clip = open(CLIPBOARD).read() if os.path.exists(CLIPBOARD) else ""
    check("y copies the checkout command", clip == "gh pr checkout 15111 -R cli/cli", clip)
    pane.keys("o", settle=0.6)
    opened = open(OPENED).read().split() if os.path.exists(OPENED) else []
    check("o on Code opens the files on GitHub", opened[-1:] == ["https://github.com/cli/cli/pull/15111/files"],
          opened)
    pane.quit()


def sandbox_reads(pane):
    shown = pane.open(f"{SANDBOX}#3", ready="Branch")
    pane.keys("4")
    pane.wait_for("CI")
    pane.keys("\r")
    shown = pane.wait(lambda s: "test_parse_rows" in s, timeout=20)
    check("#3's Checks open the failing Unit tests step to its log",
          "▾ ✗  Unit tests" in shown and "error: test_parse_rows failed" in shown, shown)
    excerpt("sandbox #3 failing job", shown, 26)
    pane.quit()

    shown = pane.open(f"{SANDBOX}#7", ready="Branch")
    pane.keys("]")
    shown = pane.wait_for("enter replies")
    check("#7's Comments put its two unresolved threads first",
          "src/app.rs:10" in shown and "src/app.rs:14" in shown and "trim() also strips newlines" in shown, shown)
    excerpt("sandbox #7 Comments", shown, 26)
    pane.keys("c")
    pane.wait_for("Comment on")
    pane.write("\x1b[200~first pasted line\r\nsecond pasted line\x1b[201~")
    shown = pane.wait_for("second pasted line", timeout=5)
    check("a multi-line paste lands in the comment box without sending it",
          "first pasted line" in shown and "second pasted line" in shown and "Commented on" not in shown,
          shown[-600:])
    pane.keys("\x1b")
    pane.quit()

    shown = pane.open(f"https://github.com/{SANDBOX}/issues/9", ready="Status")
    check("an issue opens with issue tabs only", "Labels     docs" in shown and "Checks" not in shown, shown)
    excerpt("sandbox issue #9", shown, 10)
    pane.quit()


def state(number):
    return gh_json("pr", "view", str(number), "-R", SANDBOX, "--json", "state,isDraft")


def issue_state(number):
    return gh_json("issue", "view", str(number), "-R", SANDBOX, "--json", "state,stateReason")


def status(shown):
    """The status bar's message, which may wrap onto a few rows."""
    rows = shown.rstrip("\n").splitlines()[:-1]
    start = max((i for i, row in enumerate(rows) if "Couldn't" in row), default=len(rows))
    return " ".join(" ".join(rows[start:]).split())


def act(pane, keys, expect, timeout=20):
    """Presses `keys` and waits for the status bar to say `expect`."""
    pane.keys(keys)
    return pane.wait(lambda s: expect in s, timeout)


def writes(pane):
    n7 = f"{SANDBOX}#7"
    pane.open(n7, ready="Branch")
    body = f"e2e comment {STAMP}"
    shown = act(pane, "c", "Comment on")
    pane.write(body)
    shown = act(pane, "\r", f"Commented on {n7}")
    posted = gh_json("api", f"repos/{SANDBOX}/issues/7/comments")
    comments = [c["body"] for c in posted]
    check("c posts a comment on #7", f"Commented on {n7}" in shown and body in comments, (shown[-300:], comments[-2:]))
    # Deleted again, as is the reply below: replies piling up in #7's first
    # thread would push its second thread off the read-only check's screen.
    for c in posted:
        if c["body"] == body:
            gh("api", "-X", "DELETE", f"repos/{SANDBOX}/issues/comments/{c['id']}")

    reply = f"e2e reply {STAMP}"
    pane.keys("]")
    act(pane, "\r", "Reply on src/app.rs:10")
    pane.write(reply)
    shown = act(pane, "\r", f"Replied on {n7}")
    threads = gh_json("api", "graphql", "-f", "query=query { repository(owner: \"SurajAdsul\", name: "
                      "\"hemlock-sandbox\") { pullRequest(number: 7) { reviewThreads(first: 10) { nodes { path line "
                      "comments(first: 20) { nodes { body databaseId } } } } } } }")
    replied = [t for t in threads["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"]
               if any(c["body"] == reply for c in t["comments"]["nodes"])]
    check("enter on a thread replies in it", f"Replied on {n7}" in shown and replied
          and replied[0]["line"] == 10, (shown[-300:], replied))
    for t in replied:
        for c in t["comments"]["nodes"]:
            if c["body"] == reply:
                gh("api", "-X", "DELETE", f"repos/{SANDBOX}/pulls/comments/{c['databaseId']}")
    pane.quit()

    n2 = f"{SANDBOX}#2"
    pane.open(n2, ready="Branch")
    act(pane, "a", "Approve")
    said = status(act(pane, "\r", "Couldn't approve"))
    print(f"     (status bar: {said})")
    check("approving your own PR shows GitHub's refusal in full",
          f"Couldn't approve {n2}: GitHub said: Review Can not approve your own pull request" in said, said)
    act(pane, "A", "Request changes")
    pane.write("please change")
    said = status(act(pane, "\r", "Couldn't request changes"))
    print(f"     (status bar: {said})")
    check("requesting changes on your own PR shows GitHub's refusal in full",
          "Can not request changes on your own pull request" in said, said)
    pane.quit()

    n6 = f"{SANDBOX}#6"
    before = state(6)
    pane.open(n6, ready="Branch")
    act(pane, "r", "ready for review?")
    shown = act(pane, "\r", f"Marked ready for review: {n6}")
    after = state(6)
    print(f"     #6 before {before} after ready {after}")
    check("r marks a draft ready", before["isDraft"] and not after["isDraft"], (before, after, shown[-300:]))
    pane.wait_for("● Open")
    act(pane, "r", "to a draft?")
    shown = act(pane, "\r", f"Converted to a draft: {n6}")
    again = state(6)
    print(f"     #6 after draft {again}")
    check("r converts it back to a draft", again["isDraft"], (again, shown[-300:]))
    pane.quit()

    n4 = f"{SANDBOX}#4"
    before = state(4)
    pane.open(n4, ready="Branch")
    act(pane, "x", f"Close {n4}?")
    shown = act(pane, "\r", f"Closed {n4}")
    after = state(4)
    pane.wait_for("✕ Closed")
    act(pane, "x", f"Reopen {n4}?")
    shown2 = act(pane, "\r", f"Reopened {n4}")
    again = state(4)
    print(f"     #4 before {before} after close {after} after reopen {again}")
    check("x closes a PR, and x again reopens it",
          before["state"] == "OPEN" and after["state"] == "CLOSED" and again["state"] == "OPEN",
          (before, after, again, shown[-200:], shown2[-200:]))
    pane.quit()

    for number, key, reason, head in ((9, "c", "COMPLETED", "✓ Closed as completed"),
                                      (10, "n", "NOT_PLANNED", "⊘ Closed as not planned")):
        label = f"{SANDBOX}#{number}"
        before = issue_state(number)
        pane.open(f"{SANDBOX}#{number}", ready="Status")
        act(pane, "x", "Completed")
        pane.keys(key)
        shown = act(pane, "\r", "Closed as")
        after = issue_state(number)
        pane.wait_for(head)
        act(pane, "x", f"Reopen {label}?")
        act(pane, "\r", f"Reopened {label}")
        again = issue_state(number)
        print(f"     issue #{number} before {before} after close {after} after reopen {again}")
        check(f"x closes issue #{number} as {reason.lower()}, then reopens it",
              after == {"state": "CLOSED", "stateReason": reason} and again["state"] == "OPEN",
              (after, again, shown[-200:]))
        pane.quit()

    rerun(pane)
    merges(pane)


def rerun(pane):
    n3 = f"{SANDBOX}#3"
    runs = gh_json("api", f"repos/{SANDBOX}/actions/runs?branch=add-multiply&per_page=1")["workflow_runs"]
    before = {k: runs[0][k] for k in ("id", "run_attempt", "status", "conclusion")}
    if before["status"] != "completed":
        check("re-run #3's failed job", False, f"the last run is still {before['status']}; try again later")
        return
    pane.open(n3, ready="Branch")
    pane.keys("4")
    pane.wait_for("failing")
    act(pane, "r", "Re-run the failed jobs of")
    shown = act(pane, "\r", f"Re-running the failed jobs of {n3}")
    time.sleep(2)
    run = gh_json("api", f"repos/{SANDBOX}/actions/runs/{before['id']}")
    after = {k: run[k] for k in ("id", "run_attempt", "status", "conclusion")}
    print(f"     #3 run before {before} after {after}")
    check("r on Checks re-runs #3's failed job",
          after["run_attempt"] == before["run_attempt"] + 1, (after, shown[-300:]))
    pane.quit()


def merges(pane):
    clone = os.path.join(TMP, "sandbox")
    subprocess.run(["gh", "repo", "clone", SANDBOX, clone, "--", "-q"], check=True, capture_output=True)
    git = lambda *a: subprocess.run(["git", "-C", clone, *a], check=True, capture_output=True, text=True)
    numbers = {}
    for method in ("squash", "merge", "rebase"):
        branch = f"e2e-{method}-{STAMP}"
        git("switch", "-q", "-c", branch, "origin/HEAD")
        os.makedirs(os.path.join(clone, "notes"), exist_ok=True)
        with open(os.path.join(clone, "notes", f"e2e-{STAMP}-{method}.md"), "w") as f:
            f.write(f"Merged by HemLock's e2e with {method}.\n")
        git("add", "notes")
        git("commit", "-q", "-m", f"e2e: a note to merge with {method}")
        git("push", "-q", "origin", branch)
        url = gh("pr", "create", "-R", SANDBOX, "--head", branch, "--base", "main",
                 "--title", f"e2e: merge with {method} ({STAMP})", "--body", "Created by scripts/e2e-detail.py.")
        numbers[method] = int(url.strip().rsplit("/", 1)[1])
    time.sleep(3)
    keys = {"squash": ("s", "Squashed and merged"), "merge": ("m", "Merged"), "rebase": ("r", "Rebased and merged")}
    for method, number in numbers.items():
        key, said = keys[method]
        label = f"{SANDBOX}#{number}"
        before = state(number)
        shown = pane.open(label, ready="Branch")
        if method == "squash":
            stale_merge(pane, git, clone, f"e2e-{method}-{STAMP}", number, key)
        shown = act(pane, "m", "Merge ")
        chooser = next((l.strip() for l in shown.splitlines() if l.strip().startswith("Merge ")), "")
        pane.keys(key)
        shown = act(pane, "\r", f"{said} {label}", timeout=30)
        after = gh_json("pr", "view", str(number), "-R", SANDBOX, "--json", "state,mergeCommit")
        parents = []
        if after.get("mergeCommit"):
            commit = gh_json("api", f"repos/{SANDBOX}/commits/{after['mergeCommit']['oid']}")
            parents = commit["parents"]
        print(f"     #{number} ({method}) before {before['state']} after {after['state']}, "
              f"merge commit parents: {len(parents)}; chooser: {chooser}")
        want_parents = 2 if method == "merge" else 1
        check(f"m merges #{number} with {method}",
              after["state"] == "MERGED" and len(parents) == want_parents, (after, shown[-300:]))
        pane.quit()


def stale_merge(pane, git, clone, branch, number, key):
    """With #number loaded, pushes a commit to its branch: merging must be
    refused as pinned to the head shown, and work again after R."""
    git("switch", "-q", branch)
    with open(os.path.join(clone, "notes", f"e2e-{STAMP}-stale.md"), "w") as f:
        f.write("Pushed after HemLock loaded the PR.\n")
    git("add", "notes")
    git("commit", "-q", "-m", "e2e: move the head after the PR loaded")
    git("push", "-q", "origin", branch)
    # Until GitHub has worked out the new head's mergeability it refuses any
    # merge as not mergeable (405), before it looks at the pinned head.
    head = git("rev-parse", "HEAD").stdout.strip()
    deadline = time.time() + 60
    while time.time() < deadline:
        pr = gh_json("pr", "view", str(number), "-R", SANDBOX, "--json", "headRefOid,mergeable")
        if pr["headRefOid"] == head and pr["mergeable"] != "UNKNOWN":
            break
        time.sleep(1)
    act(pane, "m", "Merge ")
    pane.keys(key)
    said = status(act(pane, "\r", "Couldn't merge", timeout=30))
    after = state(number)
    print(f"     #{number} after a merge pinned to the stale head: {after['state']}; {said}")
    # The message wraps, maybe inside a word, so compare without spaces.
    check(f"m on #{number} after a push is refused and says to reload",
          after["state"] == "OPEN" and "changedsinceyouloadedit;pressRtoreload" in "".join(said.split()),
          (after, said))
    pane.keys("R")
    # The warning hides the status bar's "Loading…" or "Refreshing…" while
    # it shows.
    pane.wait(lambda s: not re.search("Loading|Refreshing|Couldn't", s), timeout=30)


if __name__ == "__main__":
    main()
