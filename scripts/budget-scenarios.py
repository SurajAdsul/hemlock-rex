#!/usr/bin/env python3
"""Measures what a scripted session costs on GitHub's own counters.

Runs one scenario with HemLock (`--tool hl --bin PATH`) or leaf (`--tool
leaf`, as installed, its config and cache untouched) in a throwaway Rex
session, and reads GitHub's GraphQL points and REST requests before, every
15 s during, and after (`budget_meter`, which spends nothing). HemLock runs
with a temp HEMLOCK_HOME and HEMLOCK_GH_RECORD, so its own requests are
listed one per line beside the counters. Fake pbcopy and open come first on
PATH. The session is destroyed at the end.

    python3 scripts/budget-scenarios.py SCENARIO --tool hl|leaf [--bin PATH]
        --label NAME --out DIR [--pr N] [--minutes M] [--rest S]

Scenarios:
  scroll   cli/cli's list, resting on each of 30 rows
  tabs     cli/cli's list: open 5 PRs and visit every tab, the diff too
  watch    hemlock-sandbox#PR on the Checks tab with its running job open,
           for M minutes (push a commit to start a run first)
  stuck    hemlock-sandbox#PR (a pending status that never reports) on the
           Checks tab for M minutes
  two      two panes on cli/cli's list resting on the same 10 rows, then
           both on hemlock-sandbox#PR's Checks tab for M minutes
"""

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import budget_meter  # noqa: E402
import gitenv  # noqa: E402

gitenv.scrub()

SHELL = "com.superlogical.terminal.shell"
LEAF = os.path.expanduser("~/.local/bin/leaf")
SANDBOX = "SurajAdsul/hemlock-sandbox"
DOWN, ENTER, CTRL_C = "\x1b[B", "\r", "\x03"
ROW = re.compile(r"#\d+\s*$", re.M)
# The page's tabs and how each tool reaches them.
KEYS = {
    "hl": {"summary": "1", "timeline": "2", "comments": "3", "checks": "4", "code": "5"},
    "leaf": {"summary": "1", "timeline": "2", "comments": "3", "checks": "5", "code": "4"},
}


def rex(method, args):
    out = subprocess.run(["rex", "api", "call", method, "-"], input=json.dumps(args),
                         capture_output=True, text=True, check=True)
    return json.loads(out.stdout) if out.stdout.strip() else {}


def screen(session, block):
    return subprocess.run(["rex", "capture", "-s", session, "-b", block],
                          capture_output=True, text=True).stdout


def write(session, block, data):
    rex("block.method", {"session_id": session, "block_id": block, "method": "write",
                         "args": {"data": data}})


def wait_for(session, block, test, timeout):
    deadline = time.time() + timeout
    while True:
        shown = screen(session, block)
        if test(shown) or time.time() > deadline:
            return shown
        time.sleep(0.1)


