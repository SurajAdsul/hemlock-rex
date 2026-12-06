#!/usr/bin/env python3
"""Tabulates budget-scenarios.py runs: GitHub's counters and, for HemLock,
its own request record priced by measured cost.

GitHub's counters move for every tool on the token, so over a long run
they include other tools' spend; the record lists only HemLock's own
requests. Each GraphQL request is priced by what its query measured
(scripts/budget-costs.py, 2026-12-06: the full repo listing 3, the full
queue 6, the queue's issues 2, every other document 1, as
`github::points` has it); a REST request costs 1 unless GitHub answered
304, which moved the core counter by 0. Records from before the queue's
documents had names of their own say `Queue` for all three.

    python3 scripts/budget-report.py DIR
"""

import glob
import json
import os
import sys

FULL = {"RepoPrs": 3, "QueuePrs": 6, "QueueIssues": 2, "Queue": 6}


def price(line):
    if line.get("budget") == "core" or (line.get("budget") is None and not line["what"].startswith("graphql")):
        return 0, 0 if line.get("status") == 304 else 1
    name = line["what"].split(" ", 1)[1] if line["what"].startswith("graphql ") else ""
    if line["trigger"] == "list-quick":
        return 1, 0
    return FULL.get(name, 1), 0


def main():
    out = sys.argv[1]
    rows = []
    for path in sorted(glob.glob(os.path.join(out, "*.json"))):
        r = json.load(open(path))
        if "scenario" not in r:
            continue
        row = {"scenario": r["scenario"], "label": r["label"], "minutes": round(r["seconds"] / 60, 1),
               "counter_points": r["points"], "counter_rest": r["rest_requests"]}
        record = path[:-5] + ".record.jsonl"
        if os.path.exists(record):
            points = rest = asks = not_modified = 0
            for l in open(record):
                line = json.loads(l)
                p, q = price(line)
                points += p
                rest += q
                asks += 1
                not_modified += line.get("status") == 304
            row.update({"priced_points": points, "charged_rest": rest, "requests": asks,
                        "not_modified": not_modified})
        rows.append(row)
    keys = ["scenario", "label", "minutes", "counter_points", "counter_rest", "priced_points",
            "charged_rest", "requests", "not_modified"]
    print("\t".join(keys))
    for row in rows:
        print("\t".join(str(row.get(k, "")) for k in keys))


if __name__ == "__main__":
    main()
