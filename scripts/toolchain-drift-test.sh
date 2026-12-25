#!/usr/bin/env bash
# Regression cases for toolchain-drift.sh. The comment-continuation
# cases are the point: Docker drops full-line comments before
# joining continuations, so an override after a comment ending in a
# backslash is a live instruction and must be refused, not
# swallowed into the comment.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
printf '[toolchain]\nchannel = "1.2.3"\n' > "$tmp/rust-toolchain.toml"

failures=0
case_rc() {
  name="$1" want="$2" content="$3"
  printf '%s' "$content" > "$tmp/Dockerfile"
  if bash scripts/toolchain-drift.sh "$tmp/Dockerfile" \
      "$tmp/rust-toolchain.toml" > "$tmp/out" 2>&1; then
    got=0
  else
    got=$?
  fi
  if [ "$got" -ne "$want" ]; then
    echo "::error::$name: exit $got, expected $want"
    cat "$tmp/out"
    failures=$((failures + 1))
  fi
}

pin='ARG RUST_VERSION=1.2.3
'
case_rc "plain pin" 0 "$pin"
case_rc "exact reference" 0 "${pin}RUN rustup install \"\${RUST_VERSION}\"
"
case_rc "comment naming the pin" 0 "${pin}# RUST_VERSION=9.9.9 is not an assignment
"
case_rc "ENV override" 1 "${pin}ENV RUST_VERSION=9.9.9
"
case_rc "comment backslash before ENV override" 1 "${pin}# comment \\
ENV RUST_VERSION=9.9.9
"
case_rc "indented comment backslash before ENV override" 1 "${pin}  # comment \\
ENV RUST_VERSION=9.9.9
"
case_rc "comment backslash before second pin" 1 "${pin}# comment \\
ARG RUST_VERSION=9.9.9
"
case_rc "comment inside ENV continuation" 1 "${pin}ENV RUST_VERSION=\\
# comment \\
9.9.9
"
case_rc "drifted pin" 1 'ARG RUST_VERSION=9.9.9
'

case_rc "name split across continuation" 1 "${pin}ENV RUST_\\
VERSION=9.9.9
"
case_rc "blank line inside continuation" 1 "${pin}ENV RUST_\\

VERSION=9.9.9
"
case_rc "doubled backslash continuation" 1 "${pin}ENV RUST_\\\\
VERSION=9.9.9
"
case_rc "trailing spaces after continuation" 1 "${pin}ENV RUST_\\   
VERSION=9.9.9
"
case_rc "escaped name" 1 "${pin}ENV RUST\_VERSION=9.9.9
"
case_rc "backslash escape directive" 0 "# escape=\\
$pin"
case_rc "backtick escape directive" 1 "# escape=\`
$pin"

case_rc "backtick escape directive with trailing comment" 1 "# escape=\` # comment
$pin"
case_rc "backtick escape directive with trailing junk" 1 "# escape=\` junk
$pin"

[ "$failures" -eq 0 ] || exit 1
echo "toolchain-drift regression cases pass"
