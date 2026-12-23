#!/usr/bin/env bash
# Tests for actions/tribunal/run.sh: gate, prepare, review, post, findings check, summary and
# cleanup, with fake gh, curl, claude and tribunal binaries. Nothing touches the network.
HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/helper.sh"
RUN="$HERE/../run.sh"
echo "tribunal action run_test:"

TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
mkdir -p "$TMP/bin" "$TMP/ghbin" "$TMP/fx" "$TMP/rel"

# A release archive holding a fake tribunal binary that records how it was run.
mkdir -p "$TMP/rel/tribunal-v9-x86_64-unknown-linux-musl"
cat > "$TMP/rel/tribunal-v9-x86_64-unknown-linux-musl/tribunal" <<'SH'
#!/usr/bin/env bash
sub="$1"; shift
{ echo "ARGS=$sub $*"; echo "PWD=$PWD"; echo "HOME=$HOME"; echo "TMPDIR=$TMPDIR"
  echo "DATA=$TRIBUNAL_DATA_DIR"; echo "ROOT=$TRIBUNAL_PLUGIN_ROOT"
  echo "TRIBUNAL_KEY=${TRIBUNAL_ANTHROPIC_API_KEY-<unset>}"; echo "OAUTH=${CLAUDE_CODE_OAUTH_TOKEN-<unset>}"
  echo "API_KEY=${ANTHROPIC_API_KEY-<unset>}"; echo "ACTION_REF=${TRIBUNAL_ACTION_REF-<unset>}"; } > "$FX/tribunal-$sub.env"
if [ "$sub" = review ]; then
  echo "REPORT-BODY-ON-STDOUT"
  out=""; while [ $# -gt 0 ]; do [ "$1" = --out ] && out="$2"; shift; done
  if [ -f "$FX/run.json" ]; then cp "$FX/run.json" "$out"
  else printf '{"engine":"plain-parts","report":"x","headSha":"%s","verdict":"COMMENT","findings":[]}' "$HEAD_SHA" > "$out"; fi
  exit "$(cat "$FX/review-rc" 2>/dev/null || echo 0)"
fi
if [ "$sub" = post ]; then cat "$FX/post-output" 2>/dev/null; exit "$(cat "$FX/post-rc" 2>/dev/null || echo 0)"; fi
SH
chmod +x "$TMP/rel/tribunal-v9-x86_64-unknown-linux-musl/tribunal"
ASSET=tribunal-v9-x86_64-unknown-linux-musl.tar.gz
tar -czf "$TMP/rel/$ASSET" -C "$TMP/rel" tribunal-v9-x86_64-unknown-linux-musl
SHA="$( (sha256sum "$TMP/rel/$ASSET" 2>/dev/null || shasum -a 256 "$TMP/rel/$ASSET") | cut -d' ' -f1)"
manifest() { # SHA
  printf '{"tag":"tribunal-rust-v9","repo":"acme/tools","assets":{"x86_64-unknown-linux-musl":{"name":"%s","sha256":"%s"}}}' \
    "$ASSET" "$1" > "$TMP/release.json"
}

# Fake curl: serves the tribunal archive, or gh's release and checksums, and logs the URL.
cat > "$TMP/bin/curl" <<'SH'
#!/usr/bin/env bash
dest=""; url=""
while [ $# -gt 0 ]; do case "$1" in -o) dest="$2"; shift 2 ;; -*) shift ;; *) url="$1"; shift ;; esac; done
echo "$url" >> "$FX/curl.log"
case "$url" in
  */cli/cli/*checksums.txt) cp "$GH_SUMS" "$dest" ;;
  */cli/cli/*) cp "$GH_ARCHIVE" "$dest" ;;
  *) cp "$REL_ARCHIVE" "$dest" ;;
esac
SH
# Fake npm: installs a stub claude where `npm install --prefix DIR` would.
cat > "$TMP/bin/npm" <<'SH'
#!/usr/bin/env bash
packages="$*"
prefix=""; while [ $# -gt 0 ]; do [ "$1" = --prefix ] && prefix="$2"; shift; done
mkdir -p "$prefix/node_modules/.bin" && printf '#!/usr/bin/env bash\n' > "$prefix/node_modules/.bin/claude"
chmod +x "$prefix/node_modules/.bin/claude"
echo "npm $prefix $packages" >> "$FX/npm.log"
SH
# Fake gh: the pull request's files,
# its reviews and the token's user from $FX/files.json, reviews.json and user.json through --jq;
# the pull request's commits from $FX/commits.json and a commit's combined status (latest per
# context, paged by per_page and page as GitHub pages it) from $FX/statuses-<sha>.json; a
# collaborator's permission from $FX/permission (missing: the lookup fails). Every posted status
# is also appended to $FX/statuses-posted.jsonl. Everything is logged.
cat > "$TMP/ghbin/gh" <<'SH'
#!/usr/bin/env bash
echo "$*" >> "$FX/gh.log"
jq_expr=""; prev=""
for a in "$@"; do [ "$prev" = --jq ] && jq_expr="$a"; prev="$a"; done
emit() { # FIXTURE: the fixture through --jq, an empty list when it is missing
  if [ -f "$1" ]; then jq -r "${jq_expr:-.}" < "$1"; else echo '[]' | jq -r "${jq_expr:-.}"; fi
}
case "$*" in
  "--version") echo "gh version 2.103.3" ;;
  "auth setup-git") ;;
  "api repos/acme/web-app/pulls/12 --jq .head.sha") echo "${LIVE_HEAD:-$HEAD_SHA}" ;;
  "api user"*) [ -f "$FX/user.json" ] || { echo "gh: Resource not accessible by integration (HTTP 403)" >&2; exit 1; }
    emit "$FX/user.json" ;;
  "api --paginate repos/acme/web-app/pulls/12/commits --jq .[].sha")
    [ -f "$FX/commits-error" ] && { echo "gh: Server Error (HTTP 502)" >&2; exit 1; }
    emit "$FX/commits.json" ;;
  "api repos/acme/web-app/commits/"*"/status"|"api repos/acme/web-app/commits/"*"/status?"*)
    sha="${2#repos/acme/web-app/commits/}"; query="${sha#*/status}"; sha="${sha%%/status*}"
    per_page="$(printf '%s' "$query" | sed -n 's/.*[?&]per_page=\([0-9]*\).*/\1/p')"; per_page="${per_page:-30}"
    [ "$per_page" -le 100 ] || per_page=100
    page="$(printf '%s' "$query" | sed -n 's/.*[?&]page=\([0-9]*\).*/\1/p')"; page="${page:-1}"
    { cat "$FX/statuses-$sha.json" 2>/dev/null || echo '[]'; } \
      | jq --argjson n "$per_page" --argjson p "$page" '{state: "pending", total_count: length, statuses: .[($p - 1) * $n:$p * $n]}' ;;
  "api repos/acme/web-app/collaborators/"*"/permission --jq .permission")
    [ -f "$FX/permission" ] || { echo "gh: Not Found (HTTP 404)" >&2; exit 1; }
    cat "$FX/permission" ;;
  *repos/acme/web-app/pulls/12/files*) emit "$FX/files.json" ;;
  *repos/acme/web-app/pulls/12/reviews*)
    [ -f "$FX/reviews-error" ] && { echo "gh: Server Error (HTTP 502)" >&2; exit 1; }
    emit "$FX/reviews.json" ;;
  "pr comment"*)
    while [ $# -gt 0 ]; do [ "$1" = --body-file ] && cp "$2" "$FX/posted-body.md"; shift; done ;;
  "api -X DELETE"*) [ -f "$FX/label-present" ] || { echo "HTTP 404" >&2; exit 1; } ;;
  "api -X POST repos/acme/web-app/issues/12/labels"*)
    [ -f "$FX/labels-forbidden" ] && { echo "gh: Resource not accessible by integration (HTTP 403)" >&2; exit 1; } ;;
  "api -X POST repos/acme/web-app/statuses/"*" --input "*)
    [ -f "$FX/statuses-forbidden" ] && { echo "gh: Resource not accessible by integration (HTTP 403)" >&2; exit 1; }
    printf '%s\n' "${4##*/}" > "$FX/status-sha"
    cp "$6" "$FX/status-posted.json"
    cat "$6" >> "$FX/statuses-posted.jsonl"; echo >> "$FX/statuses-posted.jsonl" ;;
  *) echo "unexpected gh call: $*" >&2; exit 1 ;;
esac
SH
chmod +x "$TMP/bin/curl" "$TMP/bin/npm" "$TMP/ghbin/gh"
# gh's own release archive holds the same fake gh, for runners that have none.
mkdir -p "$TMP/rel/gh_2.103.3_linux_amd64/bin" && cp "$TMP/ghbin/gh" "$TMP/rel/gh_2.103.3_linux_amd64/bin/gh"
tar -czf "$TMP/rel/gh_2.103.3_linux_amd64.tar.gz" -C "$TMP/rel" gh_2.103.3_linux_amd64
GH_SUM="$( (sha256sum "$TMP/rel/gh_2.103.3_linux_amd64.tar.gz" 2>/dev/null || shasum -a 256 "$TMP/rel/gh_2.103.3_linux_amd64.tar.gz") | cut -d' ' -f1)"
echo "$GH_SUM  gh_2.103.3_linux_amd64.tar.gz" > "$TMP/rel/gh-sums.txt"

export PATH="$TMP/bin:$TMP/ghbin:$PATH" FX="$TMP/fx" REL_ARCHIVE="$TMP/rel/$ASSET" \
  GH_ARCHIVE="$TMP/rel/gh_2.103.3_linux_amd64.tar.gz" GH_SUMS="$TMP/rel/gh-sums.txt" TRIBUNAL_TARGET=x86_64-unknown-linux-musl \
  TRIBUNAL_RUST_MANIFEST="$TMP/release.json" GITHUB_REPOSITORY=acme/web-app \
  GITHUB_RUN_ID=7 GITHUB_SERVER_URL=https://github.com GH_TOKEN=job-secret HEAD_SHA=aaaa1111
