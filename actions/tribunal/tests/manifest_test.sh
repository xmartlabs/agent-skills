#!/usr/bin/env bash
# Checks the tribunal action's manifests for mistakes actionlint does not catch: GitHub evaluates
# `${{ }}` everywhere in an action manifest, descriptions included, and fails to load the action
# when an expression names a context actions cannot use (for example `secrets`).
HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/helper.sh"
echo "tribunal action manifest_test:"

# Prints "file:line" for each `${{` inside a description (the key's line and its continuation).
expressions_in_descriptions() {
  python3 - "$@" <<'PY'
import re, sys
for path in sys.argv[1:]:
    desc_indent = None
    for n, line in enumerate(open(path), 1):
        indent = len(line) - len(line.lstrip())
        if desc_indent is not None and line.strip() and indent <= desc_indent:
            desc_indent = None
        if re.match(r"\s*description:", line):
            desc_indent = indent
        if desc_indent is not None and "${{" in line:
            print(f"{path}:{n}")
PY
}

# Prints "file: name" for each context an action manifest cannot read.
forbidden_contexts() {
  grep -HnoE '\$\{\{[^}]*\b(secrets|vars)\.' "$@" || true
}

MANIFESTS=()
while IFS= read -r f; do MANIFESTS+=("$f"); done < <(find "$HERE/.." -name action.yml | sort)
assert_ok "there are action manifests to check" test "${#MANIFESTS[@]}" -gt 0
assert_eq "no expression inside a description" "" "$(expressions_in_descriptions "${MANIFESTS[@]}")"
assert_eq "no secrets or vars context in an action" "" "$(forbidden_contexts "${MANIFESTS[@]}")"

# defaults FILE: "name=default" for each input of an action manifest, sorted by name.
defaults() {
  python3 - "$1" <<'PY'
import re, sys
section, name, found = None, None, {}
for line in open(sys.argv[1]):
    if re.match(r"\S", line):
        section = line.split(":")[0]
    elif section == "inputs" and re.match(r"  [\w-]+:\s*$", line):
        name = line.strip()[:-1]; found[name] = ""
    elif section == "inputs" and name and re.match(r"    default:", line):
        found[name] = line.split(":", 1)[1].strip()
for k in sorted(found):
    print(f"{k}={found[k]}")
PY
}

ACTION="$HERE/../action.yml" GATE="$HERE/../gate/action.yml"
assert_ok "there is a gate action" test -f "$GATE"
SHARED="$(defaults "$ACTION" | grep -E '^(github-token|claude-token|anthropic-api-key|label|paths|once|drafts|human-review-check|human-review-on-skip)=')"
assert_eq "the action has every shared input" 9 "$(printf '%s\n' "$SHARED" | grep -c .)"
assert_eq "the gate takes the action's shared inputs, with the same defaults" "$SHARED" "$(defaults "$GATE" 2>/dev/null)"
assert_eq "paths defaults to any file" "paths=''" "$(printf '%s\n' "$SHARED" | grep '^paths=')"
assert_eq "once defaults to true" "once='true'" "$(printf '%s\n' "$SHARED" | grep '^once=')"
assert_eq "drafts defaults to false" "drafts='false'" "$(printf '%s\n' "$SHARED" | grep '^drafts=')"
assert_eq "the human review check is off by default" "human-review-check='off'" "$(printf '%s\n' "$SHARED" | grep '^human-review-check=')"
assert_eq "carry is the skipped-commit default" "human-review-on-skip='carry'" "$(printf '%s\n' "$SHARED" | grep '^human-review-on-skip=')"
assert_ok "the gate outputs run" grep -qE '^  run:' "$GATE"
assert_ok "the gate runs the action's own gate" grep -qF 'bash "$GITHUB_ACTION_PATH/../run.sh" gate' "$GATE"
# gate_env FILE: the env lines of the step with `id: gate`, unindented.
gate_env() {
  awk '/^    - id: gate$/ { g = 1; next } g && /^    - / { g = 0 } g && /^        [A-Z_]+: / { sub(/^ +/, ""); print }' "$1" 2>/dev/null
}
assert_eq "the gate computes the credential as the action does" \
  "$(gate_env "$ACTION" | grep '^HAS_CLAUDE_AUTH:')" "$(gate_env "$GATE" | grep '^HAS_CLAUDE_AUTH:')"
for v in GH_TOKEN INPUT_LABEL INPUT_PATHS INPUT_ONCE INPUT_DRAFTS INPUT_HUMAN_REVIEW_CHECK INPUT_HUMAN_REVIEW_ON_SKIP; do
  assert_ok "the action's gate step gets $v" grep -q "^$v: \${{ inputs\." <(gate_env "$ACTION")
  assert_eq "the gate action passes $v as the action does" \
    "$(gate_env "$ACTION" | grep "^$v:")" "$(gate_env "$GATE" | grep "^$v:")"
done

