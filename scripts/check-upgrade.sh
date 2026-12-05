#!/bin/sh
# Runs `hemlock upgrade` against fake Homebrew, cargo and shell-installer
# layouts in a temp dir, with fake curl, brew and cargo first on PATH that
# record their arguments. Never runs a real upgrade and never touches your
# Rex config, ~/.cargo or Homebrew.
#   sh scripts/check-upgrade.sh [path/to/hemlock]
set -eu
bin=${1:-target/debug/hemlock}
case $bin in /*) ;; *) bin=$(pwd)/$bin ;; esac
current=$("$bin" --version | awk '{print $2}')
tmp=$(mktemp -d "${TMPDIR:-/tmp}/hemlock-upgrade.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/fake" "$tmp/home" "$tmp/rex"

export FAKE_LOG="$tmp/calls.log" FAKE_NEW="$tmp/new-hemlock" FAKE_TAG FAKE_API=200
export HOME="$tmp/home" HEMLOCK_HOME="$tmp/home" REX_CONFIG="$tmp/rex/init.lua"
export PATH="$tmp/fake:$PATH"
unset XDG_CONFIG_HOME CARGO_HOME

# The release a fake upgrade installs: records how it's run.
cat > "$FAKE_NEW" <<'EOF'
#!/bin/sh
echo "new hemlock $*" >> "$FAKE_LOG"
if [ "${1:-}" = --version ]; then echo "hemlock 9.9.9"; fi
EOF

# curl: the releases API answers $FAKE_API with $FAKE_TAG; the installer
# URL serves a script that puts the new release in the install dir.
cat > "$tmp/fake/curl" <<'EOF'
#!/bin/sh
echo "curl $*" >> "$FAKE_LOG"
case "$*" in
*api.github.com*)
  case $FAKE_API in
  200) printf '{"tag_name":"%s","name":"x"}\n200' "$FAKE_TAG" ;;
  000) echo "curl: (6) Could not resolve host: api.github.com" >&2; printf '\n000'; exit 6 ;;
  *) echo "curl: (56) The requested URL returned error: $FAKE_API" >&2; printf '\n%s' "$FAKE_API"; exit 56 ;;
  esac ;;
*hemlock-rex-installer.sh*)
  cat <<'INSTALLER'
echo "installer dir=$HEMLOCK_REX_INSTALL_DIR no_modify_path=$HEMLOCK_REX_NO_MODIFY_PATH" >> "$FAKE_LOG"
rm -f "$HEMLOCK_REX_INSTALL_DIR/bin/hemlock"
cp "$FAKE_NEW" "$HEMLOCK_REX_INSTALL_DIR/bin/hemlock"
INSTALLER
  ;;
*) echo "unexpected curl $*" >&2; exit 2 ;;
esac
EOF

# brew: links a new Cellar version, as `brew upgrade` does.
cat > "$tmp/fake/brew" <<'EOF'
#!/bin/sh
echo "brew $*" >> "$FAKE_LOG"
mkdir -p "$FAKE_BREW/Cellar/hemlock/9.9.9/bin"
cp "$FAKE_NEW" "$FAKE_BREW/Cellar/hemlock/9.9.9/bin/hemlock"
ln -sfn "$FAKE_BREW/Cellar/hemlock/9.9.9/bin/hemlock" "$FAKE_BREW/bin/hemlock"
EOF

# cargo: replaces the binary in $CARGO_HOME/bin, as `cargo install` does.
cat > "$tmp/fake/cargo" <<'EOF'
#!/bin/sh
echo "cargo $*" >> "$FAKE_LOG"
rm -f "$CARGO_HOME/bin/hemlock"
cp "$FAKE_NEW" "$CARGO_HOME/bin/hemlock"
EOF
chmod +x "$FAKE_NEW" "$tmp/fake/curl" "$tmp/fake/brew" "$tmp/fake/cargo"

crates2='{"installs":{"hemlock-rex 0.1.1 (registry+https://github.com/rust-lang/crates.io-index)":{"bins":["hemlock"]}}}'

# A fresh layout of the given kind; sets $installed to the binary to run.
layout() {
  root="$tmp/$1"
  rm -rf "$root" "$FAKE_LOG"
  touch "$FAKE_LOG"
  export CARGO_HOME="$root/cargo" XDG_CONFIG_HOME="$root/config" FAKE_BREW="$root/brew"
  case $1 in
  cargo | shell)
    mkdir -p "$CARGO_HOME/bin"
    cp "$bin" "$CARGO_HOME/bin/hemlock"
    installed="$CARGO_HOME/bin/hemlock"
    if [ "$1" = cargo ]; then printf '%s\n' "$crates2" > "$CARGO_HOME/.crates2.json"; fi ;;
  receipt)
    mkdir -p "$root/opt/bin" "$XDG_CONFIG_HOME/hemlock-rex"
    cp "$bin" "$root/opt/bin/hemlock"
    printf '{"install_prefix":"%s","install_layout":"cargo-home","binaries":["hemlock"]}\n' \
      "$root/opt" > "$XDG_CONFIG_HOME/hemlock-rex/hemlock-rex-receipt.json"
    installed="$root/opt/bin/hemlock" ;;
  brew)
    mkdir -p "$FAKE_BREW/Cellar/hemlock/$current/bin" "$FAKE_BREW/bin"
    cp "$bin" "$FAKE_BREW/Cellar/hemlock/$current/bin/hemlock"
    ln -s "$FAKE_BREW/Cellar/hemlock/$current/bin/hemlock" "$FAKE_BREW/bin/hemlock"
    installed="$FAKE_BREW/bin/hemlock" ;;
  unknown)
    mkdir -p "$root/build"
    cp "$bin" "$root/build/hemlock"
    installed="$root/build/hemlock" ;;
  esac
}

fail() {
  echo "--- FAILED: $*" >&2
  echo "--- calls:" >&2
  cat "$FAKE_LOG" >&2
  exit 1
}

# expect <exit status> <pattern> <hemlock args...>: runs the installed
# binary, which must exit with that status and print a matching line.
expect() {
  want=$1 pattern=$2
  shift 2
  set +e
  out=$("$installed" "$@" 2>&1)
  got=$?
  set -e
  printf '%s\n' "$out" | sed 's/^/    /'
  [ "$got" -eq "$want" ] || fail "exit $got, wanted $want"
  printf '%s\n' "$out" | grep -q -- "$pattern" || fail "no line matching: $pattern"
}

called() { grep -q -- "$1" "$FAKE_LOG" || fail "no call matching: $1"; }
not_called() { ! grep -q -- "$1" "$FAKE_LOG" || fail "unexpected call matching: $1"; }

# Puts HemLock's managed block in the throwaway init.lua, or removes it.
in_rex() {
  rm -f "$REX_CONFIG"
  if [ "$1" = yes ]; then "$bin" rex install --no-reload > /dev/null; fi
}

echo "--- up to date (exit 0)"
layout cargo
FAKE_TAG="v$current"
expect 0 '^Up to date' upgrade --check
not_called '^cargo'

echo "--- a dev build ahead of the release doesn't downgrade"
FAKE_TAG=v0.0.1
expect 0 'newer than the latest release' upgrade
not_called '^cargo'

FAKE_TAG=v9.9.9
echo "--- cargo: --check names the command and exits 1"
expect 1 'cargo install hemlock-rex --locked' upgrade --check
called 'Accept: application/vnd.github+json'
not_called '^cargo'

echo "--- cargo: --dry-run prints and runs nothing"
in_rex yes
expect 0 'rex install' upgrade --dry-run
not_called '^cargo'

echo "--- cargo: upgrades, then the new binary reinstalls the plugin"
expect 0 'hemlock rex doctor' upgrade
called '^cargo install hemlock-rex --locked$'
called '^new hemlock rex install$'

echo "--- cargo: no managed block, so no reinstall"
layout cargo
in_rex no
expect 0 'is now hemlock 9.9.9' upgrade
called '^cargo install'
not_called 'new hemlock rex install'

echo "--- Homebrew: brew upgrade through the Cellar link"
layout brew
in_rex yes
expect 0 'installed with Homebrew' upgrade
called '^brew upgrade SurajAdsul/tap/hemlock$'
called '^new hemlock rex install$'

echo "--- shell installer into CARGO_HOME (cargo didn't record it)"
layout shell
expect 0 'installed with the shell installer' upgrade
called 'curl .*releases/latest/download/hemlock-rex-installer.sh'
called "^installer dir=$CARGO_HOME no_modify_path=1$"
called '^new hemlock rex install$'

echo "--- shell installer elsewhere, found by its receipt"
layout receipt
expect 0 'installed with the shell installer' upgrade
called "^installer dir=$tmp/receipt/opt no_modify_path=1$"

echo "--- unknown install: lists the commands, runs none"
layout unknown
expect 0 'brew upgrade SurajAdsul/tap/hemlock' upgrade
not_called '^brew'
not_called '^cargo'
not_called 'installer'
expect 1 "can't tell how it was installed" upgrade --check

echo "--- rate limit"
layout cargo
FAKE_API=403
expect 2 'rate limit' upgrade --check
expect 1 'rate limit' upgrade
not_called '^cargo'

echo "--- offline"
FAKE_API=000
expect 2 "couldn't reach GitHub .*(Could not resolve host: api.github.com)" upgrade --check

echo "--- no releases"
FAKE_API=404
expect 1 'no published release' upgrade

echo "--- the hl link: made beside the upgraded hemlock on PATH"
FAKE_API=200
layout cargo
in_rex no
PATH="$CARGO_HOME/bin:$PATH" expect 0 'hl runs HemLock' upgrade
[ "$(readlink "$CARGO_HOME/bin/hl")" = hemlock ] || fail "no hl -> hemlock in $CARGO_HOME/bin"

echo "--- the hl link: Homebrew's goes in bin, never the Cellar"
layout brew
in_rex no
PATH="$FAKE_BREW/bin:$PATH" expect 0 'hl runs HemLock' upgrade
[ "$(readlink "$FAKE_BREW/bin/hl")" = hemlock ] || fail "no hl -> hemlock in $FAKE_BREW/bin"
[ ! -e "$FAKE_BREW/Cellar/hemlock/9.9.9/bin/hl" ] || fail "hl landed in the Cellar"

echo "--- the hl link: another hl is left alone"
layout cargo
in_rex no
printf 'other' > "$CARGO_HOME/bin/hl"
PATH="$CARGO_HOME/bin:$PATH" expect 0 'alias hl=hemlock' upgrade
[ "$(cat "$CARGO_HOME/bin/hl")" = other ] || fail "the other hl was changed"

echo "--- all upgrade checks passed"
