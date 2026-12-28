#!/usr/bin/env bash
# run.sh gate|node-check|validate|prepare|review|needs-human|post|findings-check|human-review-check|human-review-approve|needs-human-label|fallback|summary|fail-on|cleanup: the steps of the tribunal action.
#
# Each step is a subcommand so it can be tested on its own. Everything a run writes lives in one
# job directory under RUNNER_TEMP: HOME (Claude's config), TMPDIR (the pull request's checkout,
# report and transcripts), the binary's data directory and the binary.
# Self-hosted runners are persistent and share a host, so nothing goes to the runner's own HOME.
# pipefail: review and post pipe the binary through `tee`, and its exit status must survive it.
set -u -o pipefail

ACTION_DIR="$(cd "$(dirname "$0")" && pwd)"
PLUGIN="$(cd "$ACTION_DIR/../../plugins/tribunal" && pwd)"
JOB="${RUNNER_TEMP:?RUNNER_TEMP is not set}/tribunal"
GH_VERSION="${TRIBUNAL_GH_VERSION:-2.103.3}"
CLAUDE_CODE_VERSION="${TRIBUNAL_CLAUDE_CODE_VERSION:-2.1.312}"
# Every review the engine posts is signed with this footer, old (`tribunal v115 ...`) and new alike.
FOOTER_MARK='<sub>tribunal '
PENDING_MARKER='<!-- tribunal:pending -->'

selected_paths() {
  if [ -f "$JOB/plugin-path" ]; then PLUGIN="$(cat "$JOB/plugin-path")"; fi
}
selected_paths

log() { echo "tribunal: $*" >&2; }
out() { echo "$1=$2" >> "${GITHUB_OUTPUT:-/dev/null}"; }

# event KEY: a dotted key of the triggering event's payload, empty when absent.
event() {
  python3 - "${GITHUB_EVENT_PATH:?}" "$1" <<'PY'
import json, sys
cur = json.load(open(sys.argv[1]))
for k in sys.argv[2].split('.'):
    cur = cur.get(k) if isinstance(cur, dict) else None
print('' if cur is None else (str(cur).lower() if isinstance(cur, bool) else cur))
PY
}

pr_number() { event pull_request.number; }

# head_sha: the commit the review read (written by the review step), or the triggering event's
# head when this job ran no review.
head_sha() {
  if [ -s "$JOB/head-sha" ]; then cat "$JOB/head-sha"; else event pull_request.head.sha; fi
}

# head_unchanged: whether the pull request's head is still the commit the review read. A step that
# would clear a block (dismiss a change request, remove the needs-human label) runs only then: the
# commits pushed during the review were not reviewed. Fails when the head cannot be read.
head_unchanged() {
  local live
  live="$(gh api "repos/$GITHUB_REPOSITORY/pulls/$(pr_number)" --jq .head.sha)" || return 1
  [ -n "$live" ] && [ "$live" = "$(head_sha)" ]
}

# matches_paths FILE_LIST PATTERNS: exit 0 when a listed file matches an include pattern and no
# exclude pattern (`!glob`). fnmatch semantics: `*` also crosses `/`.
matches_paths() {
  python3 - "$1" "$2" <<'PY'
import fnmatch, sys
files = [l.strip() for l in open(sys.argv[1]) if l.strip()]
pats = [p.strip() for p in sys.argv[2].splitlines() if p.strip()]
inc = [p for p in pats if not p.startswith('!')]
exc = [p[1:] for p in pats if p.startswith('!')]
ok = any(any(fnmatch.fnmatch(f, p) for p in inc) and not any(fnmatch.fnmatch(f, p) for p in exc)
         for f in files)
sys.exit(0 if ok else 1)
PY
}

changed_files() { # FILE
  gh api --paginate "repos/$GITHUB_REPOSITORY/pulls/$(pr_number)/files?per_page=100" \
    --jq '.[].filename' > "$1"
}

# token_login: the github-token's user when it can read one (a PAT or an App's user token; the
# Actions token cannot), else nothing.
token_login() { gh api user --jq .login 2>/dev/null; }