# Structured settings are supplied only to trusted setup; review uses saved validated args.
for input in tribunal-version verdict findings-check fail-on human-review-check human-review-on-skip model effort concurrency; do
  env_name="INPUT_$(printf '%s' "$input" | tr '[:lower:]-' '[:upper:]_')"
  assert_ok "the action declares $input" grep -q "^  $input:" "$ACTION"
  assert_ok "setup receives $input" grep -qF "$env_name: \${{ inputs.$input }}" "$ACTION"
done
EXPECTED_INPUTS="anthropic-api-key claude-token concurrency drafts effort fail-on findings-check github-token human-review-check human-review-on-skip label model needs-human-label once paths tribunal-version upload-run upload-transcripts verdict"
assert_eq "the action has exactly the kept inputs" "$EXPECTED_INPUTS" "$(defaults "$ACTION" | cut -d= -f1 | tr '\n' ' ' | sed 's/ $//')"
assert_eq "the action has exactly the kept outputs" "posted blocking should-fix needs-human approval" \
  "$(awk '/^outputs:/ { o = 1; next } /^[^ ]/ { o = 0 } o && /^  [a-z-]+:$/ { sub(/^  /, ""); sub(/:$/, ""); printf "%s ", $0 }' "$ACTION" | sed 's/ $//')"
assert_ok "a run that does not post leaves a pending comment" grep -qF 'run.sh" fallback' "$ACTION"
assert_ok "cancelled runs do not post fallback comments" grep -qF '!cancelled()' "$ACTION"
for step in restore baseline human-review-skip; do
  assert_fail "the removed step $step is not wired" grep -qF "run.sh\" $step" "$ACTION"
done
assert_fail "no step reads the old pipeline's inputs" grep -qE 'inputs\.(reviewer|conventions-token|codex|openai-api-key|codex-model|bot-comments|max-panels|max-agents|max-output-tokens|prior-verify|lens-samples|typecheck-dir|review-mode)\b' "$ACTION"
assert_fail "bundled needs no action ref lookup" grep -qF 'github.action_ref' "$ACTION"
assert_eq "bundled is the version default" "tribunal-version='bundled'" "$(defaults "$ACTION" | grep '^tribunal-version=')"
assert_eq "comment is the verdict default" "verdict='comment'" "$(defaults "$ACTION" | grep '^verdict=')"
# The findings check is opt-in, and only a posted review leaves one.
assert_eq "the findings check is off by default" "findings-check='off'" "$(defaults "$ACTION" | grep '^findings-check=')"
assert_ok "the findings check follows a successful post only, and not when off" \
  grep -qF "if: steps.gate.outputs.run == 'true' && steps.post.outcome == 'success' && inputs.findings-check != 'off'" "$ACTION"
assert_ok "the findings check is wired" grep -qF 'run: bash "$GITHUB_ACTION_PATH/run.sh" findings-check' "$ACTION"
assert_ok "the action outputs the blocking count" grep -qF 'value: ${{ steps.findings.outputs.blocking }}' "$ACTION"
assert_ok "the action outputs the should-fix count" grep -qF 'value: ${{ steps.findings.outputs.should-fix }}' "$ACTION"
# The human review status: set after a posted review, and cleared by an approval on a review event.
assert_ok "the human review status follows a successful post only, and only when on" \
  grep -qF "if: steps.gate.outputs.run == 'true' && steps.post.outcome == 'success' && inputs.human-review-check == 'on'" "$ACTION"
assert_ok "the human review status is wired" grep -qF 'run: bash "$GITHUB_ACTION_PATH/run.sh" human-review-check' "$ACTION"
assert_ok "the approval step runs only when the gate says approval" grep -qF "if: steps.gate.outputs.approval == 'true'" "$ACTION"
assert_ok "the approval step is wired" grep -qF 'run: bash "$GITHUB_ACTION_PATH/run.sh" human-review-approve' "$ACTION"
assert_eq "the approval step comes right after the gate" "gate human-review-approve" \
  "$(grep -oE 'run\.sh" [a-z-]+' "$ACTION" | sed 's/run\.sh" //' | head -2 | tr '\n' ' ' | sed 's/ $//')"
assert_ok "the action outputs approval from the gate" grep -qF 'value: ${{ steps.gate.outputs.approval }}' "$ACTION"
assert_ok "the gate outputs approval" grep -qF 'value: ${{ steps.gate.outputs.approval }}' "$GATE"

# The README documents every input and output, and names no exact action tag: tags and the
# Tribunal version each one bundles live in RELEASES.md, so a release does not leave the README stale.
README="$HERE/../README.md"
for input in $(defaults "$ACTION" | cut -d= -f1); do
  assert_ok "the README's inputs table has $input" grep -qF "| \`$input\` |" "$README"
done
for output in $(awk '/^outputs:/ { o = 1; next } /^[^ ]/ { o = 0 } o && /^  [a-z-]+:$/ { sub(/^  /, ""); sub(/:$/, ""); print }' "$ACTION"); do
  assert_ok "the README's outputs table has $output" grep -qF "| \`$output\` |" "$README"
done
assert_fail "the README names no exact action tag" grep -qE 'tribunal-action-v1\.[0-9]+\.[0-9]+' "$README"

finish_tests