PLUGIN_ROOT="$(cd "$HERE/../../../plugins/tribunal" && pwd)"

# new_job ACTION [LABEL] [HEAD_REPO]; DRAFT=true makes the pull request a draft, BEFORE sets the
# event's previous head (a synchronize event's `before`).
new_job() {
  rm -rf "$TMP/runner" "${FX:?}"/*; mkdir -p "$TMP/runner"; unset GITHUB_EVENT_NAME
  export RUNNER_TEMP="$TMP/runner" GITHUB_OUTPUT="$TMP/runner/out" GITHUB_PATH="$TMP/runner/path"
  export GITHUB_EVENT_PATH="$TMP/runner/event.json"
  python3 - "$GITHUB_EVENT_PATH" "$1" "${2:-}" "${3:-acme/web-app}" "${DRAFT:-false}" "${PRIVATE-true}" "${BEFORE:-}" <<'PY'
import json, sys
path, action, label, head, draft, private, before = sys.argv[1:]
e = {"action": action, "pull_request": {"number": 12, "base": {"ref": "main"}, "draft": draft == "true",
     "head": {"sha": "aaaa1111", "repo": {"full_name": head}}}}
if private: e["repository"] = {"private": private == "true"}
if label: e["label"] = {"name": label}
if before: e["before"] = before
json.dump(e, open(path, "w"))
PY
  manifest "$SHA"
}
# gate: the action's defaults unless PATHS, ONCE or DRAFTS say otherwise.
gate() {
  : > "$GITHUB_OUTPUT"
  HAS_CLAUDE_AUTH="${HAS:-true}" INPUT_LABEL=tribunal INPUT_PATHS="${PATHS:-}" INPUT_ONCE="${ONCE:-true}" \
    INPUT_DRAFTS="${DRAFTS:-false}" INPUT_HUMAN_REVIEW_CHECK="${HRC:-off}" INPUT_HUMAN_REVIEW_ON_SKIP="${ONSKIP:-carry}" \
    bash "$RUN" gate > "$TMP/gate.txt" 2>&1
  sed -n 's/^run=//p' "$GITHUB_OUTPUT"
}
files() { python3 -c 'import json,sys;print(json.dumps([{"filename": f} for f in sys.argv[1:]]))' "$@" > "$FX/files.json"; }
review_by() { # LOGIN BODY [STATE] [COMMIT]: append a review to the pull request's reviews
  python3 - "$FX/reviews.json" "$1" "$2" "${3:-COMMENTED}" "${4:-}" <<'PY'
import json, os, sys
path, login, body, state, commit = sys.argv[1:]
r = json.load(open(path)) if os.path.exists(path) else []
r.append({"id": len(r) + 1, "user": {"login": login}, "body": body, "state": state})
if commit: r[-1]["commit_id"] = commit
json.dump(r, open(path, "w"))
PY
}
FOOTER='<sub>tribunal v111 · 9 agents · 1.2M tokens · 14m</sub>'
PLAIN_FOOTER='<sub>tribunal 0.9.0 (plain-parts), plain review of `aaaa1111`: 3 reviewer(s), US$1.20.</sub>'
prepare() { bash "$RUN" prepare 2>/dev/null; }
job() { echo "$TMP/runner/tribunal"; }

# --- gate ---------------------------------------------------------------------------------------
new_job labeled tribunal;  assert_eq "the tribunal label starts a review" "true" "$(gate)"
new_job labeled bug;       assert_eq "another label does not" "false" "$(gate)"
new_job opened;            assert_eq "other events review (the caller chose them)" "true" "$(gate)"
new_job labeled tribunal someone/fork; assert_eq "fork PRs do not run" "false" "$(gate)"
new_job labeled tribunal;  assert_eq "no Claude credential: no run" "false" "$(HAS=false gate)"
new_job labeled tribunal;  gate >/dev/null
assert_fail "a label run reads nothing from the API" test -s "$FX/gh.log"

# Drafts.
DRAFT=true new_job opened; assert_eq "a draft does not run" "false" "$(gate)"
DRAFT=true new_job opened; assert_eq "a draft runs with drafts: true" "true" "$(DRAFTS=true gate)"
DRAFT=true new_job labeled tribunal; assert_eq "the label forces a draft" "true" "$(gate)"
DRAFT=true new_job opened; gate >/dev/null
assert_fail "a skipped draft makes no API call" test -s "$FX/gh.log"

# Paths.
new_job opened; files src/app/main.ts README.md
assert_eq "a changed file matching paths runs (* crosses /)" "true" "$(PATHS='src/*' gate)"
assert_ok "the changed files come from the pull request" grep -q "repos/acme/web-app/pulls/12/files" "$FX/gh.log"
new_job opened; files README.md docs/guide.md
assert_eq "no changed file matching paths: no run" "false" "$(PATHS='src/*' gate)"
new_job opened; files src/app.test.ts
assert_eq "a file that only matches an exclusion does not count" "false" "$(PATHS=$'src/*\n!src/*.test.ts' gate)"
new_job opened; files src/app.test.ts src/app.ts
assert_eq "another file that is not excluded still runs" "true" "$(PATHS=$'src/*\n!src/*.test.ts' gate)"
new_job opened; files README.md
gate >/dev/null
assert_fail "empty paths means any file (the files are not read)" grep -q "pulls/12/files" "$FX/gh.log"

# Once.
new_job opened; review_by "github-actions[bot]" "## Peer review"$'\n\n'"$FOOTER"
assert_eq "a pull request the action already reviewed does not run again" "false" "$(gate)"
assert_ok "the reviews come from the pull request" grep -q "repos/acme/web-app/pulls/12/reviews" "$FX/gh.log"
new_job opened; review_by "github-actions[bot]" "## Review"$'\n\n'"$PLAIN_FOOTER"
assert_eq "once_counts_the_plain_footer: a plain review (no v after tribunal) counts" "false" "$(gate)"
new_job opened; review_by "github-actions[bot]" "Mentions tribunal in passing, <sub>other tool</sub>"
assert_eq "a review without the footer mark does not count" "true" "$(gate)"
new_job opened; review_by "github-actions[bot]" "## Peer review"$'\n\n'"$FOOTER"
assert_eq "once: false reviews again" "true" "$(ONCE=false gate)"
new_job opened; review_by dev "## Peer review"$'\n\n'"$FOOTER"
assert_eq "a review by another user does not count" "true" "$(gate)"
new_job opened; review_by "github-actions[bot]" "Looks good to me"
assert_eq "an own review without tribunal's footer does not count" "true" "$(gate)"
new_job opened; echo '{"login":"review-bot"}' > "$FX/user.json"; review_by review-bot "$PLAIN_FOOTER"
assert_eq "a review by the github-token's user counts" "false" "$(gate)"
new_job opened; touch "$FX/reviews-error"
: > "$GITHUB_OUTPUT"
HAS_CLAUDE_AUTH=true INPUT_LABEL=tribunal INPUT_ONCE=true bash "$RUN" gate >/dev/null 2>&1; RC=$?
assert_ok "the gate fails when it cannot list the reviews" test "$RC" -ne 0
assert_eq "and does not decide to run" "" "$(sed -n 's/^run=//p' "$GITHUB_OUTPUT")"

# The label ignores paths and once.
new_job labeled tribunal; files README.md; review_by "github-actions[bot]" "$FOOTER"
assert_eq "the label forces a review over paths and an earlier one" "true" "$(PATHS='src/*' gate)"

# Visibility.
PRIVATE=true new_job labeled tribunal; gate >/dev/null 2>&1
assert_ok "the gate marks a private repository" grep -qx 'public=false' "$GITHUB_OUTPUT"
for vis in false ""; do
  PRIVATE="$vis" new_job labeled tribunal; gate >/dev/null 2>&1
  assert_ok "the gate marks a repository with private=${vis:-<missing>} public" grep -qx 'public=true' "$GITHUB_OUTPUT"
done

# --- prepare ------------------------------------------------------------------------------------
new_job labeled tribunal; touch "$FX/profile-base"
prepare; RC=$?
assert_eq "prepare exits 0" "0" "$RC"
assert_eq "the binary comes from release.json's repo, tag and asset" \
  "https://github.com/acme/tools/releases/download/tribunal-rust-v9/$ASSET" "$(head -1 "$FX/curl.log")"
assert_ok "the binary is unpacked" test -x "$(cat "$(job)/bin-path")"
assert_ok "the selection is recorded" test -f "$(job)/selection.json"

new_job labeled tribunal; manifest "0000000000000000000000000000000000000000000000000000000000000000"
prepare; RC=$?
assert_ok "a checksum mismatch fails prepare" test "$RC" -ne 0
assert_fail "no binary is kept after a mismatch" test -f "$(job)/bin-path"

# A PATH with the basic tools only, so no gh from the machine running the tests leaks in.
mkdir -p "$TMP/nogh"
for c in git bash sh env python3 tar gzip xz sha256sum shasum perl cut sed grep cat mkdir find cp ln chmod date head tail tr rm dirname basename uname sort wc awk touch ls xargs mktemp readlink tee; do
  p="$(command -v "$c" 2>/dev/null)" && ln -sf "$p" "$TMP/nogh/$c"
done
new_job labeled tribunal; touch "$FX/profile-base"
PATH="$TMP/bin:$TMP/nogh" prepare; RC=$?
assert_eq "prepare works on a runner without gh" "0" "$RC"
assert_ok "it installs gh from its release" grep -q "cli/cli/releases/download/v2.103.3/gh_2.103.3_linux_amd64.tar.gz" "$FX/curl.log"
assert_ok "the installed gh is put on the PATH" test -L "$(job)/tools/bin/gh"
assert_ok "the pinned Claude CLI is always installed" grep -q "npm $(job)/tools/claude" "$FX/npm.log"
assert_eq "nothing else is installed with npm" "1" "$(grep -c . "$FX/npm.log")"

# --- review -------------------------------------------------------------------------------------
review() { CLAUDE_CODE_OAUTH_TOKEN="${OAUTH-oauth-secret}" ANTHROPIC_API_KEY="${API_KEY-}" bash "$RUN" review >/dev/null 2>&1; }
review_args_line() { grep '^ARGS=' "$FX/tribunal-review.env"; }
new_job labeled tribunal; touch "$FX/profile-head"; prepare
review; RC=$?
assert_eq "review exits 0" "0" "$RC"
assert_eq "review_command_line: the Actions token posts as github-actions[bot]" \
  "ARGS=review --pr 12 --repo acme/web-app --no-post --out $(job)/run.json --head-sha aaaa1111 --prior auto --prior-author github-actions[bot]" \
  "$(review_args_line)"
for legacy in --profile --full --codex --no-codex --lenses --bot-comments --max-panels --lens-samples --preflight; do
  assert_fail "review_command_line: no legacy $legacy" grep -qF -- " $legacy" <(review_args_line)
done
assert_ok "the run record is written" test -f "$(job)/run.json"
assert_ok "it runs from the job's empty work dir" grep -qx "PWD=$(job)/work" "$FX/tribunal-review.env"
assert_ok "HOME is the job's" grep -qx "HOME=$(job)/home" "$FX/tribunal-review.env"
assert_ok "TMPDIR is the job's" grep -qx "TMPDIR=$(job)/tmp" "$FX/tribunal-review.env"
assert_ok "the data dir is the job's" grep -qx "DATA=$(job)/data" "$FX/tribunal-review.env"
assert_ok "the plugin root is the action's own ref" grep -qx "ROOT=$PLUGIN_ROOT" "$FX/tribunal-review.env"
assert_ok "the OAuth token reaches the binary" grep -qx "OAUTH=oauth-secret" "$FX/tribunal-review.env"
assert_ok "no API key without one" grep -qx "TRIBUNAL_KEY=<unset>" "$FX/tribunal-review.env"
assert_ok "git fetches use the job token" grep -qx "auth setup-git" "$FX/gh.log"

echo '{"login":"review-bot"}' > "$FX/user.json"
review
assert_ok "review_command_line: a token that reads its user posts as that user" \
  grep -qF -- "--prior auto --prior-author review-bot" <(review_args_line)
rm -f "$FX/user.json"

new_job labeled tribunal
INPUT_MODEL=claude-model INPUT_EFFORT=high INPUT_CONCURRENCY=3 prepare
review
assert_eq "review_command_line: model, effort and concurrency go in, and no rules" \
  "ARGS=review --pr 12 --repo acme/web-app --no-post --out $(job)/run.json --model claude-model --effort high --concurrency 3 --head-sha aaaa1111 --prior auto --prior-author github-actions[bot]" \
  "$(review_args_line)"

OAUTH="" API_KEY=api-secret review
assert_ok "an API key goes in as TRIBUNAL_ANTHROPIC_API_KEY" grep -qx "TRIBUNAL_KEY=api-secret" "$FX/tribunal-review.env"
assert_ok "ANTHROPIC_API_KEY itself is not passed" grep -qx "API_KEY=<unset>" "$FX/tribunal-review.env"
API_KEY=api-secret review
assert_ok "with both, the API key is passed" grep -qx "TRIBUNAL_KEY=api-secret" "$FX/tribunal-review.env"
assert_ok "with both, the OAuth token is kept" grep -qx "OAUTH=oauth-secret" "$FX/tribunal-review.env"

new_job labeled tribunal; prepare
echo 1 > "$FX/review-rc"
review; RC=$?
assert_ok "a review with failed parts (non-zero exit) fails the step" test "$RC" -ne 0

new_job labeled tribunal; prepare
echo '{"report":"x","headSha":"bbbb2222","verdict":"COMMENT","findings":[]}' > "$FX/run.json"
LIVE_HEAD=bbbb2222 review; RC=$?
assert_eq "a head moved after the label is reviewed anyway" "0" "$RC"
assert_ok "the review reads the current head, not the label's" grep -qF -- "--head-sha bbbb2222 " <(review_args_line)
assert_ok "and the review log says so" grep -qF 'reviewing the current head bbbb2222' "$(job)/review.log"
assert_eq "the later steps publish on the reviewed head" "bbbb2222" "$(cat "$(job)/head-sha")"

new_job labeled tribunal; prepare
echo '{"report":"x","headSha":"bbbb2222","verdict":"COMMENT","findings":[]}' > "$FX/run.json"
review; RC=$?
assert_ok "a run for another head fails the post-review check" test "$RC" -ne 0

# Each stage reopens the immutable selection, rather than reverting to bundled files.
new_job labeled tribunal; prepare
mkdir -p "$(job)/selected-plugin"
printf '%s' "$(job)/selected-plugin" > "$(job)/plugin-path"
review
assert_ok "review uses the selected plugin root" grep -qx "ROOT=$(job)/selected-plugin" "$FX/tribunal-review.env"
# The engine records the action's ref (actionRef), read from where GitHub checked the action out.
GITHUB_ACTION_PATH=/runner/_work/_actions/xmartlabs/agent-skills/v1.4.3/actions/tribunal review
assert_ok "action ref reaches the engine" grep -qx 'ACTION_REF=xmartlabs/agent-skills@v1.4.3' "$FX/tribunal-review.env"
GITHUB_ACTION_PATH=/runner/_work/_actions/acme/tools/feat/x/actions/tribunal review
assert_ok "a branch ref keeps its slash" grep -qx 'ACTION_REF=acme/tools@feat/x' "$FX/tribunal-review.env"
GITHUB_ACTION_PATH=/runner/_work/repo/repo/./actions/tribunal review
assert_ok "a local action records no ref" grep -qx 'ACTION_REF=' "$FX/tribunal-review.env"

# A private repository keeps the review's output in the job log; a public one, or an event that does not
# say, keeps it in the file only.
CLAUDE_CODE_OAUTH_TOKEN=oauth-secret bash "$RUN" review > "$TMP/console.txt" 2>&1
assert_ok "a private repository's job log shows the review output" grep -qF REPORT-BODY-ON-STDOUT "$TMP/console.txt"
for vis in false ""; do
  PRIVATE="$vis" new_job labeled tribunal; prepare
  CLAUDE_CODE_OAUTH_TOKEN=oauth-secret bash "$RUN" review > "$TMP/console.txt" 2>&1
  assert_fail "a public repository's job log hides the review output (private=${vis:-<missing>})" grep -qF REPORT-BODY-ON-STDOUT "$TMP/console.txt"
  assert_ok "the review output is still kept in the file (private=${vis:-<missing>})" grep -qF REPORT-BODY-ON-STDOUT "$(job)/review.log"
done

# --- post and verdicts --------------------------------------------------------------------------
post() { bash "$RUN" post >/dev/null 2>&1; }
post_args() { grep '^ARGS=' "$FX/tribunal-post.env"; }
# verdict_post MODE ENGINE_VERDICT: a review whose run.json carries ENGINE_VERDICT, posted with
# `verdict: MODE`, after an earlier change request of the action's, a person's, and an earlier comment.
verdict_post() {
  new_job labeled tribunal; INPUT_VERDICT="$1" prepare
  printf '{"report":"x","headSha":"aaaa1111","verdict":"%s","findings":[]}' "$2" > "$FX/run.json"
  review
  review_by 'github-actions[bot]' "Blocking. $PLAIN_FOOTER" CHANGES_REQUESTED
  review_by dev "Please fix" CHANGES_REQUESTED
  review_by 'github-actions[bot]' "Earlier. $FOOTER" COMMENTED
  post; RC=$?
}
verdict_post comment REQUEST_CHANGES
assert_eq "verdict_mapping: the post succeeds" "0" "$RC"
assert_eq "verdict_mapping: comment always posts a comment" "ARGS=post --from $(job)/run.json --allow-newer-head --verdict comment" "$(post_args)"
assert_fail "verdict_mapping: comment dismisses nothing" grep -qF "dismissals" "$FX/gh.log"
verdict_post suggested REQUEST_CHANGES
assert_eq "verdict_mapping: suggested posts the engine's own verdict (no --verdict)" "ARGS=post --from $(job)/run.json --allow-newer-head" "$(post_args)"
verdict_post suggested COMMENT
assert_eq "verdict_mapping: suggested passes no --verdict on a COMMENT either" "ARGS=post --from $(job)/run.json --allow-newer-head" "$(post_args)"
assert_fail "verdict_mapping: suggested dismisses nothing" grep -qF "dismissals" "$FX/gh.log"
verdict_post no-approve REQUEST_CHANGES
assert_eq "verdict_mapping: no-approve posts REQUEST_CHANGES as a change request" \
  "ARGS=post --from $(job)/run.json --allow-newer-head --verdict request-changes" "$(post_args)"
assert_fail "verdict_mapping: and dismisses nothing" grep -qF "dismissals" "$FX/gh.log"
verdict_post no-approve COMMENT
assert_eq "verdict_mapping: no-approve posts COMMENT as a comment" "ARGS=post --from $(job)/run.json --allow-newer-head --verdict comment" "$(post_args)"
assert_ok "and the action's earlier change request (plain footer) is dismissed" \
  grep -qF "api -X PUT repos/acme/web-app/pulls/12/reviews/1/dismissals" "$FX/gh.log"
assert_fail "a person's change request is not" grep -qF "reviews/2/dismissals" "$FX/gh.log"
assert_fail "nor the action's earlier comment" grep -qF "reviews/3/dismissals" "$FX/gh.log"
# A push during the review: the post still goes out, but clears no change request, since the
# newer commits were not reviewed.
new_job labeled tribunal; INPUT_VERDICT=no-approve prepare
printf '{"report":"x","headSha":"aaaa1111","verdict":"COMMENT","findings":[]}' > "$FX/run.json"
review
review_by 'github-actions[bot]' "Blocking. $PLAIN_FOOTER" CHANGES_REQUESTED
LIVE_HEAD=bbbb2222 post; RC=$?
assert_eq "a head moved during the review still posts" "0" "$RC"
assert_fail "but dismisses no change request" grep -qF "dismissals" "$FX/gh.log"
verdict_post no-approve "REQUEST CHANGES"
assert_eq "verdict_mapping: the old engine's spelling is not a change request" \
  "ARGS=post --from $(job)/run.json --allow-newer-head --verdict comment" "$(post_args)"
for legacy in --over-standing-review --model --effort; do
  assert_fail "post passes no legacy $legacy" grep -qF -- "$legacy" <(post_args)
done

new_job labeled tribunal; INPUT_MODEL=claude-model INPUT_EFFORT=high prepare; review; post
assert_fail "model and effort do not reach the post" grep -qF -- '--model' <(post_args)

new_job labeled tribunal; prepare; review
echo 1 > "$FX/post-rc"; echo "NOT POSTED: the run has failed parts, so its report is incomplete; review again" > "$FX/post-output"
post; RC=$?
assert_ok "post fails when the binary refuses to post" test "$RC" -ne 0

new_job labeled tribunal; prepare
echo '{"report":"x","headSha":"bbbb2222","verdict":"COMMENT","findings":[]}' > "$FX/run.json"
review
post; RC=$?
assert_ok "a run for another head is not posted" test "$RC" -ne 0
assert_fail "it never invokes the engine's post" test -f "$FX/tribunal-post.env"

# --- fallback -----------------------------------------------------------------------------------
fallback() { INPUT_LABEL=tribunal bash "$RUN" fallback >/dev/null 2>&1; }
new_job labeled tribunal; mkdir -p "$(job)"; printf 'part:1 ok\ntribunal: cannot clone acme/web-app\n' > "$(job)/review.log"
fallback
assert_ok "a run that did not post leaves a pending comment" grep -qF "<!-- tribunal:pending -->" "$FX/posted-body.md"
assert_ok "it quotes the review's last tribunal line" grep -qF "tribunal: cannot clone acme/web-app" "$FX/posted-body.md"
assert_ok "it links the run" grep -qF "https://github.com/acme/web-app/actions/runs/7" "$FX/posted-body.md"
assert_ok "it says how to retry" grep -qF "Add the \`tribunal\` label again to retry." "$FX/posted-body.md"

# --- fail-on ------------------------------------------------------------------------------------
# run_json SEVERITY...: a run record whose findings have these severities.
run_json() {
  mkdir -p "$(job)"
  python3 -c 'import json,sys;print(json.dumps({"headSha":"aaaa1111","findings":[{"severity":s,"title":"t","file":"src/a.ts","line":1} for s in sys.argv[1:]],"rereview":None}))' \
    "$@" > "$(job)/run.json"
}
fail_on() { INPUT_FAIL_ON="$1" bash "$RUN" fail-on 2>"$TMP/fail-on.err"; echo $?; }
new_job labeled tribunal; run_json critical important nit
assert_eq "fail-on none never fails, even with blockers" 0 "$(fail_on none)"
assert_eq "an empty fail-on is none" 0 "$(fail_on '')"
assert_eq "fail-on blocker fails on a critical finding" 1 "$(fail_on blocker)"
assert_ok "it says how many of each it found" grep -qF "1 blocker, 1 should, 1 nit" "$TMP/fail-on.err"
assert_eq "fail-on should fails on a critical finding too" 1 "$(fail_on should)"
assert_eq "fail-on nit fails on any finding" 1 "$(fail_on nit)"
new_job labeled tribunal; run_json important nit
assert_eq "fail-on blocker passes with only shoulds and nits" 0 "$(fail_on blocker)"
assert_eq "fail-on should fails on an important finding" 1 "$(fail_on should)"
new_job labeled tribunal; run_json nit nit
assert_eq "fail-on should passes with only nits" 0 "$(fail_on should)"
assert_eq "fail-on nit fails on a nit" 1 "$(fail_on nit)"
new_job labeled tribunal; run_json
assert_eq "no findings pass fail-on nit" 0 "$(fail_on nit)"
new_job labeled tribunal
assert_eq "a missing run record fails a strict level" 1 "$(fail_on blocker)"
new_job labeled tribunal; mkdir -p "$(job)"
echo '{"findings":[{"severity":"critical","title":"Token leaks","file":"src/auth.ts","line":7}]}' > "$(job)/run.json"
fail_on blocker >/dev/null
assert_ok "a failing level lists the findings it counted" grep -qF "blocker: Token leaks (src/auth.ts:7)" "$TMP/fail-on.err"
new_job labeled tribunal; mkdir -p "$(job)"; echo '{"findings":"none"}' > "$(job)/run.json"
assert_eq "a run record without a findings list fails" 1 "$(fail_on blocker)"
assert_ok "with a clear message" grep -qF "fail-on blocker: the run record has no findings list to count" "$TMP/fail-on.err"
assert_fail "and no traceback" grep -qF "Traceback" "$TMP/fail-on.err"
new_job labeled tribunal; mkdir -p "$(job)"
echo '{"findings":[null,{"severity":"important","title":"Slow query","file":"src/db.ts"}]}' > "$(job)/run.json"
assert_eq "an unreadable entry is skipped and the others still count" 1 "$(fail_on should)"
assert_ok "a finding without a line shows its file alone" grep -qF "should: Slow query (src/db.ts)" "$TMP/fail-on.err"
new_job labeled tribunal; mkdir -p "$(job)"
cat > "$(job)/run.json" <<'JSON'
{"findings":[],"rereview":{"items":[
  {"severity":"critical","title":"Leaks the handle","file":"src/d.ts","line":4,"status":"still-open"},
  {"severity":"critical","title":"Fixed one","file":"src/f.ts","line":6,"status":"fixed"},
  {"severity":"critical","title":"Again","file":"src/a.ts","line":3,"status":"still-open","note":"raised again by this run"}]}}
JSON
assert_eq "an earlier finding still open counts, as in findings-check" 1 "$(fail_on blocker)"
assert_ok "only the still-open one, once" grep -qF "1 blocker, 0 should, 0 nit" "$TMP/fail-on.err"

# --- node check ---------------------------------------------------------------------------------
node_check() { : > "$GITHUB_OUTPUT"; bash "$RUN" node-check >/dev/null 2>&1; sed -n 's/^missing=//p' "$GITHUB_OUTPUT"; }
new_job labeled tribunal
assert_eq "npm on the runner: no Node setup" "false" "$(node_check)"
assert_eq "no npm on the runner: Node is set up" "true" "$(PATH="$TMP/nogh" node_check)"

# --- findings check -----------------------------------------------------------------------------
findings_check() { # MODE: run the step; RC is its exit code and COUNTS its "blocking/should-fix" outputs
  : > "$GITHUB_OUTPUT"
  INPUT_FINDINGS_CHECK="$1" bash "$RUN" findings-check >/dev/null 2>&1; RC=$?
  COUNTS="$(sed -n 's/^blocking=//p' "$GITHUB_OUTPUT")/$(sed -n 's/^should-fix=//p' "$GITHUB_OUTPUT")"
}
status_field() { python3 -c 'import json,sys;d=json.load(open(sys.argv[1]));print(eval(sys.argv[2],{},{"d":d}))' "$FX/status-posted.json" "$1"; }
open_run() { # one critical, one important and one nit on the reviewed head, and two earlier findings
  mkdir -p "$(job)"
  cat > "$(job)/run.json" <<'JSON'
{"engine":"plain-parts","headSha":"aaaa1111","verdict":"REQUEST_CHANGES","findings":[
 {"file":"src/a.ts","line":3,"title":"Skips the last item","severity":"critical"},
 {"file":"src/b.ts","line":9,"title":"Retries forever","severity":"important"},
 {"file":"src/c.ts","line":1,"title":"Naming","severity":"nit"}],
 "rereview":{"priorSha":"9999eeee","items":[
 {"file":"src/d.ts","line":4,"title":"Leaks the handle","severity":"critical","status":"still-open"},
 {"file":"src/a.ts","line":3,"title":"Skips the last item","severity":"critical","status":"still-open","note":"raised again by this run"},
 {"file":"src/e.ts","line":2,"title":"Old typo","severity":"important","status":"fixed"}]}}
JSON
}
should_fix_run() { # only important findings, one of them an earlier one still open
  mkdir -p "$(job)"
  cat > "$(job)/run.json" <<'JSON'
{"engine":"plain-parts","headSha":"aaaa1111","verdict":"COMMENT","findings":[
 {"file":"src/b.ts","line":9,"title":"Retries forever","severity":"important"}],
 "rereview":{"priorSha":"9999eeee","items":[
 {"file":"src/f.ts","line":7,"title":"Unchecked error","severity":"important","status":"still-open"}]}}
JSON
}
new_job opened; open_run
findings_check inform
assert_eq "findings_counts: one critical now plus one still open, one important" "2/1" "$COUNTS"
assert_eq "the step never fails the job" "0" "$RC"
assert_eq "inform: open findings leave the status green" "success" "$(status_field "d['state']")"
assert_eq "with the counts and that they are not enforced" "2 blocking, 1 should fix open (not enforced)" "$(status_field "d['description']")"
assert_eq "the status is on the reviewed head" "aaaa1111" "$(cat "$FX/status-sha")"
assert_eq "the status is named for the findings" "Tribunal findings" "$(status_field "d['context']")"
assert_eq "it links the run" "https://github.com/acme/web-app/actions/runs/7" "$(status_field "d['target_url']")"
assert_ok "the summary gets the status's line" grep -qF "Findings status: success: 2 blocking, 1 should fix open (not enforced)" "$(job)/findings-line"
assert_ok "the table lists this review's critical finding" grep -qF '| Blocking | `src/a.ts:3` | Skips the last item | this review |' "$(job)/findings-table.md"
assert_ok "the table lists the earlier finding still open" grep -qF '| Blocking | `src/d.ts:4` | Leaks the handle | earlier review, still open |' "$(job)/findings-table.md"
assert_eq "an earlier finding raised again is listed once" "1" "$(grep -cF 'Skips the last item' "$(job)/findings-table.md")"
assert_fail "a fixed earlier finding is not listed" grep -qF 'Old typo' "$(job)/findings-table.md"
assert_fail "a nit is not listed" grep -qF 'Naming' "$(job)/findings-table.md"
new_job opened; open_run
findings_check enforce
assert_eq "enforce: an open blocking finding fails the status" "failure" "$(status_field "d['state']")"
new_job opened; should_fix_run
findings_check enforce
assert_eq "findings_counts: should-fix only, earlier one included" "0/2" "$COUNTS"
assert_eq "enforce: important findings alone do not fail the status" "success" "$(status_field "d['state']")"
assert_eq "and the description says should fix does not block" "0 blocking, 2 should fix open (should fix does not block)" "$(status_field "d['description']")"
new_job opened; open_run; touch "$FX/statuses-forbidden"
findings_check inform
assert_eq "without statuses: write the step still exits 0" "0" "$RC"
assert_ok "and the summary names the missing permission" grep -qF 'Give the job `statuses: write`' "$(job)/findings-line"
new_job opened; mkdir -p "$(job)"; echo '{"report":"x","headSha":"aaaa1111"}' > "$(job)/run.json"
findings_check inform
assert_eq "a run without findings to count outputs no numbers" "/" "$COUNTS"
assert_eq "and leaves an error status, never a green one" "error" "$(status_field "d['state']")"
new_job opened; mkdir -p "$(job)"; echo bbbb2222 > "$(job)/head-sha"
echo '{"report":"x","headSha":"bbbb2222","findings":[]}' > "$(job)/run.json"
findings_check inform
assert_eq "the findings status goes on the reviewed head, not the label's" "bbbb2222" "$(cat "$FX/status-sha")"
new_job opened; mkdir -p "$(job)"; echo '{"headSha":"bbbb2222","findings":[]}' > "$(job)/run.json"
findings_check inform
assert_fail "a run for another head leaves no status" test -f "$FX/status-posted.json"
assert_ok "and says why" grep -qF "reviewed HEAD differs" "$(job)/findings-line"
assert_eq "even then the step exits 0" "0" "$RC"

# --- summary ------------------------------------------------------------------------------------
summary() { : > "$TMP/summary.md"; GITHUB_STEP_SUMMARY="$TMP/summary.md" bash "$RUN" summary >/dev/null 2>&1; }
new_job labeled tribunal; mkdir -p "$(job)"
# The binary prints the verdict and the PR URL (no review anchor).
echo "Posted COMMENT: https://github.com/acme/web-app/pull/12" > "$(job)/post.log"
cat > "$(job)/run.json" <<'JSON'
{"engine":"plain-parts","headSha":"aaaa1111","verdict":"REQUEST_CHANGES","parts":[{},{},{}],"costUsd":1.234,
 "report":"## Review of PR #12\n\n### Blocking\n\nNone.\n","findings":[],"rereview":{"priorSha":"9999eeee0000","items":[]}}
JSON
summary; RC=$?
assert_eq "summary exits 0" "0" "$RC"
assert_ok "a posted review is marked as posted" grep -qF "### Tribunal, PR #12: ✅ posted" "$TMP/summary.md"
assert_ok "it links the posted review" grep -qF "https://github.com/acme/web-app/pull/12" "$TMP/summary.md"
assert_ok "it includes the report from run.json" grep -qF "## Review of PR #12" "$TMP/summary.md"
assert_ok "it gives the verdict, parts, cost and the re-reviewed commit" \
  grep -qF 'Verdict `REQUEST_CHANGES` · 3 part(s) · US$1.23 · re-review of `9999eeee`' "$TMP/summary.md"

new_job labeled tribunal; mkdir -p "$(job)"
echo '{"headSha":"aaaa1111","report":"partial","failedParts":[{"part":2}]}' > "$(job)/run.json"
printf 'part 1 ok\ntribunal: 1 part(s) returned no findings; see failedParts in run.json\n' > "$(job)/review.log"
summary
assert_ok "failed parts are named in the summary" grep -qF "1 part(s) failed, so the report is incomplete and was not posted." "$TMP/summary.md"
assert_ok "and the reason is the engine's last line" grep -qF "⏳ not posted: tribunal: 1 part(s) returned no findings" "$TMP/summary.md"

new_job labeled tribunal; mkdir -p "$(job)"
echo "NOT POSTED: the run has failed parts" > "$(job)/post.log"
summary
assert_ok "a refused post is marked as not posted, with the reason" grep -qF "⏳ not posted: NOT POSTED: the run has failed parts" "$TMP/summary.md"
assert_ok "without a report it says so" grep -qF "No report was written." "$TMP/summary.md"

new_job labeled tribunal; mkdir -p "$(job)"
python3 -c 'import json;print(json.dumps({"headSha":"aaaa1111","report":"x"*1100000}))' > "$(job)/run.json"
summary
assert_ok "a huge report is cut to fit GitHub's summary limit" test "$(wc -c < "$TMP/summary.md")" -lt 1000000
assert_ok "and says it was cut" grep -qF "Report cut to fit" "$TMP/summary.md"

new_job labeled tribunal
summary
assert_ok "a run that failed before the review says so in the summary" \
  grep -qF "⏳ not posted: the action's setup failed before the review started" "$TMP/summary.md"

new_job labeled tribunal
: > "$TMP/summary.md"; env -u GITHUB_STEP_SUMMARY bash "$RUN" summary >/dev/null 2>&1; RC=$?
assert_eq "summary without GITHUB_STEP_SUMMARY is a no-op" "0" "$RC"

# --- cleanup ------------------------------------------------------------------------------------
new_job labeled tribunal; touch "$FX/profile-base" "$FX/label-present"; prepare
INPUT_LABEL=tribunal bash "$RUN" cleanup >/dev/null 2>&1; RC=$?
assert_eq "cleanup exits 0" "0" "$RC"
assert_ok "the label is removed" grep -q "api -X DELETE repos/acme/web-app/issues/12/labels/tribunal" "$FX/gh.log"
assert_fail "the job directory is removed" test -d "$(job)"
new_job opened
INPUT_LABEL=tribunal bash "$RUN" cleanup >/dev/null 2>&1; RC=$?
assert_eq "cleanup without the label still exits 0" "0" "$RC"
new_job labeled "needs review"; touch "$FX/label-present"
INPUT_LABEL="needs review" bash "$RUN" cleanup >/dev/null 2>&1
assert_ok "a label with a space is URL-encoded" grep -q "labels/needs%20review" "$FX/gh.log"

# --- needs a person -----------------------------------------------------------------------------
needs_human() { : > "$GITHUB_OUTPUT"; bash "$RUN" needs-human >/dev/null 2>&1; sed -n 's/^needs-human=//p' "$GITHUB_OUTPUT"; }
nh_run() { mkdir -p "$(job)"; printf '{"engine":"plain-parts","headSha":"aaaa1111","verdict":"COMMENT","findings":[]%s}' "$1" > "$(job)/run.json"; }
new_job opened; nh_run ''
assert_eq "no riskPaths in the profile: the output is empty" "" "$(needs_human)"
nh_run ',"needsHuman":{"raised":true,"reasons":[{"signal":"risk-path-touched","detail":"changes a security path: `src/auth.ts`"}]}'
assert_eq "a raised needsHuman is true" "true" "$(needs_human)"
assert_ok "its reasons go to the summary" grep -qF 'changes a security path: `src/auth.ts`' "$(job)/needs-human.md"
nh_run ',"needsHuman":{"raised":false,"reasons":[]}'
assert_eq "a calm needsHuman is false" "false" "$(needs_human)"
assert_fail "and leaves no reasons" test -f "$(job)/needs-human.md"
nh_run ',"needsHuman":{"raised":"yes"}'
assert_eq "a raised that is not a boolean is empty" "" "$(needs_human)"
new_job opened
INPUT_NEEDS_HUMAN_LABEL="needs human" NEEDS_HUMAN=true bash "$RUN" needs-human-label >/dev/null 2>&1; RC=$?
assert_eq "adding the label exits 0" "0" "$RC"
assert_ok "true adds the label" grep -qF "api -X POST repos/acme/web-app/issues/12/labels -f labels[]=needs human" "$FX/gh.log"
new_job opened; touch "$FX/label-present"
INPUT_NEEDS_HUMAN_LABEL="needs human" NEEDS_HUMAN=false bash "$RUN" needs-human-label >/dev/null 2>&1
assert_ok "false removes it, URL-encoded" grep -qF "api -X DELETE repos/acme/web-app/issues/12/labels/needs%20human" "$FX/gh.log"
new_job opened; touch "$FX/label-present"; mkdir -p "$(job)"; echo aaaa1111 > "$(job)/head-sha"
LIVE_HEAD=bbbb2222 INPUT_NEEDS_HUMAN_LABEL="needs human" NEEDS_HUMAN=false bash "$RUN" needs-human-label >/dev/null 2>&1
assert_fail "false keeps the label when the head moved during the review" grep -qF "api -X DELETE" "$FX/gh.log"
new_job opened; mkdir -p "$(job)"; echo aaaa1111 > "$(job)/head-sha"
LIVE_HEAD=bbbb2222 INPUT_NEEDS_HUMAN_LABEL="needs human" NEEDS_HUMAN=true bash "$RUN" needs-human-label >/dev/null 2>&1
assert_ok "true adds the label even when the head moved" grep -qF "api -X POST repos/acme/web-app/issues/12/labels" "$FX/gh.log"
new_job opened
INPUT_NEEDS_HUMAN_LABEL="needs human" NEEDS_HUMAN=false bash "$RUN" needs-human-label >/dev/null 2>"$TMP/nh.err"
assert_fail "removing a label that is not there does not warn" grep -q "::warning::" "$TMP/nh.err"
new_job opened
INPUT_NEEDS_HUMAN_LABEL="needs human" NEEDS_HUMAN='' bash "$RUN" needs-human-label >/dev/null 2>&1
assert_fail "an empty output leaves labels alone" grep -q "labels" "$FX/gh.log"
new_job opened; touch "$FX/labels-forbidden"
OUT="$(INPUT_NEEDS_HUMAN_LABEL="needs human" NEEDS_HUMAN=true bash "$RUN" needs-human-label 2>/dev/null)"; RC=$?
assert_eq "a forbidden label update does not fail the job" "0" "$RC"
assert_ok "it warns" grep -qF "::warning::tribunal: the needs-human label was not updated" <<<"$OUT"

# --- human review status ------------------------------------------------------------------------
human_review_check() { : > "$GITHUB_OUTPUT"; INPUT_HUMAN_REVIEW_CHECK=on bash "$RUN" human-review-check >"$TMP/hr.txt" 2>&1; RC=$?; }
hr_run() { mkdir -p "$(job)"; printf '{"engine":"plain-parts","headSha":"%s","verdict":"COMMENT","findings":[]%s}' "${2:-aaaa1111}" "$1" > "$(job)/run.json"; }
RAISED=',"needsHuman":{"raised":true,"reasons":[{"signal":"risk-path-touched","detail":"changes a security path: `src/auth.ts`"}]}'
new_job opened; hr_run "$RAISED"
human_review_check
assert_eq "human_review_check_posts_pending: the context" "Tribunal human review" "$(status_field "d['context']")"
assert_eq "human_review_check_posts_pending: the state" "pending" "$(status_field "d['state']")"
assert_eq "human_review_check_posts_pending: the description" "A person should review: risk-path-touched (#12)" "$(status_field "d['description']")"
assert_eq "the status is on the reviewed head" "aaaa1111" "$(cat "$FX/status-sha")"
assert_eq "it links the run" "https://github.com/acme/web-app/actions/runs/7" "$(status_field "d['target_url']")"
assert_eq "the step exits 0" "0" "$RC"
new_job opened; hr_run ',"needsHuman":{"raised":false,"reasons":[]}'
human_review_check
assert_eq "a calm review posts success" "success: No reason for a human review (#12)" "$(status_field "d['state']+': '+d['description']")"
new_job opened; hr_run ''
human_review_check
assert_eq "no riskPaths (no needsHuman): success, tagged with the pull request" \
  "success: No riskPaths in the profile; no human review asked (#12)" "$(status_field "d['state']+': '+d['description']")"
new_job opened; hr_run ',"needsHuman":null'
human_review_check
assert_eq "no riskPaths (needsHuman null): success" "success" "$(status_field "d['state']")"
new_job opened; hr_run ',"needsHuman":{"raised":"yes"}'
human_review_check
assert_fail "a malformed needsHuman posts no status" test -f "$FX/status-posted.json"
assert_ok "and says why" grep -qF "needsHuman is malformed" "$TMP/hr.txt"
assert_eq "even then the step exits 0" "0" "$RC"
new_job opened; mkdir -p "$(job)"
human_review_check
assert_fail "no run.json posts no status" test -f "$FX/status-posted.json"
assert_ok "and says no review ran" grep -qF "no review ran" "$TMP/hr.txt"
new_job opened; hr_run "$RAISED"
INPUT_FINDINGS_CHECK=inform bash "$RUN" findings-check >/dev/null 2>&1; human_review_check
assert_eq "both statuses on one commit are told apart" "Tribunal findings
Tribunal human review" "$(python3 -c 'import json,sys;[print(json.loads(l)["context"]) for l in open(sys.argv[1]) if l.strip()]' "$FX/statuses-posted.jsonl")"
new_job opened; hr_run "$RAISED" bbbb2222
human_review_check
assert_fail "a moved head posts no human review status" test -f "$FX/status-posted.json"
assert_ok "and says the head moved" grep -qF "reviewed HEAD differs" "$TMP/hr.txt"
assert_eq "even then the step exits 0" "0" "$RC"
# An approval given while the review ran still counts when the review raises the flag.
new_job opened; hr_run "$RAISED"
review_by dev "LGTM" APPROVED aaaa1111; echo write > "$FX/permission"
human_review_check
assert_eq "earlier_approval_clears_a_raised_flag" "success: Cleared by @dev's approval (#12)" "$(status_field "d['state']+': '+d['description']" 2>/dev/null)"
assert_ok "earlier_approval_clears_a_raised_flag: the permission is looked up" grep -qF "api repos/acme/web-app/collaborators/dev/permission --jq .permission" "$FX/gh.log"
new_job opened; hr_run "$RAISED"
review_by dev "LGTM" APPROVED 9999eeee0000; echo write > "$FX/permission"
human_review_check
assert_eq "an earlier approval of another commit leaves it pending" "pending" "$(status_field "d['state']" 2>/dev/null)"
new_job opened; hr_run "$RAISED"
review_by dev "LGTM" APPROVED aaaa1111; echo read > "$FX/permission"
human_review_check
assert_eq "an earlier approval by a reader leaves it pending" "pending" "$(status_field "d['state']" 2>/dev/null)"
new_job opened; hr_run "$RAISED"
review_by dev "LGTM" APPROVED aaaa1111; review_by dev "Wait" CHANGES_REQUESTED aaaa1111; echo write > "$FX/permission"
human_review_check
assert_eq "an approval its author took back leaves it pending" "pending" "$(status_field "d['state']" 2>/dev/null)"
new_job opened; hr_run "$RAISED"
review_by "github-actions[bot]" "LGTM" APPROVED aaaa1111; echo write > "$FX/permission"
human_review_check
assert_eq "the action's own approval leaves it pending" "pending" "$(status_field "d['state']" 2>/dev/null)"
new_job opened; hr_run "$RAISED"; touch "$FX/reviews-error"
human_review_check
assert_eq "reviews that cannot be listed leave it pending" "pending" "$(status_field "d['state']" 2>/dev/null)"
new_job opened; hr_run ',"needsHuman":{"raised":false,"reasons":[]}'; touch "$FX/statuses-forbidden"
human_review_check
assert_eq "human_review_check_forbidden_only_warns: the job rc is 0" "0" "$RC"
assert_ok "human_review_check_forbidden_only_warns: the warning" grep -qF '::warning::tribunal: the human review status was not created; give the job statuses: write' "$TMP/hr.txt"

# --- human review status on skipped commits -----------------------------------------------------
commits() { python3 -c 'import json,sys;print(json.dumps([{"sha": s} for s in sys.argv[1:]]))' "$@" > "$FX/commits.json"; }
statuses_of() { # SHA STATE DESCRIPTION [CONTEXT]: append a status to a commit's statuses (newest first)
  python3 - "$FX/statuses-$1.json" "$2" "$3" "${4:-Tribunal human review}" <<'PY2'
import json, os, sys
path, state, description, context = sys.argv[1:]
s = json.load(open(path)) if os.path.exists(path) else []
json.dump([{"context": context, "state": state, "description": description}] + s, open(path, "w"))
PY2
}
posted_count() { [ -f "$FX/statuses-posted.jsonl" ] && grep -c . "$FX/statuses-posted.jsonl" || echo 0; }

new_job synchronize; review_by "github-actions[bot]" "## Review"$'\n\n'"$PLAIN_FOOTER"
commits 1111aaaa2222 2222bbbb3333 aaaa1111
statuses_of 1111aaaa2222 success "No reason for a human review (#12)"
statuses_of 1111aaaa2222 pending "A person should review: risk-path-touched (#12)"
statuses_of 2222bbbb3333 success "No blocking or should-fix findings open" "Tribunal findings"
assert_eq "skip_status_carry_from_gate: the gate says no (once)" "false" "$(HRC=on gate)"
assert_eq "skip_status_carry_from_gate: the status is on the new head" "aaaa1111" "$(cat "$FX/status-sha" 2>/dev/null)"
assert_eq "skip_status_carry_from_gate: the context" "Tribunal human review" "$(status_field "d['context']" 2>/dev/null)"
assert_eq "skip_status_carry_from_gate: the earlier pending state is carried" "pending" "$(status_field "d['state']" 2>/dev/null)"
assert_eq "skip_status_carry_from_gate: the description names the commit it came from" \
  "Carried from 1111aaa: A person should review: risk-path-touched (#12)" "$(status_field "d['description']" 2>/dev/null)"
assert_eq "skip_status_carry_from_gate: it links the run" "https://github.com/acme/web-app/actions/runs/7" "$(status_field "d['target_url']" 2>/dev/null)"

new_job synchronize; review_by "github-actions[bot]" "$PLAIN_FOOTER"; commits aaaa1111
HRC=on gate >/dev/null
assert_eq "carry without an earlier status posts success" "success: Not reviewed by Tribunal (#12)" \
  "$(status_field "d['state']+': '+d['description']" 2>/dev/null)"

DRAFT=true new_job opened
assert_eq "skip_status_success: a draft is not reviewed" "false" "$(HRC=on ONSKIP=success gate)"
assert_eq "skip_status_success: success, not reviewed" "success: Not reviewed by Tribunal (#12)" \
  "$(status_field "d['state']+': '+d['description']" 2>/dev/null)"
assert_fail "skip_status_success: no history is read" grep -qsF "pulls/12/commits" "$FX/gh.log"

new_job synchronize
assert_eq "skip_status_pending: no Claude credential" "false" "$(HAS=false HRC=on ONSKIP=pending gate)"
assert_eq "skip_status_pending: pending, a person should review" "pending: Not reviewed by Tribunal; a person should review (#12)" \
  "$(status_field "d['state']+': '+d['description']" 2>/dev/null)"

new_job opened; files README.md
assert_eq "skip_status_paths: no changed file matches paths" "false" "$(PATHS='src/*' HRC=on ONSKIP=success gate)"
assert_eq "skip_status_paths: the head still gets its status" "success" "$(status_field "d['state']" 2>/dev/null)"

new_job synchronize "" someone/fork
HRC=on ONSKIP=pending gate >/dev/null
assert_eq "skip_status_not_posted_for_fork" "0" "$(posted_count)"
assert_fail "a fork makes no API call" test -s "$FX/gh.log"

BEFORE=0000dead1111 new_job synchronize; review_by "github-actions[bot]" "$PLAIN_FOOTER"
commits 1111aaaa2222 aaaa1111
statuses_of 1111aaaa2222 success "No reason for a human review (#12)"
statuses_of 0000dead1111 pending "A person should review: risk-path-touched (#12)"
HRC=on gate >/dev/null
assert_eq "carry_from_before_after_force_push: the previous head's pending status is carried" \
  "pending: Carried from 0000dea: A person should review: risk-path-touched (#12)" "$(status_field "d['state']+': '+d['description']" 2>/dev/null)"
assert_ok "carry_from_before_after_force_push: read through the combined status" grep -qF "api repos/acme/web-app/commits/0000dead1111/status" "$FX/gh.log"

new_job synchronize; review_by "github-actions[bot]" "Earlier. $PLAIN_FOOTER" COMMENTED 9999eeee0000
review_by dev "Looks fine" COMMENTED 1111aaaa2222
review_by "github-actions[bot]" "Latest. $PLAIN_FOOTER" COMMENTED 2222bbbb3333
commits 1111aaaa2222 aaaa1111
statuses_of 1111aaaa2222 success "No reason for a human review (#12)"
HRC=on gate >/dev/null
assert_eq "carry_from_latest_own_review: a reviewed commit without a status yet carries pending" \
  "pending: Reviewed at 2222bbb; human review status not posted yet (#12)" "$(status_field "d['state']+': '+d['description']" 2>/dev/null)"
new_job synchronize; review_by "github-actions[bot]" "Latest. $FOOTER" COMMENTED 2222bbbb3333
statuses_of 2222bbbb3333 pending "A person should review: prior-unverified (#12)"
HRC=on ONSKIP=carry gate >/dev/null
assert_eq "carry_from_latest_own_review: its status is carried (old footer too)" \
  "pending: Carried from 2222bbb: A person should review: prior-unverified (#12)" "$(status_field "d['state']+': '+d['description']" 2>/dev/null)"

new_job edited; review_by "github-actions[bot]" "$PLAIN_FOOTER" COMMENTED aaaa1111
statuses_of aaaa1111 pending "A person should review: risk-path-touched (#12)"
HRC=on ONSKIP=success gate >/dev/null
assert_eq "head_status_kept_via_combined_status" "0" "$(posted_count)"
assert_ok "head_status_kept_via_combined_status: the combined endpoint is read" grep -qF "api repos/acme/web-app/commits/aaaa1111/status" "$FX/gh.log"

new_job edited; review_by "github-actions[bot]" "$PLAIN_FOOTER" COMMENTED aaaa1111
for i in $(seq 1 130); do statuses_of aaaa1111 success "check $i" "ci/check-$i"; done
python3 - "$FX/statuses-aaaa1111.json" <<'PY2'
import json, sys
p = sys.argv[1]; s = json.load(open(p))
s.insert(120, {"context": "Tribunal human review", "state": "pending", "description": "A person should review: risk-path-touched (#12)"})
json.dump(s, open(p, "w"))
PY2
HRC=on ONSKIP=success gate >/dev/null
assert_eq "combined_status_paged: a head status on the second page is kept" "0" "$(posted_count)"
assert_ok "combined_status_paged: the second page is read" grep -qF "api repos/acme/web-app/commits/aaaa1111/status?per_page=100&page=2" "$FX/gh.log"

# A commit shared with another pull request (here #7) carries that one's status: PR 12 never keeps,
# carries or turns green from it.
new_job synchronize; review_by "github-actions[bot]" "$PLAIN_FOOTER" COMMENTED aaaa1111
statuses_of aaaa1111 success "Not reviewed by Tribunal (#7)"
HRC=on ONSKIP=carry gate >/dev/null
assert_eq "foreign_head_status_is_replaced: a status is posted" "1" "$(posted_count)"
assert_eq "foreign_head_status_is_replaced: carry stops at the other pull request's status" \
  "pending: Status on aaaa111 is another pull request's; a person should review (#12)" "$(status_field "d['state']+': '+d['description']" 2>/dev/null)"
BEFORE=0000dead1111 new_job synchronize; review_by "github-actions[bot]" "$PLAIN_FOOTER"; commits 1111aaaa2222 aaaa1111
statuses_of 1111aaaa2222 success "No reason for a human review (#12)"
statuses_of 0000dead1111 success "No reason for a human review (#7)"
HRC=on gate >/dev/null
assert_eq "foreign_status_is_not_carried: pending, not the other pull request's success" \
  "pending: Status on 0000dea is another pull request's; a person should review (#12)" "$(status_field "d['state']+': '+d['description']" 2>/dev/null)"
DRAFT=true new_job opened; statuses_of aaaa1111 success "No reason for a human review (#7)"
HRC=on ONSKIP=pending gate >/dev/null
assert_eq "foreign_status_on_opened_is_replaced" "pending: Not reviewed by Tribunal; a person should review (#12)" \
  "$(status_field "d['state']+': '+d['description']" 2>/dev/null)"

new_job labeled bug
HRC=on ONSKIP=pending gate >/dev/null
assert_eq "another label (same head) posts no skip status" "0" "$(posted_count)"
DRAFT=true new_job opened
gate >/dev/null
assert_fail "human-review-check off: a skip makes no call" test -s "$FX/gh.log"
DRAFT=true new_job ready_for_review; statuses_of aaaa1111 pending "A person should review: risk-path-touched (#12)"
HRC=on ONSKIP=success gate >/dev/null
assert_eq "a head that already has a human review status keeps it" "0" "$(posted_count)"
DRAFT=true new_job opened; touch "$FX/statuses-forbidden"
HRC=on ONSKIP=success gate >/dev/null; RC=$?
assert_ok "skip status refused: the gate still decides" grep -qx 'run=false' "$GITHUB_OUTPUT"
assert_ok "skip status refused: the warning" grep -qF '::warning::tribunal: the human review status was not created; give the job statuses: write' "$TMP/gate.txt"
new_job synchronize; review_by "github-actions[bot]" "$PLAIN_FOOTER"; touch "$FX/commits-error"
HRC=on gate >/dev/null
assert_eq "commits that cannot be listed post nothing" "0" "$(posted_count)"
assert_ok "and warn" grep -qF '::warning::tribunal: the human review status was not created' "$TMP/gate.txt"
assert_eq "and the gate still says no" "false" "$(sed -n 's/^run=//p' "$GITHUB_OUTPUT")"

for value in true On yes; do
  DRAFT=true new_job opened
  HRC="$value" gate >/dev/null
  assert_fail "gate_rejects_human_review_check_$value: no run decided" grep -q '^run=' "$GITHUB_OUTPUT"
  assert_ok "gate_rejects_human_review_check_$value: the error names the input" grep -qF "::error::tribunal: human-review-check must be 'off' or 'on', not '$value'" "$TMP/gate.txt"
done
DRAFT=true new_job opened
HRC=on ONSKIP=always gate >/dev/null
assert_fail "gate_rejects_an_unknown_skip_mode: no run decided" grep -q '^run=' "$GITHUB_OUTPUT"
assert_ok "gate_rejects_an_unknown_skip_mode: the error names the input" grep -qF "::error::tribunal: human-review-on-skip must be 'carry', 'success' or 'pending', not 'always'" "$TMP/gate.txt"

# --- approval override (pull_request_review) ----------------------------------------------------
# new_review_event STATE USER_TYPE COMMIT PERMISSION: a pull_request_review event on PR 12 (head
# aaaa1111) by `dev`; an empty PERMISSION makes the permission lookup fail.
new_review_event() {
  new_job submitted
  export GITHUB_EVENT_NAME=pull_request_review
  python3 - "$GITHUB_EVENT_PATH" "$1" "$2" "$3" <<'PY'
import json, sys
path, state, user_type, commit = sys.argv[1:]
e = {"action": "submitted", "repository": {"private": True},
     "review": {"state": state, "commit_id": commit, "user": {"login": "dev", "type": user_type}},
     "pull_request": {"number": 12, "base": {"ref": "main"}, "draft": False,
                      "head": {"sha": "aaaa1111", "repo": {"full_name": "acme/web-app"}}}}
json.dump(e, open(path, "w"))
PY
  [ -z "$4" ] || printf '%s\n' "$4" > "$FX/permission"
}
approve() { bash "$RUN" human-review-approve > "$TMP/ap.txt" 2>&1; RC=$?; }

for perm in write maintain admin; do
  new_review_event approved User aaaa1111 "$perm"
  statuses_of aaaa1111 pending "A person should review: risk-path-touched (#12)"
  approve
  assert_eq "approval_clears_pending ($perm): success" "success" "$(status_field "d['state']" 2>/dev/null)"
done
assert_eq "approval_clears_pending: the description" "Cleared by @dev's approval (#12)" "$(status_field "d['description']" 2>/dev/null)"
assert_eq "approval_clears_pending: the context" "Tribunal human review" "$(status_field "d['context']" 2>/dev/null)"
assert_eq "approval_clears_pending: on the head" "aaaa1111" "$(cat "$FX/status-sha" 2>/dev/null)"
assert_eq "approval_clears_pending: it links the run" "https://github.com/acme/web-app/actions/runs/7" "$(status_field "d['target_url']" 2>/dev/null)"
assert_eq "approval_clears_pending: the step exits 0" "0" "$RC"
assert_ok "approval_clears_pending: the permission is looked up" grep -qF "api repos/acme/web-app/collaborators/dev/permission --jq .permission" "$FX/gh.log"

new_review_event approved Bot aaaa1111 write; statuses_of aaaa1111 pending "A person should review: risk-path-touched (#12)"; approve
assert_eq "approval_by_bot_is_ignored" "0" "$(posted_count)"
assert_ok "approval_by_bot_is_ignored: says why" grep -qi "bot" "$TMP/ap.txt"
assert_eq "approval_by_bot_is_ignored: the step exits 0" "0" "$RC"

new_review_event approved User 9999eeee0000 write; statuses_of aaaa1111 pending "A person should review: risk-path-touched (#12)"; approve
assert_eq "approval_of_old_commit_is_ignored" "0" "$(posted_count)"
assert_ok "approval_of_old_commit_is_ignored: says why" grep -qF "9999eee" "$TMP/ap.txt"
assert_eq "approval_of_old_commit_is_ignored: the step exits 0" "0" "$RC"

for perm in read triage none; do
  new_review_event approved User aaaa1111 "$perm"; statuses_of aaaa1111 pending "A person should review: risk-path-touched (#12)"; approve
  assert_eq "approval_by_reader_is_ignored ($perm)" "0" "$(posted_count)"
done
assert_ok "approval_by_reader_is_ignored: says why" grep -qF "none" "$TMP/ap.txt"
new_review_event approved User aaaa1111 ""; statuses_of aaaa1111 pending "A person should review: risk-path-touched (#12)"; approve
assert_eq "a permission that cannot be read counts as no write access" "0" "$(posted_count)"
assert_eq "even then the step exits 0" "0" "$RC"
new_review_event approved User aaaa1111 write; statuses_of aaaa1111 pending "A person should review: risk-path-touched (#12)"
echo '{"login":"dev"}' > "$FX/user.json"; approve
assert_eq "an approval by the action's own identity is ignored" "0" "$(posted_count)"

new_review_event approved User aaaa1111 write; statuses_of aaaa1111 success "No reason for a human review (#12)"; approve
assert_eq "approval_without_pending_status_posts_nothing (success)" "0" "$(posted_count)"
new_review_event approved User aaaa1111 write; statuses_of aaaa1111 success "No riskPaths in the profile; no human review asked (#12)"; approve
assert_eq "approval_without_pending_status_posts_nothing (no riskPaths)" "0" "$(posted_count)"
new_review_event approved User aaaa1111 write; approve
assert_eq "approval_without_pending_status_posts_nothing (no status)" "0" "$(posted_count)"
assert_eq "approval_without_pending_status_posts_nothing: the step exits 0" "0" "$RC"
new_review_event approved User aaaa1111 write
statuses_of aaaa1111 pending "A person should review: risk-path-touched" "Tribunal findings"
statuses_of aaaa1111 success "No reason for a human review (#12)"; approve
assert_eq "another context's pending status does not count" "0" "$(posted_count)"
new_review_event approved User aaaa1111 write; statuses_of aaaa1111 pending "A person should review: risk-path-touched (#7)"; approve
assert_eq "approval_never_clears_another_pull_requests_status" "0" "$(posted_count)"
assert_ok "approval_never_clears_another_pull_requests_status: says why" grep -qF "belongs to another pull request" "$TMP/ap.txt"

new_review_event approved User aaaa1111 write; statuses_of aaaa1111 pending "A person should review: risk-path-touched (#12)"
python3 -c 'import json,sys;p=sys.argv[1];e=json.load(open(p));e["action"]="edited";json.dump(e,open(p,"w"))' "$GITHUB_EVENT_PATH"
approve
assert_eq "approval_edited_event_is_ignored" "0" "$(posted_count)"
assert_ok "approval_edited_event_is_ignored: says why" grep -qF "the review event is edited, not submitted" "$TMP/ap.txt"
assert_eq "approval_edited_event_is_ignored: the step exits 0" "0" "$RC"

new_review_event approved User aaaa1111 write
for i in $(seq 1 40); do statuses_of aaaa1111 success "check $i" "ci/check-$i"; done
python3 - "$FX/statuses-aaaa1111.json" <<'PY2'
import json, sys
p = sys.argv[1]; s = json.load(open(p))
s.append({"context": "Tribunal human review", "state": "pending", "description": "A person should review: risk-path-touched (#12)"})
json.dump(s, open(p, "w"))
PY2
approve
assert_eq "approval_finds_the_status_past_the_first_30_contexts" "success" "$(status_field "d['state']" 2>/dev/null)"
assert_ok "approval_finds_the_status_past_the_first_30_contexts: asks for 100 a page" grep -qF "api repos/acme/web-app/commits/aaaa1111/status?per_page=100&page=1" "$FX/gh.log"

for state in commented changes_requested dismissed; do
  new_review_event "$state" User aaaa1111 write; statuses_of aaaa1111 pending "A person should review: risk-path-touched (#12)"; approve
  assert_eq "comment_review_is_ignored ($state)" "0" "$(posted_count)"
done
assert_eq "comment_review_is_ignored: the step exits 0" "0" "$RC"

new_review_event approved User aaaa1111 write; touch "$FX/statuses-forbidden"
statuses_of aaaa1111 pending "A person should review: risk-path-touched (#12)"; approve
assert_eq "a refused approval status only warns: rc 0" "0" "$RC"
assert_ok "a refused approval status only warns: the warning" grep -qF '::warning::tribunal: the human review status was not created; give the job statuses: write' "$TMP/ap.txt"

new_review_event approved User aaaa1111 write; statuses_of aaaa1111 pending "A person should review: risk-path-touched (#12)"
assert_eq "review_event_never_runs_a_review" "false" "$(HRC=on ONSKIP=pending gate)"
assert_ok "review_event_never_runs_a_review: approval=true with human-review-check on" grep -qx 'approval=true' "$GITHUB_OUTPUT"
assert_eq "review_event_never_runs_a_review: no skip status" "0" "$(posted_count)"
assert_fail "review_event_never_runs_a_review: the gate makes no API call" test -s "$FX/gh.log"
new_review_event approved User aaaa1111 write
assert_eq "a review event without a Claude credential: still no review" "false" "$(HAS=false HRC=on ONSKIP=pending gate)"
assert_ok "and still approval=true (the override needs no credential)" grep -qx 'approval=true' "$GITHUB_OUTPUT"
assert_eq "and no skip status" "0" "$(posted_count)"
new_review_event approved User aaaa1111 write
assert_eq "review_event_with_check_off_follows_the_rules: not reviewed yet, it reviews" "true" "$(gate)"
assert_ok "review_event_with_check_off_follows_the_rules: decided by the event's action" grep -qF "gate: submitted" "$TMP/gate.txt"
assert_fail "review_event_with_check_off_follows_the_rules: no approval output" grep -q '^approval=' "$GITHUB_OUTPUT"
new_review_event approved User aaaa1111 write; review_by "github-actions[bot]" "$PLAIN_FOOTER"
assert_eq "review_event_with_check_off_follows_the_rules: once still skips" "false" "$(gate)"
assert_ok "review_event_with_check_off_follows_the_rules: says already reviewed" grep -qF "already reviewed (once: true)" "$TMP/gate.txt"
assert_eq "review_event_with_check_off_follows_the_rules: no status" "0" "$(posted_count)"
new_review_event approved User aaaa1111 write
assert_eq "review_event_with_check_off_follows_the_rules: no credential skips" "false" "$(HAS=false gate)"
new_review_event approved User aaaa1111 write
python3 -c 'import json,sys;p=sys.argv[1];e=json.load(open(p));e["pull_request"]["head"]["repo"]["full_name"]="someone/fork";json.dump(e,open(p,"w"))' "$GITHUB_EVENT_PATH"
assert_eq "a fork's review event does not run" "false" "$(HRC=on gate)"
assert_fail "a fork's review event gets no approval output" grep -q '^approval=' "$GITHUB_OUTPUT"
unset GITHUB_EVENT_NAME

# --- removed steps ------------------------------------------------------------------------------
for step in restore baseline human-review-skip; do
  new_job opened
  bash "$RUN" "$step" >/dev/null 2>&1; RC=$?
  assert_eq "the removed step $step is unknown" "2" "$RC"
done

finish_tests
