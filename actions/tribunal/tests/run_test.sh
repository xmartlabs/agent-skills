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
# Fake gh: profile lookups answer from $FX/profile-<base|default|head>; the pull request's files,
# its reviews and the token's user from $FX/files.json, reviews.json and user.json through --jq.
# Everything is logged.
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
    cp "$6" "$FX/status-posted.json" ;;
  *contents/.claude/review-profile.json*)
    case "$*" in
      *"?ref=main "*|*"?ref=main") f=base ;;
      *"?ref=$HEAD_SHA"*) f=head ;;
      *) f=default ;;
    esac
    [ -f "$FX/profile-$f" ] || { echo "gh: Not Found (HTTP 404)" >&2; exit 1; }
    if [ -f "$FX/rules-$f" ] || [ -f "$FX/rules-missing-$f" ]; then echo '{"from":"'"$f"'","projectRules":".claude/review-rules.md"}'
    else echo '{"from":"'"$f"'"}'; fi ;;
  *contents/.claude/review-rules.md*)
    case "$*" in *"?ref=main"*) f=base ;; *"?ref=$HEAD_SHA"*) f=head ;; *) f=default ;; esac
    [ -f "$FX/rules-$f" ] && echo "<!-- rules from $f -->" || { echo "gh: Not Found (HTTP 404)" >&2; exit 1; } ;;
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