# poster_login: the login the action's reviews are posted as.
poster_login() {
  local login
  login="$(token_login)" && [ -n "$login" ] && { printf '%s' "$login"; return 0; }
  printf '%s' 'github-actions[bot]'
}

# own_reviews FILE: the ids of the pull request's reviews that carry the footer the binary signs
# its posts with, written by the action's own identities: github-actions[bot] and the
# github-token's user when it can read one.
own_reviews() { # FILE [STATE]: with STATE, only the reviews in that state (CHANGES_REQUESTED)
  local own=("github-actions[bot]") login logins state=""
  login="$(token_login)" && [ -n "$login" ] && own+=("$login")
  logins="$(python3 -c 'import json,sys;print(json.dumps(sys.argv[1:]))' "${own[@]}")"
  [ -z "${2:-}" ] || state=" and .state == \"$2\""
  gh api --paginate "repos/$GITHUB_REPOSITORY/pulls/$(pr_number)/reviews?per_page=100" \
    --jq ".[] | select((.user.login as \$l | $logins | index(\$l)) and ((.body // \"\") | contains(\"$FOOTER_MARK\"))$state) | .id" \
    > "$1"
}

# The rules, in order: no pull request, a fork or no credential skips; the action's label forces a
# review and another label skips; any other event (the caller's `on:` chose it) runs unless the
# pull request is a draft, no changed file matches `paths`, or `once` and the action reviewed it.
# A repository counts as private only when the event says so. Anything else, a public repository or an
# event without the field, is treated as public: what the review produced (run record, report, logs,
# transcripts) can quote code, and a public repository's artifacts and job summaries can be read by
# anyone signed in.
public_repo() { [ "$(event repository.private)" != true ]; }

cmd_gate() {
  decide() { log "gate: $1"; out run "$2"; }
  # A separate gate job does not run `validate`, and a value it ignored (`true`, `On`) would post no
  # skip status, so a required check would wait forever: fail loudly instead.
  case "${INPUT_HUMAN_REVIEW_CHECK:-off}" in
    off|on) ;;
    *) echo "::error::tribunal: human-review-check must be 'off' or 'on', not '$INPUT_HUMAN_REVIEW_CHECK'"; return 1 ;;
  esac
  if [ "${INPUT_HUMAN_REVIEW_CHECK:-off}" = on ]; then
    case "${INPUT_HUMAN_REVIEW_ON_SKIP:-carry}" in
      carry|success|pending) ;;
      *) echo "::error::tribunal: human-review-on-skip must be 'carry', 'success' or 'pending', not '$INPUT_HUMAN_REVIEW_ON_SKIP'"; return 1 ;;
    esac
  fi
  # A commit the gate will not review still gets its human review status, unless the event is a
  # label change: the head did not move, and the status already on it stands.
  skip() {
    decide "$1" false
    case "$(event action)" in labeled|unlabeled) ;; *) cmd_human_review_skip ;; esac
  }
  if public_repo; then
    out public true
    log "gate: public repository (or visibility unknown): no review artifacts and no report in the job summary"
  else
    out public false
  fi
  [ -n "$(pr_number)" ] || { decide "not a pull_request event" false; return 0; }
  [ "$(event pull_request.head.repo.full_name)" = "$GITHUB_REPOSITORY" ] \
    || { decide "fork pull request (no secrets)" false; return 0; }
  # With human-review-check on, a review is not a new head, so it gets no review and no skip status:
  # the approval step decides whether it clears the human review status, and needs no Claude
  # credential. With the check off, a review event follows the rules below.
  if [ "${GITHUB_EVENT_NAME:-}" = pull_request_review ] && [ "${INPUT_HUMAN_REVIEW_CHECK:-off}" = on ]; then
    decide "review event" false
    out approval true
    return 0
  fi
  # Dependabot and similar runs get no secrets: without Claude credentials there is nothing to run.
  [ "${HAS_CLAUDE_AUTH:-}" = true ] \
    || { skip "no claude-token or anthropic-api-key (secrets are not available to this run)"; return 0; }
  if [ "$(event action)" = labeled ]; then
    if [ "$(event label.name)" = "$INPUT_LABEL" ]; then decide "label '$INPUT_LABEL' forces a review" true
    else decide "label '$(event label.name)' is not '$INPUT_LABEL'" false; fi
    return 0
  fi
  if [ "$(event pull_request.draft)" = true ] && [ "${INPUT_DRAFTS:-false}" != true ]; then
    skip "draft pull request (drafts: false); add the '$INPUT_LABEL' label to review it"; return 0
  fi
  mkdir -p "$JOB"
  if [ -n "${INPUT_PATHS:-}" ]; then
    changed_files "$JOB/changed-files.txt" || { log "gate: could not list the pull request's files"; return 1; }
    matches_paths "$JOB/changed-files.txt" "$INPUT_PATHS" \
      || { skip "no changed file matches 'paths'"; return 0; }
  fi
  if [ "${INPUT_ONCE:-true}" = true ]; then
    own_reviews "$JOB/own-reviews.txt" || { log "gate: could not list the pull request's reviews"; return 1; }
    if [ -s "$JOB/own-reviews.txt" ]; then
      skip "already reviewed (once: true); add the '$INPUT_LABEL' label to review again"; return 0
    fi
  fi
  decide "$(event action)" true
}

