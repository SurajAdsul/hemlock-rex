"""Keeps the scripts' git off the repo they were started from.

A git hook or `git rebase --exec` exports GIT_DIR and its kin naming the
real repo; inherited, they make git, gh and hl in a script's temp repo
read and write the real one instead (an `init` there once set
core.bare=true). Each script calls scrub() before it builds any env.
"""

import os

REPO_VARS = (
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
)


def scrub():
    for var in REPO_VARS:
        os.environ.pop(var, None)
