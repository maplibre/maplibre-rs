#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
pin_file="$repo_root/scripts/style-spec-pin.json"
repo=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["repository"])' "$pin_file")
commit=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["commit"])' "$pin_file")

checkout="$(mktemp -d)"
trap 'rm -rf "$checkout"' EXIT

git -C "$checkout" init -q
git -C "$checkout" remote add origin "$repo"
git -C "$checkout" sparse-checkout set src/reference/v8.json test/integration/expression/tests LICENSE.txt
git -C "$checkout" fetch -q --depth 1 --filter=blob:none origin "$commit"
git -C "$checkout" checkout -q FETCH_HEAD

cp "$checkout/src/reference/v8.json" "$repo_root/maplibre/style-spec-v8.json"
cp "$checkout/LICENSE.txt" "$repo_root/maplibre/tests/expressions/LICENSE-maplibre-style-spec.txt"
cp -R "$checkout/test/integration/expression/tests/"* "$repo_root/maplibre/tests/expressions/"
printf '%s\n' "$commit" > "$repo_root/maplibre/tests/expressions/PIN"
printf '%s\n' "$commit" > "$repo_root/render-tests/STYLE_SPEC_PIN"

echo "synced maplibre-style-spec@$commit: $(find "$repo_root/maplibre/tests/expressions" -name test.json | wc -l | tr -d ' ') expression tests"