# release_field KEY [TARGET]: a field of the binary pin in the plugin's rust/release.json
# (TRIBUNAL_RUST_MANIFEST overrides the path, as in the plugin's own launcher).
release_field() {
  python3 - "${TRIBUNAL_RUST_MANIFEST:-$PLUGIN/rust/release.json}" "$@" <<'PY'
import json, sys
m = json.load(open(sys.argv[1]))
if len(sys.argv) == 3:
    print(m[sys.argv[2]])
else:
    print(m["assets"][sys.argv[3]][sys.argv[2]])
PY
}

target() { # TRIBUNAL_TARGET overrides the detection (tests run on other platforms)
  [ -n "${TRIBUNAL_TARGET:-}" ] && { echo "$TRIBUNAL_TARGET"; return 0; }
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) echo x86_64-unknown-linux-musl ;;
    *) log "no tribunal binary for $(uname -s) $(uname -m); use a Linux x64 runner"; return 1 ;;
  esac
}

gh_at_least() { # MAJOR MINOR
  command -v gh >/dev/null || return 1
  gh --version | python3 -c 'import re,sys; m=re.search(r"gh version (\d+)\.(\d+)",sys.stdin.read()); sys.exit(0 if m and (int(m[1]),int(m[2]))>=(int(sys.argv[1]),int(sys.argv[2])) else 1)' "$1" "$2"
}

install_tools() {
  local tools="$JOB/tools"
  mkdir -p "$tools/bin"; echo "$tools/bin" >> "${GITHUB_PATH:-/dev/null}"
  export PATH="$tools/bin:$PATH"
  if ! gh_at_least 2 60; then
    local rel="https://github.com/cli/cli/releases/download/v${GH_VERSION}" tgz="gh_${GH_VERSION}_linux_amd64.tar.gz"
    curl -fsSL -o "$tools/$tgz" "$rel/$tgz"
    curl -fsSL -o "$tools/gh-checksums.txt" "$rel/gh_${GH_VERSION}_checksums.txt"
    (cd "$tools" && grep " $tgz\$" gh-checksums.txt | sha256sum -c -)
    tar -xzf "$tools/$tgz" -C "$tools"
    ln -sf "$tools/gh_${GH_VERSION}_linux_amd64/bin/gh" "$tools/bin/gh"
  fi
  # The pinned Claude CLI, whatever the runner has: the binary was tested against it.
  npm install --silent --no-audit --no-fund --prefix "$tools/claude" "@anthropic-ai/claude-code@${CLAUDE_CODE_VERSION}"
  ln -sf "$tools/claude/node_modules/.bin/claude" "$tools/bin/claude"
}

# The action installs the Claude CLI with npm. Runners without Node (some self-hosted ones) get it
# from actions/setup-node in the next step.
cmd_node_check() {
  if command -v npm >/dev/null 2>&1; then out missing false; else out missing true; fi
}

