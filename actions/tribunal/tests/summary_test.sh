#!/usr/bin/env bash
HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/helper.sh"
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
export RUNNER_TEMP="$TMP" GITHUB_STEP_SUMMARY="$TMP/summary.md" GITHUB_EVENT_PATH="$TMP/event.json"
mkdir -p "$TMP/tribunal"
echo '{"pull_request":{"number":12},"repository":{"private":true}}' > "$GITHUB_EVENT_PATH"
echo 'Posted REQUEST_CHANGES: https://github.com/acme/web-app/pull/12' > "$TMP/tribunal/post.log"
bash "$HERE/../run.sh" summary
assert_ok "a posted review is shown as posted" grep -qF '✅ posted' "$GITHUB_STEP_SUMMARY"
assert_ok "it keeps its review link" grep -qF 'https://github.com/acme/web-app/pull/12' "$GITHUB_STEP_SUMMARY"
echo 'Posted REQUEST CHANGES: https://github.com/acme/web-app/pull/12' > "$TMP/tribunal/post.log"
: > "$GITHUB_STEP_SUMMARY"
bash "$HERE/../run.sh" summary
assert_ok "a multiword verdict is shown as posted too" grep -qF '✅ posted' "$GITHUB_STEP_SUMMARY"
echo '{"headSha":"aaaa1111","verdict":"COMMENT","report":"Report quoting `secret_call()`","findings":[]}' > "$TMP/tribunal/run.json"
printf '| finding with `secret_call()` |\n' > "$TMP/tribunal/findings-table.md"
: > "$GITHUB_STEP_SUMMARY"
bash "$HERE/../run.sh" summary
assert_ok "a private repository's summary shows the report" grep -qF 'Report quoting' "$GITHUB_STEP_SUMMARY"
assert_ok "a private repository's summary shows the findings table" grep -qF 'finding with' "$GITHUB_STEP_SUMMARY"
assert_fail "the old review mode line is gone" grep -qF 'Review mode' "$GITHUB_STEP_SUMMARY"
for event in '{"pull_request":{"number":12},"repository":{"private":false}}' '{"pull_request":{"number":12}}'; do
  echo "$event" > "$GITHUB_EVENT_PATH"
  : > "$GITHUB_STEP_SUMMARY"
  bash "$HERE/../run.sh" summary
  assert_fail "a public repository's summary hides the report ($event)" grep -qF 'secret_call' "$GITHUB_STEP_SUMMARY"
  assert_ok "and says why ($event)" grep -qF 'withheld' "$GITHUB_STEP_SUMMARY"
  assert_ok "and keeps the status ($event)" grep -qF 'posted' "$GITHUB_STEP_SUMMARY"
done
finish_tests
