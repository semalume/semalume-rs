#!/bin/sh
# Memory budget gate: runs the CLI tokenize command on a generated ~50 KB JSON
# document and fails when peak RSS exceeds CLI_JSON_50KB_PEAK_RSS_BUDGET_BYTES
# (20 MiB). Usage: scripts/check_memory_budget.sh BINARY [ARTIFACTS_DIR]
# ARTIFACTS_DIR defaults to $ROOT/../build/artifacts. Prints a JSON
# semalume.memory-budget-gate report on stdout.
set -eu
BIN="${1:?usage: check_memory_budget.sh BINARY [ARTIFACTS_DIR]}"
ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
ARTIFACTS="${2:-$ROOT/../build/artifacts}"
GRAMMAR="$ARTIFACTS/languages/json/json.parg.json"
CLASSIFICATION="$ARTIFACTS/languages/json/json.smls.json"
if [ ! -f "$GRAMMAR" ] || [ ! -f "$CLASSIFICATION" ]; then
  echo "check_memory_budget: missing json artifacts under $ARTIFACTS" >&2
  exit 1
fi
WORKDIR="$(mktemp -d)"
cleanup() {
  rm -f "$WORKDIR/input.json" "$WORKDIR/time.txt"
  rmdir "$WORKDIR" 2>/dev/null || true
}
trap cleanup EXIT
awk 'BEGIN{printf "{"; for(i=0;i<700;i++){if(i>0)printf ","; printf "\"key_%04d\":{\"name\":\"item_%04d\",\"active\":%s,\"score\":%d,\"tags\":[\"alpha\",\"beta\"]}", i,i,(i%2==0?"true":"false"),i}; printf "}\n"}' > "$WORKDIR/input.json"
BYTES="$(wc -c < "$WORKDIR/input.json" | tr -d ' ')"
PEAK=0
case "$(uname -s)" in
  Darwin)
    /usr/bin/time -l "$BIN" tokenize --grammar "$GRAMMAR" --classification "$CLASSIFICATION" --input "$WORKDIR/input.json" > /dev/null 2> "$WORKDIR/time.txt"
    PEAK="$(awk '/maximum resident set size/ {print $1; exit}' "$WORKDIR/time.txt")"
    ;;
  *)
    if [ -x /usr/bin/time ]; then
      /usr/bin/time -f '%M' -o "$WORKDIR/time.txt" "$BIN" tokenize --grammar "$GRAMMAR" --classification "$CLASSIFICATION" --input "$WORKDIR/input.json" > /dev/null
      PEAK="$(awk '{print $1 * 1024; exit}' "$WORKDIR/time.txt")"
    else
      echo "check_memory_budget: /usr/bin/time is required" >&2
      exit 1
    fi
    ;;
esac
BUDGET=$((20 * 1024 * 1024))
if [ -z "$PEAK" ] || [ "$PEAK" -le 0 ]; then
  echo "check_memory_budget: could not determine peak RSS" >&2
  exit 1
fi
if [ "$PEAK" -le "$BUDGET" ]; then WITHIN=true; else WITHIN=false; fi
printf '{"kind":"semalume.memory-budget-gate","schema_version":"1.0.0","workload":"cli-json-50kb","input_bytes":%s,"peak_rss_bytes":%s,"budget_bytes":%s,"within_budget":%s}\n' "$BYTES" "$PEAK" "$BUDGET" "$WITHIN"
if [ "$WITHIN" != true ]; then
  echo "check_memory_budget: peak RSS $PEAK exceeds budget $BUDGET" >&2
  exit 1
fi