cmd_prepare() {
  set -e
  python3 "$ACTION_DIR/runtime.py" validate
  rm -rf "$JOB"
  mkdir -p "$JOB/home" "$JOB/tmp" "$JOB/data" "$JOB/work" "$JOB/bin"
  date -u +%Y-%m-%dT%H:%M:%SZ > "$JOB/started-at"

  install_tools
  python3 "$ACTION_DIR/runtime.py" resolve
  selected_paths
  python3 "$ACTION_DIR/runtime.py" args > "$JOB/review-args"
  printf '%s\n' "${INPUT_VERDICT:-comment}" > "$JOB/verdict"

  # The selected freeze's binary, checked against its sha256.
  local tgt tag repo asset sha
  tgt="$(target)"; tag="$(release_field tag)"; repo="$(release_field repo)"
  asset="$(release_field name "$tgt")"; sha="$(release_field sha256 "$tgt")"
  curl -fsSL -o "$JOB/bin/$asset" "https://github.com/$repo/releases/download/$tag/$asset" \
    || { log "could not download $asset from $repo release $tag"; return 1; }
  echo "$sha  $JOB/bin/$asset" | sha256sum -c - >&2 || { log "$asset does not match release.json"; return 1; }
  tar -xzf "$JOB/bin/$asset" -C "$JOB/bin"
  local bin; bin="$(find "$JOB/bin" -type f -name tribunal | head -n 1)"
  [ -n "$bin" ] || { log "no tribunal binary in $asset"; return 1; }
  chmod +x "$bin"; echo "$bin" > "$JOB/bin-path"

  log "tribunal $tag ($asset)"
}

# The ref this action runs at, `<owner>/<repo>@<ref>`, read from the path GitHub checks a used action
# out to (`.../_actions/<owner>/<repo>/<ref>/actions/tribunal`); the engine records it as `actionRef`.
# Empty (and so not recorded) when the action runs from the repository itself (`uses: ./`).
action_ref() {
  case "${GITHUB_ACTION_PATH:-}" in
    */_actions/*/*/*/actions/tribunal) ;;
    *) return 0 ;;
  esac
  local rest=${GITHUB_ACTION_PATH#*/_actions/}
  rest=${rest%/actions/tribunal}
  local owner=${rest%%/*} tail=${rest#*/}
  printf '%s/%s@%s' "$owner" "${tail%%/*}" "${tail#*/}"
}

# Run the binary with the job's isolated environment and one Claude credential.
tribunal() {
  # The binary uses an API key only when it comes as TRIBUNAL_ANTHROPIC_API_KEY, and drops any
  # other. With both credentials, both are passed: the CLI ranks a key above the login.
  if [ -n "${ANTHROPIC_API_KEY:-}" ]; then export TRIBUNAL_ANTHROPIC_API_KEY="$ANTHROPIC_API_KEY"; fi
  [ -n "${CLAUDE_CODE_OAUTH_TOKEN:-}" ] || unset CLAUDE_CODE_OAUTH_TOKEN
  unset ANTHROPIC_API_KEY
  export HOME="$JOB/home" TMPDIR="$JOB/tmp" TRIBUNAL_DATA_DIR="$JOB/data" TRIBUNAL_PLUGIN_ROOT="$PLUGIN"
  export PATH="$JOB/tools/bin:$PATH"
  TRIBUNAL_ACTION_REF=$(action_ref) && export TRIBUNAL_ACTION_REF
  cd "$JOB/work" || return 1
  "$(cat "$JOB/bin-path")" "$@"
}