# new_job ACTION [LABEL] [HEAD_REPO]; DRAFT=true makes the pull request a draft.
new_job() {
  rm -rf "$TMP/runner" "${FX:?}"/*; mkdir -p "$TMP/runner"
  export RUNNER_TEMP="$TMP/runner" GITHUB_OUTPUT="$TMP/runner/out" GITHUB_PATH="$TMP/runner/path"
  export GITHUB_EVENT_PATH="$TMP/runner/event.json"
  python3 - "$GITHUB_EVENT_PATH" "$1" "${2:-}" "${3:-acme/web-app}" "${DRAFT:-false}" "${PRIVATE-true}" <<'PY'
import json, sys
path, action, label, head, draft, private = sys.argv[1:]
e = {"action": action, "pull_request": {"number": 12, "base": {"ref": "main"}, "draft": draft == "true",
     "head": {"sha": "aaaa1111", "repo": {"full_name": head}}}}
if private: e["repository"] = {"private": private == "true"}
if label: e["label"] = {"name": label}
json.dump(e, open(path, "w"))
PY
  manifest "$SHA"
}
# gate: the action's defaults unless PATHS, ONCE or DRAFTS say otherwise.
gate() {
  : > "$GITHUB_OUTPUT"
  HAS_CLAUDE_AUTH="${HAS:-true}" INPUT_LABEL=tribunal INPUT_PATHS="${PATHS:-}" INPUT_ONCE="${ONCE:-true}" \
    INPUT_DRAFTS="${DRAFTS:-false}" bash "$RUN" gate > "$TMP/gate.txt" 2>&1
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
args() { tr '\n' ' ' < "$(job)/profile-args"; }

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
assert_eq "a base profile without projectRules passes no rules" "" "$(args)"
assert_ok "the selection is recorded" test -f "$(job)/selection.json"

new_job labeled tribunal; manifest "0000000000000000000000000000000000000000000000000000000000000000"
prepare; RC=$?
assert_ok "a checksum mismatch fails prepare" test "$RC" -ne 0
assert_fail "no binary is kept after a mismatch" test -f "$(job)/bin-path"

new_job labeled tribunal; touch "$FX/profile-base" "$FX/rules-base"
prepare
assert_eq "the base profile's rules file is passed as --rules" "--rules $(job)/review-rules.md " "$(args)"
assert_eq "the rules come from the base branch" "<!-- rules from base -->" "$(cat "$(job)/review-rules.md")"

new_job labeled tribunal; touch "$FX/profile-default" "$FX/rules-default"
prepare
assert_eq "without a base profile, the default branch's rules are passed" "<!-- rules from default -->" "$(cat "$(job)/review-rules.md")"

new_job labeled tribunal; touch "$FX/profile-head" "$FX/rules-head"
prepare
assert_eq "without a base or default profile the PR's rules are used" \
  "--rules $(job)/review-rules.md " "$(args)"
assert_eq "the PR's rules come from its head commit" "<!-- rules from head -->" "$(cat "$(job)/review-rules.md")"

new_job labeled tribunal
prepare; RC=$?
assert_eq "without any profile prepare still succeeds" "0" "$RC"
assert_eq "without any profile no rules are passed" "" "$(args)"
assert_fail "and no profile is written" test -f "$(job)/review-profile.json"

new_job labeled tribunal; touch "$FX/profile-base" "$FX/rules-missing-base" "$FX/rules-head"
prepare; RC=$?
assert_ok "a projectRules file missing where the profile is fails prepare" test "$RC" -ne 0
assert_fail "and the PR's own copy is not used instead" test -f "$(job)/review-rules.md"

# A PATH with the basic tools only, so no gh from the machine running the tests leaks in.
mkdir -p "$TMP/nogh"
for c in git bash sh env python3 tar gzip xz sha256sum shasum perl cut sed grep cat mkdir find cp ln chmod date head tail tr rm dirname basename uname sort wc awk touch ls xargs mktemp readlink tee; do
  p="$(command -v "$c" 2>/dev/null)" && ln -sf "$p" "$TMP/nogh/$c"
done
new_job labeled tribunal; touch "$FX/profile-base"
PATH="$TMP/bin:$TMP/nogh" prepare; RC=$?
assert_eq "prepare works on a runner without gh" "0" "$RC"
assert_ok "it installs gh from its release" grep -q "cli/cli/releases/download/v2.103.3/gh_2.103.3_linux_amd64.tar.gz" "$FX/curl.log"
assert_ok "the installed gh is the one that reads the profile" grep -q "contents/.claude/review-profile.json" "$FX/gh.log"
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

new_job labeled tribunal; touch "$FX/profile-base" "$FX/rules-base"
INPUT_MODEL=claude-model INPUT_EFFORT=high INPUT_CONCURRENCY=3 prepare
review
assert_eq "review_command_line: rules, model, effort and concurrency go in" \
  "ARGS=review --pr 12 --repo acme/web-app --no-post --out $(job)/run.json --rules $(job)/review-rules.md --model claude-model --effort high --concurrency 3 --head-sha aaaa1111 --prior auto --prior-author github-actions[bot]" \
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
LIVE_HEAD=bbbb2222 review; RC=$?
assert_ok "moved head before review fails" test "$RC" -ne 0
assert_fail "moved head never dispatches the engine" test -f "$FX/tribunal-review.env"
assert_ok "moved head reason reaches the review log" grep -qF 'PR head moved before review' "$(job)/review.log"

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
assert_eq "verdict_mapping: comment always posts a comment" "ARGS=post --from $(job)/run.json --verdict comment" "$(post_args)"
assert_fail "verdict_mapping: comment dismisses nothing" grep -qF "dismissals" "$FX/gh.log"
verdict_post suggested REQUEST_CHANGES
assert_eq "verdict_mapping: suggested posts the engine's own verdict (no --verdict)" "ARGS=post --from $(job)/run.json" "$(post_args)"
verdict_post suggested COMMENT
assert_eq "verdict_mapping: suggested passes no --verdict on a COMMENT either" "ARGS=post --from $(job)/run.json" "$(post_args)"
assert_fail "verdict_mapping: suggested dismisses nothing" grep -qF "dismissals" "$FX/gh.log"
verdict_post no-approve REQUEST_CHANGES
assert_eq "verdict_mapping: no-approve posts REQUEST_CHANGES as a change request" \
  "ARGS=post --from $(job)/run.json --verdict request-changes" "$(post_args)"
assert_fail "verdict_mapping: and dismisses nothing" grep -qF "dismissals" "$FX/gh.log"
verdict_post no-approve COMMENT
assert_eq "verdict_mapping: no-approve posts COMMENT as a comment" "ARGS=post --from $(job)/run.json --verdict comment" "$(post_args)"
assert_ok "and the action's earlier change request (plain footer) is dismissed" \
  grep -qF "api -X PUT repos/acme/web-app/pulls/12/reviews/1/dismissals" "$FX/gh.log"
assert_fail "a person's change request is not" grep -qF "reviews/2/dismissals" "$FX/gh.log"
assert_fail "nor the action's earlier comment" grep -qF "reviews/3/dismissals" "$FX/gh.log"
verdict_post no-approve "REQUEST CHANGES"
assert_eq "verdict_mapping: the old engine's spelling is not a change request" \
  "ARGS=post --from $(job)/run.json --verdict comment" "$(post_args)"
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
new_job opened
INPUT_NEEDS_HUMAN_LABEL="needs human" NEEDS_HUMAN=false bash "$RUN" needs-human-label >/dev/null 2>"$TMP/nh.err"
assert_fail "removing a label that is not there does not warn" grep -q "::warning::" "$TMP/nh.err"
new_job opened
INPUT_NEEDS_HUMAN_LABEL="needs human" NEEDS_HUMAN= bash "$RUN" needs-human-label >/dev/null 2>&1
assert_fail "an empty output leaves labels alone" grep -q "labels" "$FX/gh.log"
new_job opened; touch "$FX/labels-forbidden"
OUT="$(INPUT_NEEDS_HUMAN_LABEL="needs human" NEEDS_HUMAN=true bash "$RUN" needs-human-label 2>/dev/null)"; RC=$?
assert_eq "a forbidden label update does not fail the job" "0" "$RC"
assert_ok "it warns" grep -qF "::warning::tribunal: the needs-human label was not updated" <<<"$OUT"

# --- removed steps ------------------------------------------------------------------------------
for step in restore baseline human-review-check human-review-skip human-review-approve; do
  new_job opened
  bash "$RUN" "$step" >/dev/null 2>&1; RC=$?
  assert_eq "the removed step $step is unknown" "2" "$RC"
done

finish_tests
