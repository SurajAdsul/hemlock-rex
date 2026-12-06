#!/usr/bin/env python3
"""Prices HemLock's GraphQL documents on real PRs, by GitHub's own counters.

For each PR and each document (the list queries, the page's Detail,
Threads and Checks, the head read, and Page: the three page queries merged
into one), it asks `rateLimit(dryRun: true) { cost }`, then runs the real
query `--runs` times with `gh api -i` and reads what `x-ratelimit-used`
moved and how long it took. Reads only. Prints one JSON object.

    python3 scripts/budget-costs.py [--runs N] [--no-real] owner/name#N ...
"""

import json
import os
import re
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def documents():
    out = subprocess.run(
        ["cargo", "test", "--quiet", "--bin", "hemlock", "documents", "--", "--ignored", "--nocapture"],
        cwd=ROOT, capture_output=True, text=True, check=True).stdout
    line = next(l for l in out.splitlines() if l.startswith("DOCUMENTS "))
    return json.loads(line[len("DOCUMENTS "):])


def split(doc):
    """(variables, top-level selection, trailing fragments) of a query."""
    start = doc.index("{", doc.index(")"))
    depth = 0
    for i in range(start, len(doc)):
        depth += {"{": 1, "}": -1}.get(doc[i], 0)
        if depth == 0:
            break
    head = doc[:start]
    variables = head[head.index("(") + 1:head.rindex(")")]
    return variables, doc[start + 1:i], doc[i + 1:]


def merged(docs):
    """Detail, Threads and Checks as one document, each under an alias."""
    parts, fragments = [], []
    for alias, name in (("d", "Detail"), ("t", "Threads"), ("c", "Checks")):
        variables, body, rest = split(docs[name])
        parts.append(re.sub(r"^\s*repository", f"{alias}: repository", body, count=1))
        fragments.append(rest)
    return f"query Page({variables}) {{{''.join(parts)}}}{''.join(fragments)}"


def dry(doc):
    variables, body, rest = split(doc)
    name = doc[:doc.index("(")]
    return f"{name}({variables}) {{ rateLimit(dryRun: true) {{ cost }}{body}}}{rest}"


def gh_graphql(query, variables):
    """(seconds, status line, headers, body) of one `gh api -i graphql`."""
    payload = json.dumps({"query": query, "variables": variables})
    started = time.monotonic()
    out = subprocess.run(["gh", "api", "-i", "graphql", "--input", "-"], input=payload.encode(),
                         capture_output=True)
    took = time.monotonic() - started
    text = out.stdout.decode(errors="replace")
    head, _, body = text.partition("\r\n\r\n")
    headers = {}
    for line in head.splitlines()[1:]:
        if ":" in line:
            k, v = line.split(":", 1)
            headers[k.strip().lower()] = v.strip()
    return took, head.splitlines()[0] if head else "", headers, body


def used_now():
    out = subprocess.run(["gh", "api", "rate_limit"], capture_output=True, text=True, check=True)
    r = json.loads(out.stdout)["resources"]
    return r["graphql"]["used"], r["graphql"]["reset"]


def variables_for(doc_name, owner, name, number, login):
    item = {"owner": owner, "name": name, "number": number}
    repo = {"owner": owner, "name": name, "states": ["OPEN"], "first": 50, "open": True,
            "reviewRequested": f"repo:{owner}/{name} is:pr is:open review-requested:{login}"}
    queue = {"first": 50, "authored": f"is:pr is:open author:{login}",
             "reviewRequested": f"is:pr is:open review-requested:{login}",
             "reviewed": f"is:pr is:open reviewed-by:{login} -author:{login}",
             "assigned": f"is:pr is:open assignee:{login}"}
    if doc_name.startswith("RepoPrs"):
        return repo
    if doc_name == "RepoIssues":
        return {"owner": owner, "name": name, "states": ["OPEN"], "first": 50}
    if doc_name == "QueueIssues":
        return {"first": 50, "issuesAssigned": f"is:issue is:open assignee:{login}",
                "issuesAuthored": f"is:issue is:open author:{login}",
                "issuesMentioned": f"is:issue is:open mentions:{login}"}
    if doc_name.startswith("Queue"):
        return queue
    return item


def main():
    args = sys.argv[1:]
    runs = 3
    real = True
    if "--runs" in args:
        i = args.index("--runs")
        runs = int(args[i + 1])
        del args[i:i + 2]
    if "--no-real" in args:
        args.remove("--no-real")
        real = False
    docs = documents()
    docs["Page"] = merged(docs)
    login = subprocess.run(["gh", "api", "user", "--jq", ".login"], capture_output=True, text=True,
                           check=True).stdout.strip()
    result = {"runs": runs, "prs": {}}
    before = used_now()
    dry_calls = 0
    for target in args:
        repo, number = target.split("#")
        owner, name = repo.split("/")
        per = result["prs"].setdefault(target, {})
        for doc_name, doc in docs.items():
            v = variables_for(doc_name, owner, name, int(number), login)
            _, status, _, body = gh_graphql(dry(doc), v)
            dry_calls += 1
            reply = json.loads(body) if body.strip().startswith("{") else {}
            cost = (reply.get("data") or {}).get("rateLimit", {}).get("cost")
            per[doc_name] = {"dry_cost": cost, "dry_errors": reply.get("errors")}
    after_dry = used_now()
    result["dry_runs"] = {"calls": dry_calls, "used_moved": after_dry[0] - before[0]
                          if after_dry[1] == before[1] else None}
    if real:
        for target in args:
            repo, number = target.split("#")
            owner, name = repo.split("/")
            per = result["prs"][target]
            for doc_name, doc in docs.items():
                v = variables_for(doc_name, owner, name, int(number), login)
                costs, times, sizes = [], [], []
                last = None
                for _ in range(runs + 1):
                    took, status, headers, body = gh_graphql(doc, v)
                    used = int(headers.get("x-ratelimit-used", -1))
                    reset = headers.get("x-ratelimit-reset")
                    if last is not None:
                        costs.append(used - last[0] if reset == last[1] else None)
                        times.append(round(took, 3))
                        sizes.append(len(body))
                    else:
                        # The first run only sets the baseline; its time is
                        # kept apart since nothing before it pairs a cost.
                        per[doc_name]["first_s"] = round(took, 3)
                    last = (used, reset)
                    if '"errors"' in body[:200]:
                        per[doc_name]["errors"] = body[:300]
                per[doc_name].update({"real_costs": costs, "seconds": times, "bytes": sizes})
    print(json.dumps(result, indent=1))


if __name__ == "__main__":
    main()