cmd_review() {
  local args=() a head rc author
  while IFS= read -r a; do [ -n "$a" ] && args+=("$a"); done < "$JOB/review-args"
  : > "$JOB/review.log"
  # The review reads the pull request's head now, not the one the label was added on: a push right
  # after the label still gets reviewed. The steps after this one publish on that same commit.
  head="$(gh api "repos/$GITHUB_REPOSITORY/pulls/$(pr_number)" --jq .head.sha)" && [ -n "$head" ] || {
    log "cannot read the current PR head" 2>&1 | tee -a "$JOB/review.log"; return 1;
  }
  if [ "$head" != "$(event pull_request.head.sha)" ]; then
    log "PR head moved after the label was added; reviewing the current head $head" 2>&1 | tee -a "$JOB/review.log"
  fi
  printf '%s\n' "$head" > "$JOB/head-sha"
  # A re-review starts from the newest earlier review the action posted. The engine cannot ask
  # GitHub who that is with the Actions token, so it is told.
  author="$(poster_login)"
  args+=(--head-sha "$head" --prior auto --prior-author "$author")
  HOME="$JOB/home" gh auth setup-git >&2 || return 1
  if public_repo; then
    # The engine prints the report on stdout and its log on stderr; a public repository's job log is
    # public, so both go only to the file.
    tribunal review --pr "$(pr_number)" --repo "$GITHUB_REPOSITORY" --no-post --out "$JOB/run.json" "${args[@]}" >> "$JOB/review.log" 2>&1
    rc=$?
    log "public repository: the review's output stays out of the job log"
  else
    tribunal review --pr "$(pr_number)" --repo "$GITHUB_REPOSITORY" --no-post --out "$JOB/run.json" "${args[@]}" 2>&1 | tee -a "$JOB/review.log"
    rc=$?
  fi
  [ "$rc" -eq 0 ] || return "$rc"
  python3 "$ACTION_DIR/runtime.py" check-head 2>&1 | tee -a "$JOB/review.log"
}

cmd_post() {
  python3 "$ACTION_DIR/runtime.py" check-head 2>&1 | tee "$JOB/post.log" || return 1
  # Commits pushed while the review ran do not stop the post: it goes on the reviewed commit and
  # opens with a warning that the newer commits were not reviewed.
  local args=(--from "$JOB/run.json" --allow-newer-head) state rc
  state="$(python3 "$ACTION_DIR/runtime.py" post-state)" || return 1
  [ -z "$state" ] || args+=(--verdict "$state")
  tribunal post "${args[@]}" 2>&1 | tee -a "$JOB/post.log"
  rc=$?
  [ "$rc" -eq 0 ] || return "$rc"
  if [ "$(cat "$JOB/verdict")" = no-approve ] && [ "$state" = comment ]; then
    if head_unchanged; then
      dismiss_change_requests
    else
      log "the head moved during the review (or cannot be read): earlier change requests stay" 2>&1 | tee -a "$JOB/post.log" >&2
    fi
  fi
}

# A comment does not clear the action's earlier change request, which would keep blocking the merge
# after the findings it asked for are fixed. Best effort: a failure is logged, never fatal.
dismiss_change_requests() {
  local id
  own_reviews "$JOB/change-requests" CHANGES_REQUESTED 2>> "$JOB/post.log" || {
    echo "::warning::tribunal: could not list earlier change requests to dismiss"; return 0; }
  while IFS= read -r id; do
    [ -n "$id" ] || continue
    if gh api -X PUT "repos/$GITHUB_REPOSITORY/pulls/$(pr_number)/reviews/$id/dismissals" \
        -f event=DISMISS -f message="Superseded by tribunal's review of $(head_sha | cut -c1-8), which does not request changes." \
        > /dev/null 2>> "$JOB/post.log"; then
      log "dismissed the earlier change request $id" 2>&1 | tee -a "$JOB/post.log" >&2
    else
      echo "::warning::tribunal: could not dismiss the earlier change request $id"
    fi
  done < "$JOB/change-requests"
  return 0
}

# The "Tribunal findings" commit status on the reviewed head. Best effort: a missing
# `statuses: write` or a count that cannot be made never fails the job, and the summary says what
# happened.
cmd_findings_check() {
  local line
  if ! line="$(python3 "$ACTION_DIR/runtime.py" findings-check 2> "$JOB/findings-check.err")"; then
    printf 'Findings status not created: %s\n' "$(tail -n 1 "$JOB/findings-check.err")" | tee "$JOB/findings-line" >&2
    return 0
  fi
  if gh api -X POST "repos/$GITHUB_REPOSITORY/statuses/$(head_sha)" --input "$JOB/status.json" > /dev/null 2> "$JOB/findings-check.err"; then
    printf 'Findings status: %s\n' "$line" | tee "$JOB/findings-line" >&2
  else
    printf 'Findings status not created (%s). Give the job `statuses: write`.\n' "$(tail -n 1 "$JOB/findings-check.err")" \
      | tee "$JOB/findings-line" >&2
    echo "::warning::tribunal: the findings status was not created; give the job statuses: write"
  fi
  return 0
}

