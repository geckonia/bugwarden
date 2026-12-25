#!/usr/bin/env bash
# Dockerfile RUST_VERSION pin must match rust-toolchain.toml channel.
# Fail closed: the plain pin and exact ${RUST_VERSION} references are
# the only permitted occurrences; any other form (ENV either
# separator, bare/quoted/multi-assignment ARG or ENV, lowercase or
# indented instruction, continuation-joined or escaped name, shell
# assignment) can override the pin at build time and is refused.
set -euo pipefail
fail() { echo "::error::$*" >&2; exit 1; }
# Optional path arguments exist for toolchain-drift-test.sh fixtures;
# CI and release call this with no arguments.
dockerfile="${1:-Dockerfile}"
toolchain="${2:-rust-toolchain.toml}"
case "$dockerfile" in /*) ;; *) dockerfile="$PWD/$dockerfile" ;; esac
case "$toolchain" in /*) ;; *) toolchain="$PWD/$toolchain" ;; esac
cd "$(dirname "$0")/.."
python3 - "$dockerfile" <<'PYEOF' || fail "Dockerfile must carry exactly one plain ARG RUST_VERSION=x.y.z line and no other RUST_VERSION assignment"
import re, sys

raw = open(sys.argv[1]).read().splitlines()
# A non-backslash escape directive changes the continuation token
# this script joins on; refuse it rather than judge a different
# file than the builder reads.
for line in raw:
    if not line.strip():
        continue
    if not line.lstrip().startswith("#"):
        break
    # Anything after escape= that is not exactly one backslash is
    # refused, trailing comment included: buildah honours the
    # first token where BuildKit rejects the line outright.
    directive = re.fullmatch(
        r"#\s*escape\s*=\s*(.*)", line.strip(), re.IGNORECASE
    )
    if directive and directive.group(1).strip() != "\\":
        print(f"refusing escape directive: {line}", file=sys.stderr)
        sys.exit(1)
# Docker drops full-line comments and blank lines before joining
# continuations, so a comment ending in a backslash does not
# swallow the instruction after it and a blank line does not end
# a continuation. Drop them first or those instructions are never
# judged as the builder sees them.
lines = [
    line
    for line in raw
    if line.strip() and not line.lstrip().startswith("#")
]
# Join continuation lines exactly as Docker does: trailing
# whitespace after the escape token is trimmed, the token is
# removed, and the next line is appended with nothing inserted,
# so a name split across lines rejoins into one token. A doubled
# backslash still ends in the escape token.
logical, buf = [], ""
for line in lines:
    stripped = line.rstrip()
    if stripped.endswith("\\"):
        buf += stripped[:-1]
    else:
        logical.append(buf + line)
        buf = ""
if buf:
    logical.append(buf)

pins = 0
for line in logical:
    if re.fullmatch(r"ARG RUST_VERSION=[0-9]+\.[0-9]+\.[0-9]+", line):
        pins += 1
        continue
    # Exact variable references do not assign. Judge a de-escaped
    # copy too: RUST\_VERSION is the same name to the builder.
    deescaped = re.sub(r"\\(.)", r"\1", line)
    rest = deescaped.replace("${RUST_VERSION}", "").replace("$RUST_VERSION", "")
    if "RUST_VERSION" in rest:
        print(f"refusing non-pin RUST_VERSION occurrence: {line}", file=sys.stderr)
        sys.exit(1)
sys.exit(0 if pins == 1 else 1)
PYEOF
pins=$(sed -nE 's/^ARG RUST_VERSION=([0-9]+\.[0-9]+\.[0-9]+)$/\1/p' "$dockerfile")
channel=$(python3 - "$toolchain" <<'PYEOF'
import sys, tomllib
with open(sys.argv[1], "rb") as fh:
    print(tomllib.load(fh)["toolchain"]["channel"])
PYEOF
) || fail "no toolchain channel in rust-toolchain.toml"
[ "$pins" = "$channel" ] ||
  fail "Dockerfile RUST_VERSION $pins drifts from rust-toolchain.toml channel $channel"
echo "Dockerfile RUST_VERSION matches channel $channel"
