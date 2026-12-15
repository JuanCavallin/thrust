#!/bin/sh
# thrust-board hook shim: find the thrust binary, check its version once per session, exec it.
# A missing or wrong binary must never block a session, so every path exits 0 and only
# SessionStart says anything (one hint the model and the person can read).
event=${1:-}
# A `thrust run` session gets every hook from the runner's --settings already; running them here
# too would apply each one twice.
[ "${THRUST_HEADLESS:-}" = 1 ] && exit 0
home=${THRUST_HOME:-$HOME/.thrust}
cache=$home/version-check
install='install.sh (macOS, Linux) or install.ps1 (Windows) from the thrust-board releases, or `cargo install thrust-board`'

hint() {
  [ "$event" = SessionStart ] || exit 0
  printf '{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"%s"}}\n' "thrust-board: $1 Board hooks are off for this session."
  exit 0
}

# Lookup order: $THRUST_BIN, the plugin's binaryPath option (Claude Code exports userConfig
# values to hooks as CLAUDE_PLUGIN_OPTION_<KEY uppercased>; the key as spelled is a fallback),
# then PATH.
bin=
for c in "${THRUST_BIN:-}" "${CLAUDE_PLUGIN_OPTION_BINARYPATH:-}" "${CLAUDE_PLUGIN_OPTION_binaryPath:-}"; do
  if [ -n "$c" ] && [ -f "$c" ] && [ -x "$c" ]; then bin=$c; break; fi
done
[ -n "$bin" ] || bin=$(command -v thrust 2>/dev/null) || bin=
[ -n "$bin" ] || hint "the thrust binary was not found (THRUST_BIN, the binaryPath option, PATH). Install it with $install."

# The range file may lack a trailing newline; a missing file means any version.
lo= hi=
{ read -r lo hi || [ -n "$hi" ]; } 2>/dev/null < "${0%/*}/required-version" || { lo='>=0.0.0'; hi='<999999.0.0'; }

# x.y.z (prerelease and build suffixes dropped) as "x y z", leading zeros stripped so no field
# reads as octal; fails if malformed.
parts() {
  v=${1%%[-+]*}
  case $v in *[!0-9.]* | '' | .* | *. | *..*) return 1 ;; esac
  IFS=. read -r a b c rest <<END
$v
END
  [ -n "$c" ] && [ -z "$rest" ] || return 1
  for x in "$a" "$b" "$c"; do
    x=${x#"${x%%[!0]*}"}
    printf '%s ' "${x:-0}"
  done
}

# lt "x y z" "x y z": the first is lower, compared field by field.
lt() {
  # shellcheck disable=SC2086 # split the two triples into six fields on purpose
  set -- $1 $2
  [ "$1" -ne "$4" ] && { [ "$1" -lt "$4" ]; return; }
  [ "$2" -ne "$5" ] && { [ "$2" -lt "$5" ]; return; }
  [ "$3" -lt "$6" ]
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
  # Keep [0-9A-Za-z.+-] of the last word, at most 64 characters, with shell builtins only: the
  # hook's PATH may be thin, and the result goes into the hint's JSON.
  rest=${out##* } ver= i=0
  while [ -n "$rest" ] && [ "$i" -lt 64 ]; do
    ch=${rest%"${rest#?}"}
    rest=${rest#?}
    i=$((i + 1))
    case $ch in [0-9A-Za-z.+-]) ver=$ver$ch ;; esac
  done
  res=bad
  n=$(parts "$ver") && l=$(parts "${lo#>=}") && h=$(parts "${hi#<}") &&
    ! lt "$n" "$l" && lt "$n" "$h" && res=ok
  mkdir -p "$home" 2>/dev/null &&
    printf '%s|%s|%s|%s\n' "$bin" "$lo $hi" "$res" "$ver" > "$cache.$$" 2>/dev/null &&
    mv -f "$cache.$$" "$cache" 2>/dev/null
  rm -f "$cache.$$" 2>/dev/null
fi
[ "$res" = ok ] || hint "thrust ${ver:-(no version)} is outside the range this plugin needs ($lo $hi). Upgrade with $install, or update the plugin."

exec "$bin" hook "$event"
