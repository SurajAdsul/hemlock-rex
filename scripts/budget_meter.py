"""Reads GitHub's rate-limit counters for the gh token without spending.

GitHub keeps more than one GraphQL counter for a token (probed 2026-12-06:
two, with different reset times, and each reply moves only the one that
served it), and `gh api rate_limit` shows only one of them. So the GraphQL
side is read with `rateLimit(dryRun: true)`, which costs 0 points and is
served by either counter, until every counter has been seen. The core
(REST) side has one counter, read with `gh api rate_limit`, which is free.

A counter is keyed by its reset time; a window that rolls over starts a
new key. `spend` adds up what each counter moved between samples.
"""

import calendar
import json
import subprocess
import time

PROBE = "query { rateLimit(dryRun: true) { used resetAt } }"


def _epoch(stamp):
    """GitHub's UTC `resetAt` as seconds since the epoch. `calendar.timegm`
    reads the time as UTC; `time.mktime` reads it as local time, an hour
    off while daylight saving is on."""
    return calendar.timegm(time.strptime(stamp, "%Y-%m-%dT%H:%M:%SZ"))


def graphql(tries=16, want=2):
    """{reset epoch: used} for each GraphQL counter seen in `tries` probes,
    stopping once `want` distinct counters have answered."""
    seen = {}
    for _ in range(tries):
        out = subprocess.run(["gh", "api", "graphql", "-f", f"query={PROBE}"],
                             capture_output=True, text=True)
        try:
            rate = json.loads(out.stdout)["data"]["rateLimit"]
        except (ValueError, KeyError, TypeError):
            continue
        reset = _epoch(rate["resetAt"])
        seen[reset] = max(seen.get(reset, 0), rate["used"])
        if len(seen) >= want:
            break
    return seen


def core():
    out = subprocess.run(["gh", "api", "rate_limit"], capture_output=True, text=True, check=True)
    c = json.loads(out.stdout)["resources"]["core"]
    return {c["reset"]: c["used"]}


def sample():
    return {"t": time.time(), "graphql": graphql(), "core": core()}


def _key(counters, reset):
    """The key in `counters` naming the same window as `reset` (resets read
    from different replies can differ by a second)."""
    for k in counters:
        if abs(int(k) - int(reset)) <= 5:
            return k
    return None


def spend(samples, budget):
    """What `budget` moved across `samples`, in time order. A counter's
    move is its last used minus its first; a window first seen after the
    first sample, while an earlier window has passed its reset, started
    during the run, so all its used counts. Returns (total, detail)."""
    first, last = {}, {}
    for s in samples:
        for reset, used in s[budget].items():
            k = _key(first, reset)
            if k is None:
                first[reset] = (s["t"], used)
                last[reset] = used
            else:
                last[k] = max(last[k], used)
    start = samples[0]["t"]
    t0_resets = [int(r) for r in samples[0][budget]]
    total, detail = 0, {}
    for k, (seen_at, used0) in first.items():
        new_window = seen_at > start and t0_resets and int(k) > max(t0_resets) + 600
        moved = last[k] if new_window else last[k] - used0
        detail[str(k)] = {"first": used0, "last": last[k], "new_window": bool(new_window),
                          "moved": moved}
        total += moved
    return total, detail
