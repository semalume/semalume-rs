#!/usr/bin/env bash
# Clone a sibling repository at the commit pinned in .github/pins.json.
# Usage: clone_pinned.sh <name> <destination> [pins.json]
set -euo pipefail
name="$1"
dest="$2"
pins="${3:-.github/pins.json}"
repo=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["siblings"][sys.argv[2]]["repository"])' "$pins" "$name")
sha=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["siblings"][sys.argv[2]]["commit"])' "$pins" "$name")
mkdir -p "$dest"
git -C "$dest" init -q
if git -C "$dest" remote | grep -qx origin; then
  git -C "$dest" remote set-url origin "https://github.com/${repo}.git"
else
  git -C "$dest" remote add origin "https://github.com/${repo}.git"
fi
git -C "$dest" fetch -q --depth 1 origin "$sha"
git -C "$dest" checkout -q FETCH_HEAD
actual=$(git -C "$dest" rev-parse HEAD)
if [ "$actual" != "$sha" ]; then
  echo "pin mismatch for $name: $actual != $sha" >&2
  exit 1
fi
echo "checked out $name at pinned $sha"
