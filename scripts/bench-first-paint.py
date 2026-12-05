#!/usr/bin/env python3
"""Times `hl pr`'s first paint with no cache, for one or more binaries,
interleaved so GitHub's own speed drifts evenly across them.

Each run starts the viewer in a throwaway Rex session (labelled
hemlock-bench), in a temp git repo whose origin is cli/cli, with an empty
HEMLOCK_HOME, and measures the time until PR rows are on screen, and until
the full listing (CI, reviews) is ("updated just now"). Reads only.

    python3 scripts/bench-first-paint.py RUNS BIN [BIN ...]
"""

import json
import os
import re
import statistics
import subprocess
import sys
import tempfile
import time

import gitenv

gitenv.scrub()

SHELL = "com.superlogical.terminal.shell"
ROW = re.compile(r"#(\d+)\s*$", re.M)


def rex(method, args):
    out = subprocess.run(["rex", "api", "call", method, "-"], input=json.dumps(args),
                         capture_output=True, text=True, check=True)
    return json.loads(out.stdout) if out.stdout.strip() else {}


def screen(session, block):
    return subprocess.run(["rex", "capture", "-s", session, "-b", block], capture_output=True, text=True).stdout


def write(session, block, data):
    rex("block.method", {"session_id": session, "block_id": block, "method": "write", "args": {"data": data}})


def wait_for(session, block, test, timeout):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if test(screen(session, block)):
            return True
        time.sleep(0.03)
    return False


def main():
    runs, bins = int(sys.argv[1]), [os.path.abspath(b) for b in sys.argv[2:]]
    tmp = tempfile.mkdtemp(prefix="hl-bench.", dir="/tmp")
    repo = os.path.join(tmp, "repo")
    os.makedirs(repo)
    subprocess.run(["git", "-C", repo, "init", "-q", "-b", "bench"], check=True)
    subprocess.run(["git", "-C", repo, "remote", "add", "origin", "https://github.com/cli/cli"], check=True)
    session = rex("session.create", {"label": "hemlock-bench", "initial_windows": [{"window_label": "w", "layout": {
        "block": {"flavor": SHELL, "label": "b", "options": {"cwd": repo, "command": [
            "/usr/bin/env", "PS1=bench%# ", "/bin/zsh", "-f", "-i"]}}}}]})
    sid, block = session["session_id"], session["initial_windows"][0]["block_ids"][0]
    times = {b: [] for b in bins}
    full = {b: [] for b in bins}
    try:
        wait_for(sid, block, lambda s: "bench%" in s, 10)
        for i in range(runs):
            for b in bins:
                home = os.path.join(tmp, f"home-{i}-{bins.index(b)}")
                write(sid, block, "clear\r")
                time.sleep(0.3)
                start = time.time()
                write(sid, block, f"HEMLOCK_HOME={home} {b} pr\r")
                ok = wait_for(sid, block, lambda s: ROW.search(s) is not None, 30)
                times[b].append(time.time() - start if ok else float("nan"))
                ok = wait_for(sid, block, lambda s: "updated just now" in s, 30)
                full[b].append(time.time() - start if ok else float("nan"))
                write(sid, block, "\x03")
                wait_for(sid, block, lambda s: s.rstrip().endswith("bench%"), 5)
    finally:
        rex("session.destroy", {"session_id": sid})
    for b in bins:
        print(b)
        for name, ts in (("rows on screen", times[b]), ("full listing", full[b])):
            print(f"  {name}: median {statistics.median(ts):.2f}s  min {min(ts):.2f}  "
                  f"max {max(ts):.2f}  n={len(ts)}  all={[round(t, 2) for t in ts]}")


if __name__ == "__main__":
    main()
