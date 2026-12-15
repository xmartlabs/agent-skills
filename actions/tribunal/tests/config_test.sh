#!/usr/bin/env bash
HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/helper.sh"
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
export RUNNER_TEMP="$TMP"
RUN="$HERE/../run.sh"
assert_ok "default configuration validates" bash "$RUN" validate
for setting in INPUT_TRIBUNAL_VERSION=114.0.0 INPUT_VERDICT=approve INPUT_FINDINGS_CHECK=on INPUT_CONCURRENCY=0 INPUT_CONCURRENCY=NaN INPUT_EFFORT=invalid INPUT_MODEL=--post INPUT_HUMAN_REVIEW_CHECK=maybe INPUT_HUMAN_REVIEW_ON_SKIP=fail INPUT_FAIL_ON=blockers; do
  assert_fail "invalid $setting is rejected" env "$setting" bash "$RUN" validate
done
assert_ok "structured overrides validate" env INPUT_TRIBUNAL_VERSION=116.0.0 INPUT_VERDICT=no-approve INPUT_FINDINGS_CHECK=enforce INPUT_CONCURRENCY=2 INPUT_EFFORT=high INPUT_MODEL=claude-model bash "$RUN" validate
assert_ok "human review settings validate" env INPUT_HUMAN_REVIEW_CHECK=on INPUT_HUMAN_REVIEW_ON_SKIP=pending bash "$RUN" validate
assert_ok "inputs the action no longer has are ignored" env INPUT_REVIEW_MODE=delta INPUT_CODEX=maybe INPUT_LENS_SAMPLES=5 bash "$RUN" validate
assert_fail "needs-human-label equal to label is rejected" env INPUT_NEEDS_HUMAN_LABEL=tribunal bash "$RUN" validate
assert_ok "a needs-human-label of its own validates" env INPUT_NEEDS_HUMAN_LABEL="needs human" bash "$RUN" validate
for level in none blocker should nit; do assert_ok "fail-on $level validates" env INPUT_FAIL_ON=$level bash "$RUN" validate; done
finish_tests