# The "Tribunal human review" commit status on the reviewed head, from the review's needsHuman flag.
# Best effort like the findings status, and written to its own file so the two never overwrite each other.
cmd_human_review_check() {
  local line
  rm -f "$JOB/human-status.json"
  if ! line="$(python3 "$ACTION_DIR/runtime.py" human-review-check 2> "$JOB/human-review-check.err")"; then
    printf 'Human review status not created: %s\n' "$(tail -n 1 "$JOB/human-review-check.err")" >&2
    return 0
  fi
  if gh api -X POST "repos/$GITHUB_REPOSITORY/statuses/$(head_sha)" --input "$JOB/human-status.json" > /dev/null 2> "$JOB/human-review-check.err"; then
    printf 'Human review status: %s\n' "$line" >&2
  else
    printf 'Human review status not created (%s).\n' "$(tail -n 1 "$JOB/human-review-check.err")" >&2
    echo "::warning::tribunal: the human review status was not created; give the job statuses: write"
  fi
  return 0
}

# The "Tribunal human review" status on a head the gate does not review, as `human-review-on-skip`
# says, so a required status never waits forever and a push after a raised flag does not clear it
# (`carry`). Best effort, as above, but every failure warns: without the status a required check
# blocks the pull request.
cmd_human_review_skip() {
  local line
  [ "${INPUT_HUMAN_REVIEW_CHECK:-off}" = on ] || return 0
  mkdir -p "$JOB"
  if ! line="$(python3 "$ACTION_DIR/runtime.py" human-review-skip 2> "$JOB/human-review-skip.err")"; then
    printf 'Human review status not created: %s\n' "$(tail -n 1 "$JOB/human-review-skip.err")" >&2
    echo "::warning::tribunal: the human review status was not created: $(tail -n 1 "$JOB/human-review-skip.err")"
    return 0
  fi
  if [ ! -f "$JOB/human-status.json" ]; then
    printf 'Human review status %s\n' "$line" >&2
  elif gh api -X POST "repos/$GITHUB_REPOSITORY/statuses/$(event pull_request.head.sha)" --input "$JOB/human-status.json" > /dev/null 2> "$JOB/human-review-skip.err"; then
    printf 'Human review status (not reviewed): %s\n' "$line" >&2
  else
    printf 'Human review status not created (%s).\n' "$(tail -n 1 "$JOB/human-review-skip.err")" >&2
    echo "::warning::tribunal: the human review status was not created; give the job statuses: write"
  fi
  return 0
}

# On a `pull_request_review` event: an approval of the current head by a person with write access
# clears a pending "Tribunal human review" status. Every refusal logs why and posts nothing, and the
# step never fails the job.
cmd_human_review_approve() {
  local line
  mkdir -p "$JOB"
  if ! line="$(python3 "$ACTION_DIR/runtime.py" human-review-approve 2> "$JOB/human-review-approve.err")"; then
    printf 'Human review status not cleared: %s\n' "$(tail -n 1 "$JOB/human-review-approve.err")" >&2
    echo "::warning::tribunal: the approval could not be checked: $(tail -n 1 "$JOB/human-review-approve.err")"
    return 0
  fi
  if [ ! -f "$JOB/human-status.json" ]; then
    printf 'Human review status %s\n' "$line" >&2
  elif gh api -X POST "repos/$GITHUB_REPOSITORY/statuses/$(event pull_request.head.sha)" --input "$JOB/human-status.json" > /dev/null 2> "$JOB/human-review-approve.err"; then
    printf 'Human review status: %s\n' "$line" >&2
  else
    printf 'Human review status not created (%s).\n' "$(tail -n 1 "$JOB/human-review-approve.err")" >&2
    echo "::warning::tribunal: the human review status was not created; give the job statuses: write"
  fi
  return 0
}

