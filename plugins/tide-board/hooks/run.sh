#!/bin/sh
# tide-board hook shim: find the tide binary, check its version once per session, exec it.
# A missing or wrong binary must never block a session, so every path exits 0 and only
# SessionStart says anything (one hint the model and the person can read).
event=${1:-}
home=${TIDE_HOME:-$HOME/.tide}
cache=$home/version-check
install='install.sh (macOS, Linux) or install.ps1 (Windows) from the tide-board releases, or `cargo install tide-board`'

hint() {
  [ "$event" = SessionStart ] || exit 0
  printf '{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"%s"}}\n' "tide-board: $1 Board hooks are off for this session."
  exit 0
}

# Lookup order: $TIDE_BIN, the plugin's binaryPath option (Claude Code exports userConfig
# values to hooks as CLAUDE_PLUGIN_OPTION_<KEY uppercased>), then PATH.
bin=
for c in "${TIDE_BIN:-}" "${CLAUDE_PLUGIN_OPTION_BINARYPATH:-}"; do
  if [ -n "$c" ] && [ -f "$c" ] && [ -x "$c" ]; then bin=$c; break; fi
done
[ -n "$bin" ] || bin=$(command -v tide 2>/dev/null) || bin=
[ -n "$bin" ] || hint "the tide binary was not found (TIDE_BIN, the binaryPath option, PATH). Install it with $install."

read -r lo hi < "${0%/*}/required-version" 2>/dev/null || { lo='>=0.0.0'; hi='<999.0.0'; }

# x.y.z (prerelease and build suffixes dropped) as one comparable number; empty if malformed.
num() {
  v=${1%%[-+]*}
  case $v in *[!0-9.]* | '' | .* | *. | *..*) return 1 ;; esac
  IFS=. read -r a b c rest <<EOF
$v
EOF
  [ -n "$c" ] && [ -z "$rest" ] || return 1
  echo $(((a * 1000 + b) * 1000 + c))
}

# The cache holds one line, bin|range|result|version. SessionStart always re-checks; other
# events trust it unless the binary, the range or the binary's mtime changed since.
res= ver=
if [ "$event" != SessionStart ] && [ -f "$cache" ] && [ ! "$bin" -nt "$cache" ]; then
  IFS='|' read -r c_bin c_range c_res c_ver < "$cache"
  if [ "$c_bin" = "$bin" ] && [ "$c_range" = "$lo $hi" ]; then res=$c_res ver=$c_ver; fi
fi
if [ -z "$res" ]; then
  out=$("$bin" --version </dev/null 2>/dev/null) || out=
  ver=${out##* }
  ver=$(printf '%s' "$ver" | tr -cd '0-9A-Za-z.+-')
  res=bad
  n=$(num "$ver") && l=$(num "${lo#>=}") && h=$(num "${hi#<}") &&
    [ "$n" -ge "$l" ] && [ "$n" -lt "$h" ] && res=ok
  mkdir -p "$home" 2>/dev/null &&
    printf '%s|%s|%s|%s\n' "$bin" "$lo $hi" "$res" "$ver" > "$cache.$$" 2>/dev/null &&
    mv -f "$cache.$$" "$cache" 2>/dev/null
  rm -f "$cache.$$" 2>/dev/null
fi
[ "$res" = ok ] || hint "tide ${ver:-(no version)} is outside the range this plugin needs ($lo $hi). Upgrade with $install, or update the plugin."

exec "$bin" hook "$event"