class Run:
    def __init__(self, args):
        self.args = args
        self.tmp = tempfile.mkdtemp(prefix="hl-budget.", dir="/tmp")
        self.home = os.path.join(self.tmp, "h")
        self.record = os.path.abspath(os.path.join(args.out, f"{args.scenario}-{args.label}.record.jsonl"))
        self.shots = []
        self.samples = []
        self.stop = threading.Event()
        fakebin = os.path.join(self.tmp, "bin")
        os.makedirs(fakebin)
        os.makedirs(self.home)
        for name in ("pbcopy", "open"):
            path = os.path.join(fakebin, name)
            with open(path, "w") as f:
                f.write(f"#!/bin/sh\ncat > /dev/null; echo \"$@\" >> '{self.tmp}/{name}.log'\n")
            os.chmod(path, 0o755)
        self.path = f"{fakebin}:{os.environ['PATH']}"
        self.repos = {}
        if os.path.exists(self.record):
            os.remove(self.record)

    def repo(self, slug):
        """A temp checkout-less git repo whose origin is `slug`."""
        if slug not in self.repos:
            path = os.path.join(self.tmp, slug.replace("/", "-"))
            subprocess.run(["git", "init", "-q", "-b", "budget", path], check=True)
            subprocess.run(["git", "-C", path, "remote", "add", "origin", f"https://github.com/{slug}"],
                           check=True)
            self.repos[slug] = path
        return self.repos[slug]

    def pane(self, session, cwd):
        env = ["/usr/bin/env", f"PATH={self.path}", "PS1=budget%# "]
        if self.args.tool == "hl":
            env += [f"HEMLOCK_HOME={self.home}", f"HEMLOCK_GH_RECORD={self.record}"]
        block = rex("session.new_window", {"session_id": session, "layout": {"block": {
            "flavor": SHELL, "label": "pane", "options": {"cwd": cwd,
                                                          "command": env + ["/bin/zsh", "-f", "-i"]}}}})
        block = block["block_ids"][0]
        wait_for(session, block, lambda s: "budget%" in s, 10)
        return block

    def command(self, what):
        """The shell line that starts the tool on `what`: the list (None) or
        a sandbox PR number."""
        if self.args.tool == "hl":
            return f"{os.path.abspath(self.args.bin)} pr" + (f" {SANDBOX}#{what}" if what else "")
        return f"{LEAF} pr" + (f" https://github.com/{SANDBOX}/pull/{what}" if what else "")

    def shot(self, session, block, name):
        self.shots.append((name, screen(session, block)))

    def sampler(self):
        while not self.stop.wait(15):
            self.samples.append(budget_meter.sample())

    # Scenarios. Each drives already-open panes; rests are the same for
    # both tools.

    def start_list(self, session, block):
        write(session, block, self.command(None) + ENTER)
        shown = wait_for(session, block, lambda s: len(ROW.findall(s)) >= 10, 60)
        time.sleep(3)
        return shown

    def scroll(self, session, blocks, rows=30):
        for block in blocks:
            self.start_list(session, block)
        self.shot(session, blocks[0], "list")
        for _ in range(rows):
            for block in blocks:
                write(session, block, DOWN)
            time.sleep(self.args.rest)
        time.sleep(10)
        self.shot(session, blocks[0], "after scroll")

    def tabs(self, session, blocks):
        block = blocks[0]
        keys = KEYS[self.args.tool]
        self.start_list(session, block)
        for n in range(5):
            if n:
                write(session, block, DOWN)
            time.sleep(self.args.rest)
            write(session, block, ENTER)
            time.sleep(4)
            for tab in ("timeline", "comments", "checks"):
                write(session, block, keys[tab])
                time.sleep(3)
            write(session, block, keys["code"])
            time.sleep(3)
            if self.args.tool == "hl":
                # HemLock's Code tab lists the files; Enter opens the diff.
                write(session, block, ENTER)
                time.sleep(5)
            self.shot(session, block, f"pr {n + 1} code")
            # Out of the diff, then back to the list.
            for _ in range(2):
                write(session, block, "q")
                time.sleep(1.5)
            self.shot(session, block, f"pr {n + 1} back")
        time.sleep(5)

    def open_checks(self, session, block, pr, job):
        write(session, block, self.command(pr) + ENTER)
        time.sleep(6)
        write(session, block, KEYS[self.args.tool]["checks"])
        time.sleep(3)
        if job:
            write(session, block, ENTER)
            time.sleep(2)
        self.shot(session, block, "checks")

    def watch(self, session, blocks, job=True):
        self.open_checks(session, blocks[0], self.args.pr, job)
        end = time.time() + self.args.minutes * 60
        while time.time() < end:
            time.sleep(min(60, max(0, end - time.time())))
            self.shot(session, blocks[0], f"t+{int(self.args.minutes * 60 - (end - time.time()))}s")

    def stuck(self, session, blocks):
        self.watch(session, blocks, job=False)

    def two(self, session, blocks):
        self.scroll(session, blocks, rows=10)
        for block in blocks:
            write(session, block, CTRL_C)
            wait_for(session, block, lambda s: s.rstrip().endswith("budget%"), 5)
        for block in blocks:
            self.open_checks(session, block, self.args.pr, True)
        time.sleep(self.args.minutes * 60)
        for i, block in enumerate(blocks):
            self.shot(session, block, f"pane {i + 1} checks end")

    def go(self):
        a = self.args
        panes = 2 if a.scenario == "two" else 1
        cwd = self.repo("cli/cli") if a.scenario in ("scroll", "tabs", "two") else self.tmp
        before = budget_meter.sample()
        self.samples.append(before)
        sampler = threading.Thread(target=self.sampler, daemon=True)
        sampler.start()
        started = time.time()
        created = rex("session.create", {"label": f"hemlock-budget-{a.scenario}", "initial_windows": [
            {"window_label": "idle", "layout": {"block": {"flavor": SHELL, "label": "idle",
                                                          "options": {"cwd": self.tmp,
                                                                      "command": ["sleep", "7200"]}}}}]})
        session = created["session_id"]
        try:
            blocks = [self.pane(session, cwd) for _ in range(panes)]
            getattr(self, a.scenario)(session, blocks)
            for block in blocks:
                write(session, block, CTRL_C)
                write(session, block, "q")
                wait_for(session, block, lambda s: s.rstrip().endswith("budget%"), 5)
        finally:
            rex("session.destroy", {"session_id": session})
        ran = time.time() - started
        # Replies still on their way when the viewer quit land on the
        # counters within a few seconds.
        time.sleep(5)
        self.stop.set()
        after = budget_meter.sample()
        self.samples.append(after)
        points, gdetail = budget_meter.spend(self.samples, "graphql")
        rest, cdetail = budget_meter.spend(self.samples, "core")
        result = {"scenario": a.scenario, "tool": a.tool, "label": a.label, "bin": a.bin,
                  "pr": a.pr, "minutes": a.minutes, "rest": a.rest, "seconds": round(ran, 1),
                  "points": points, "rest_requests": rest, "graphql_counters": gdetail,
                  "core_counters": cdetail, "samples": self.samples}
        if a.tool == "hl" and os.path.exists(self.record):
            result["record"] = summarize(self.record)
        base = os.path.join(a.out, f"{a.scenario}-{a.label}")
        with open(base + ".json", "w") as f:
            json.dump(result, f, indent=1)
        with open(base + ".shots.txt", "w") as f:
            for name, shown in self.shots:
                f.write(f"===== {name} =====\n{shown}\n")
        print(json.dumps({k: result[k] for k in ("scenario", "label", "seconds", "points",
                                                  "rest_requests")} | {"record": result.get("record", {}).get("totals")}))