# Why nothing was posted: the post's own line, else the last line the binary printed, else the
# setup failed before either ran.
not_posted_reason() {
  local reason=""
  [ -f "$JOB/post.log" ] && reason="$(grep -m1 '^NOT POSTED:' "$JOB/post.log")"
  [ -z "$reason" ] && [ -f "$JOB/review.log" ] && reason="$(grep '^tribunal:' "$JOB/review.log" | tail -n 1)"
  [ -z "$reason" ] && [ ! -f "$JOB/review.log" ] && reason="the action's setup failed before the review started; see the run log"
  printf '%s' "$reason"
}

# A review that ends without posting leaves a comment saying so, with the reason and the run log.
cmd_fallback() {
  mkdir -p "$JOB"
  local run_url="$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID" reason
  reason="$(not_posted_reason)"
  printf '%s\n%s\n%s\n' "$PENDING_MARKER" \
    "**Tribunal pending**: the review run ended without posting a review ([run log]($run_url)).${reason:+ $reason}" \
    "Add the \`$INPUT_LABEL\` label again to retry." > "$JOB/pending.md"
  gh pr comment "$(pr_number)" --repo "$GITHUB_REPOSITORY" --body-file "$JOB/pending.md"
}

# The run's page on GitHub shows what happened and the report itself, so nobody needs the
# artifact to see how a review went. GitHub caps a step's summary at 1 MiB.
cmd_summary() {
  [ -n "${GITHUB_STEP_SUMMARY:-}" ] || return 0
  local pr status url reason
  pr="$(pr_number)"
  url="$(grep -m1 -oE '^Posted [A-Za-z _-]+: \S+' "$JOB/post.log" 2>/dev/null | sed -E 's/^Posted [A-Za-z _-]+: //')"
  if [ -n "$url" ]; then status="✅ posted"
  else
    reason="$(not_posted_reason)"
    status="⏳ not posted${reason:+: $reason}"
  fi
  {
    echo "### Tribunal, PR #$pr: $status"
    [ -n "$url" ] && printf '\n[See the review on the pull request](%s)\n' "$url"
    echo
    if [ -f "$JOB/selection.json" ]; then
      python3 - "$JOB/selection.json" <<'PYINFO'
import json, sys
s = json.load(open(sys.argv[1]))
print(f"Tribunal `{s['version']}` · commit `{s['commit']}` · binary `{s['binary']}`")
PYINFO
    fi
    [ ! -f "$JOB/run.json" ] || python3 - "$JOB/run.json" <<'PYRUN'
import json, sys
try:
    run = json.load(open(sys.argv[1]))
except (OSError, ValueError):
    sys.exit(0)
if not isinstance(run, dict):
    sys.exit(0)
facts = []
if run.get("verdict"):
    facts.append(f"verdict `{run['verdict']}`")
if isinstance(run.get("parts"), list):
    facts.append(f"{len(run['parts'])} part(s)")
if isinstance(run.get("costUsd"), (int, float)) and not isinstance(run.get("costUsd"), bool):
    facts.append(f"US${run['costUsd']:.2f}")
rereview = run.get("rereview")
if isinstance(rereview, dict) and rereview.get("priorSha"):
    facts.append(f"re-review of `{str(rereview['priorSha'])[:8]}`")
if facts:
    line = " · ".join(facts)
    print("\n" + line[0].upper() + line[1:])
failed = run.get("failedParts")
if isinstance(failed, list) and failed:
    print(f"\n{len(failed)} part(s) failed, so the report is incomplete and was not posted.")
PYRUN
    [ ! -f "$JOB/findings-line" ] || { echo; cat "$JOB/findings-line"; }
    if public_repo; then
      echo
      echo "This repository is public (or its visibility is unknown), so the findings table, the report and the"
      echo "run artifacts are withheld: they can quote code. The review itself is on the pull request."
    else
      [ ! -f "$JOB/findings-table.md" ] || { echo; cat "$JOB/findings-table.md"; }
      [ ! -f "$JOB/needs-human.md" ] || { printf '\nNeeds a person:\n\n'; cat "$JOB/needs-human.md"; }
      echo
      if ! python3 - "$JOB/run.json" <<'PYREPORT'
import json, sys
try:
    report = json.load(open(sys.argv[1])).get("report")
except (OSError, ValueError, AttributeError):
    report = None
if not isinstance(report, str) or not report:
    sys.exit(1)
data = report.encode()
sys.stdout.write(data[:900000].decode(errors="ignore"))
if len(data) > 900000:
    print("\n\n*Report cut to fit the job summary; the full one is in the run artifact.*")
PYREPORT
      then
        echo "No report was written."
      fi
    fi
  } >> "$GITHUB_STEP_SUMMARY"
  return 0
}

