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
