#!/bin/sh
# Records real `git diff` output for the patch parser's tests into
# src/diff/fixtures/, from a temp repo built here. Rerun it after changing
# a case; the tests read the files it writes.
#   sh scripts/diff-fixtures.sh
set -eu
out=$(cd "$(dirname "$0")/.." && pwd)/src/diff/fixtures
tmp=$(mktemp -d "${TMPDIR:-/tmp}/hemlock-fixtures.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$out"
cd "$tmp"

export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
# A hook or `git rebase --exec` exports these naming the real repo.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES
git init -q -b main
git config user.email fixtures@example.com
git config user.name fixtures
# The flags HemLock passes, so the fixtures look like what it parses.
diff() {
  git diff --no-color --no-ext-diff --no-textconv --find-renames \
    --src-prefix=a/ --dst-prefix=b/ --full-index "$@"
}

# One file, two hunks with function context, and a renamed file that
# also changed.
cat > lib.rs <<'EOF'
use std::fmt;

fn total(items: &[u32]) -> u32 {
    let mut sum = 0;
    for item in items {
        sum += item;
    }
    sum
}

fn unchanged_one() {}
fn unchanged_two() {}
fn unchanged_three() {}
fn unchanged_four() {}
fn unchanged_five() {}

fn main() {
    let retries = 3;
    println!("{}", retries);
}
EOF
seq 1 20 > numbers.txt
printf 'keep me\n' > doomed.txt
printf '#!/bin/sh\necho hi\n' > run.sh
printf 'no newline' > tail.txt
printf 'spaced\n' > 'with space.txt'
printf 'accent\n' > 'café.txt'
printf 'abc\0def' > blob.bin
git add -A
git commit -qm one

sed -i.bak 's/sum += item;/sum += item * 2;/; s/let retries = 3;/let retries = 5;/' lib.rs
rm lib.rs.bak
git mv numbers.txt counted.txt
sed -i.bak 's/^10$/ten/' counted.txt
rm counted.txt.bak
git rm -q doomed.txt
chmod +x run.sh
printf 'no newline, changed' > tail.txt
printf 'spaced, changed\n' > 'with space.txt'
git mv 'café.txt' 'thé.txt'
printf 'abc\0xyz' > blob.bin
printf 'fresh\nfile\n' > added.txt
: > empty.txt
git add -A
diff --cached > "$out/mixed.diff"
git commit -qm two

# A copy, found only with --find-copies-harder.
cp lib.rs lib_copy.rs
git add -A
diff --cached --find-copies-harder > "$out/copy.diff"
git commit -qm three

# Newline at end of file added on one side.
printf 'no newline, changed\n' > tail.txt
git add -A
diff --cached > "$out/eol.diff"
git commit -qm four

# A merge with a conflict resolved by hand: git show prints a combined diff.
git checkout -q -b side
printf 'side\n' > merged.txt
git add -A
git commit -qm side
git checkout -q main
printf 'main\n' > merged.txt
git add -A
git commit -qm main
git merge -q side >/dev/null 2>&1 || true
printf 'resolved\n' > merged.txt
git add -A
git commit -qm merge
git show --no-color --format= HEAD > "$out/combined.diff"

echo "wrote $(ls "$out" | wc -l | tr -d ' ') fixtures to $out"