# Fails the job when the review has findings at or above INPUT_FAIL_ON (see runtime.py fail_on).
cmd_fail_on() {
  python3 "$ACTION_DIR/runtime.py" fail-on
}

# The label is a one-shot request: remove it so adding it again starts a new review.
cmd_cleanup() {
  local label
  label="$(python3 -c 'import sys,urllib.parse;print(urllib.parse.quote(sys.argv[1],safe=""))' "$INPUT_LABEL")"
  gh api -X DELETE "repos/$GITHUB_REPOSITORY/issues/$(pr_number)/labels/$label" >/dev/null 2>&1 \
    || log "label '$INPUT_LABEL' was not on the pull request"
  rm -rf "$JOB"
  return 0
}

# needs-human-label: add the label while the review says a person should look, remove it when not.
# NEEDS_HUMAN is the needs-human step's output; empty leaves the label alone. A failure only warns.
cmd_needs_human_label() {
  local pr label err
  [ -n "${INPUT_NEEDS_HUMAN_LABEL:-}" ] || return 0
  pr="$(pr_number)"
  err="$(mktemp)"
  case "${NEEDS_HUMAN:-}" in
    true)
      gh api -X POST "repos/$GITHUB_REPOSITORY/issues/$pr/labels" -f "labels[]=$INPUT_NEEDS_HUMAN_LABEL" >/dev/null 2>"$err" || {
        echo "::warning::tribunal: the needs-human label was not updated; give the job pull-requests: write"
        cat "$err" >&2
      } ;;
    false)
      if ! head_unchanged; then
        log "the head moved during the review (or cannot be read): the needs-human label stays"
        rm -f "$err"; return 0
      fi
      label="$(python3 -c 'import sys,urllib.parse;print(urllib.parse.quote(sys.argv[1],safe=""))' "$INPUT_NEEDS_HUMAN_LABEL")"
      gh api -X DELETE "repos/$GITHUB_REPOSITORY/issues/$pr/labels/$label" >/dev/null 2>"$err" || {
        if ! grep -q 'HTTP 404' "$err"; then
          echo "::warning::tribunal: the needs-human label was not updated; give the job pull-requests: write"
          cat "$err" >&2
        fi
      } ;;
  esac
  rm -f "$err"
  return 0
}

case "${1:-}" in
  validate) python3 "$ACTION_DIR/runtime.py" validate ;;
  gate) cmd_gate ;;
  node-check) cmd_node_check ;;
  prepare) cmd_prepare ;;
  findings-check) cmd_findings_check ;;
  human-review-check) cmd_human_review_check ;;
  human-review-approve) cmd_human_review_approve ;;
  needs-human) python3 "$ACTION_DIR/runtime.py" needs-human || true ;;
  needs-human-label) cmd_needs_human_label ;;
  review) cmd_review ;;
  post) cmd_post ;;
  fallback) cmd_fallback ;;
  summary) cmd_summary ;;
  fail-on) cmd_fail_on ;;
  cleanup) cmd_cleanup ;;
  *) echo "usage: run.sh gate|node-check|validate|prepare|review|needs-human|post|findings-check|human-review-check|human-review-approve|needs-human-label|fallback|summary|fail-on|cleanup" >&2; exit 2 ;;
esac