def summarize(path):
    lines = [json.loads(l) for l in open(path) if l.strip()]
    by = {}
    totals = {"requests": len(lines), "graphql": 0, "core": 0, "not_modified": 0, "failed": 0}
    for l in lines:
        key = f"{l['trigger']} {l['what']}"
        by[key] = by.get(key, 0) + 1
        if l.get("budget") in ("graphql", "core"):
            totals[l["budget"]] += 1
        if l.get("status") == 304:
            totals["not_modified"] += 1
        elif l.get("exit") not in (0, None):
            totals["failed"] += 1
    return {"totals": totals, "by": dict(sorted(by.items(), key=lambda kv: -kv[1]))}


def main():
    p = argparse.ArgumentParser()
    p.add_argument("scenario", choices=["scroll", "tabs", "watch", "stuck", "two"])
    p.add_argument("--tool", choices=["hl", "leaf"], required=True)
    p.add_argument("--bin")
    p.add_argument("--label", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--pr", type=int)
    p.add_argument("--minutes", type=float, default=15)
    p.add_argument("--rest", type=float, default=3)
    args = p.parse_args()
    if args.tool == "hl" and not args.bin:
        p.error("--bin is needed with --tool hl")
    os.makedirs(args.out, exist_ok=True)
    Run(args).go()


if __name__ == "__main__":
    main()
