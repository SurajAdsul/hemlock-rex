#!/bin/sh
# Installs HemLock into a throwaway Rex config and asks Rex to load it.
# Never touches your real Rex config or HemLock library.
#   sh scripts/check-rex-install.sh [path/to/hemlock]
set -eu
bin=${1:-target/debug/hemlock}
case $bin in /*) ;; *) bin=$(pwd)/$bin ;; esac
tmp=$(mktemp -d "${TMPDIR:-/tmp}/hemlock-check.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/rex" "$tmp/home"
printf -- '-- user config\nrex.bind("cmd+0", "client.font.reset")\n' > "$tmp/rex/init.lua"
cp "$tmp/rex/init.lua" "$tmp/original.lua"
export REX_CONFIG="$tmp/rex/init.lua" HEMLOCK_HOME="$tmp/home"

"$bin" rex install --no-reload
"$bin" rex install --no-reload
echo "--- init.lua after installing twice"
cat "$REX_CONFIG"
echo "--- plugin dir"
ls "$tmp/rex/plugins/hemlock"
echo "--- rex config check"
(cd "$tmp" && rex config check | sed -n '1,8p')

echo "--- rex config check with a broken config.toml (expect no hemlock actions)"
printf '[features.prompts]\nkeys = { nope = "x" }\n' > "$tmp/home/config.toml"
(cd "$tmp" && rex config check | sed -n '1,8p')
rm "$tmp/home/config.toml"

"$bin" rex uninstall --no-reload
if cmp -s "$REX_CONFIG" "$tmp/original.lua" && [ ! -e "$tmp/rex/plugins/hemlock" ]; then
  echo "--- uninstall restored init.lua byte for byte and removed the plugin dir"
else
  echo "--- uninstall left changes behind" >&2
  exit 1
fi

# doctor against this throwaway config. The running Rex server loaded your
# real init.lua, so rex-server warns and the actions/keys checks skip.
# expect <exit status> <pattern>: runs doctor, which must exit with that
# status and print a line matching the pattern.
expect() {
  set +e
  out=$("$bin" rex doctor 2>&1)
  got=$?
  set -e
  printf '%s\n' "$out"
  if [ "$got" -ne "$1" ] || ! printf '%s\n' "$out" | grep -q -- "$2"; then
    echo "--- expected exit $1 and a line matching: $2" >&2
    exit 1
  fi
}

"$bin" rex install --no-reload >/dev/null
echo "--- doctor on a fresh install (expect exit 0)"
expect 0 '^pass  plugin-files'

echo "--- doctor with a stale plugin file"
echo '-- edited' >> "$tmp/rex/plugins/hemlock/prompts.lua"
expect 1 '^FAIL  plugin-files .*prompts.lua differs'
"$bin" rex install --no-reload >/dev/null

echo "--- doctor with a bad config.toml"
printf '[features.prompts]\nkeys = { nope = "x" }\n' > "$tmp/home/config.toml"
expect 1 '^FAIL  plan .*prompts.nope'
rm "$tmp/home/config.toml"

echo "--- doctor with a broken prompt file (a warning: exit 0)"
mkdir -p "$tmp/home/prompts"
printf -- '---\npinned: 12\n---\nbody\n' > "$tmp/home/prompts/broken.md"
expect 0 'broken.md: pinned must be 1 to 9'
rm "$tmp/home/prompts/broken.md"

echo "--- doctor when the block's bin is gone"
mkdir -p "$tmp/bin"
cp "$bin" "$tmp/bin/hemlock"
"$tmp/bin/hemlock" rex install --no-reload >/dev/null
rm "$tmp/bin/hemlock"
expect 1 "^FAIL  bin .*/bin/hemlock, which isn't an executable file"

echo "--- doctor with no managed block"
"$bin" rex uninstall --no-reload >/dev/null
expect 1 '^FAIL  init-block .*has no `-- >>> hemlock >>>` block'
