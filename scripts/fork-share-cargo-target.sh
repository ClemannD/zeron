#!/usr/bin/env bash
# Make Rust builds in this repository's Zeron worktrees share the main
# checkout's target folder.
#
#   scripts/fork-share-cargo-target.sh [worktrees-folder]
#
# Zeron puts a chat's worktree at <worktrees-folder>/<repo>/<name>
# (~/.zeron/worktrees by default, or ZERON_WORKTREES_DIR). Cargo reads config
# from every parent folder of where it runs, so one file at
# <worktrees-folder>/<repo>/.cargo/config.toml points every such worktree's
# root-workspace builds at <main checkout>/target. apps/zgx keeps its own
# target folder (its .cargo/config.toml sets target-dir); the install script
# points zgx release builds at the main checkout's apps/zgx/target.
#
# Builds that share a folder take turns: Cargo waits for the other build's
# lock ("Blocking waiting for file lock"). Switching between worktrees
# rebuilds the workspace's own crates; dependencies are built once.
#
# Writes the file only if it's missing; if a different one is there, prints
# it and stops. To stop sharing, delete that file.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MAIN_ROOT="$(dirname "$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir)")"
WORKTREES="${1:-${ZERON_WORKTREES_DIR:-$HOME/.zeron/worktrees}}"
DIR="$WORKTREES/$(basename "$MAIN_ROOT")/.cargo"
FILE="$DIR/config.toml"

WANT="# Written by scripts/fork-share-cargo-target.sh in $MAIN_ROOT.
# Root-workspace builds in the worktrees under this folder use the main
# checkout's target folder. Delete this file to stop sharing it.
[build]
target-dir = \"$MAIN_ROOT/target\""

if [[ -f "$FILE" ]]; then
  if [[ "$(cat "$FILE")" == "$WANT" ]]; then
    echo "already set up: $FILE"
    exit 0
  fi
  echo "$FILE already exists with other settings; leaving it alone:" >&2
  cat "$FILE" >&2
  exit 1
fi

mkdir -p "$DIR"
printf '%s\n' "$WANT" > "$FILE"
echo "wrote $FILE"
echo "root-workspace builds in $WORKTREES/$(basename "$MAIN_ROOT")/* now use $MAIN_ROOT/target"
