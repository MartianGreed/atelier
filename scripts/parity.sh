#!/usr/bin/env bash
# Diff the Rust build's non-interactive output against the pre-migration Zig
# binary. Build the reference once with:
#
#   git checkout zig-final && zig build -Doptimize=ReleaseFast \
#     && cp zig-out/bin/atelier /tmp/atelier-zig
#
# Each command runs against its own pristine $HOME so the shipped default
# config is what gets parsed (a customized ~/.atelier/config.yaml legitimately
# reports different binding counts).
set -uo pipefail

ZIG=${ZIG_BIN:-/tmp/atelier-zig}
RUST=${RUST_BIN:-target/debug/atelier}

if [[ ! -x "$ZIG" ]]; then
  echo "reference binary not found at $ZIG" >&2
  exit 1
fi

# `agents` is deliberately excluded: the Zig build fails to probe binaries that
# are installed and exit 0 (it reports only some of claude/codex/opencode/pi),
# so its output is not a valid oracle. See scripts/README or the migration plan.
COMMANDS=(
  "--help" "-h" "--version" "-V"
  "config" "config --help" "config path" "config check"
  "state" "state --help" "state check"
  "agents --help"
  "bogus"
)

fail=0
for cmd in "${COMMANDS[@]}"; do
  zhome=$(mktemp -d); rhome=$(mktemp -d)
  z=$(HOME="$zhome" $ZIG $cmd 2>&1); zrc=$?
  r=$(HOME="$rhome" $RUST $cmd 2>&1); rrc=$?
  # Normalize the temp home paths before comparing.
  z=${z//$zhome/HOME}; r=${r//$rhome/HOME}
  rm -rf "$zhome" "$rhome"

  if [[ "$z" == "$r" && "$zrc" == "$rrc" ]]; then
    printf 'ok    : %-18s (rc=%d)\n' "$cmd" "$zrc"
  else
    fail=1
    printf 'DRIFT : %-18s (zig rc=%d, rust rc=%d)\n' "$cmd" "$zrc" "$rrc"
    diff <(printf '%s\n' "$z") <(printf '%s\n' "$r") | sed 's/^/        /'
  fi
done

exit $fail
