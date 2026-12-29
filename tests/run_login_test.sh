#!/usr/bin/env bash
# run.sh login / config must never show the configured credentials to their caller.
# A fake playwright-cli records its arguments and the code file, and echoes the code like the real one.
DIR="$(cd "$(dirname "$0")/.." && pwd)"
. "$DIR/tests/helper.sh"
RUN="$DIR/skills/pr-evidence/scripts/run.sh"
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
echo "run_login_test:"
mkdir -p "$TMP/bin"
cat > "$TMP/bin/playwright-cli" <<'PW'
#!/usr/bin/env bash
printf '%s\n' "$@" > "$FX/args"
for a in "$@"; do
  case "$a" in
    --filename=*) f="${a#--filename=}"; printf '%s' "$f" > "$FX/path"; cp "$f" "$FX/code"; cat "$f"; cat "$f" >&2 ;;
  esac
done
exit "${PW_RC:-0}"
PW
chmod +x "$TMP/bin/playwright-cli"
export PATH="$TMP/bin:$PATH" FX="$TMP"
cat > "$TMP/ok.json" <<'JSON'
{"testOrigin":"http://localhost:3001/","auth":{"strategy":"credentials-bypass","email":"e2e@test.local","password":"HUSH'\"$x`\\"}}
JSON
has() { grep -qF -- "$1" "$2"; }
encoded="$(python3 -c 'import json,sys;print(json.dumps(json.load(open(sys.argv[1]))["auth"]["password"]))' "$TMP/ok.json")"

bash "$RUN" login --config "$TMP/ok.json" s1 > "$TMP/out" 2>&1
assert_eq   "login succeeds" 0 "$?"
assert_eq   "prints only the result" "logged in" "$(cat "$TMP/out")"
assert_ok   "uses the given session" has "-s=s1" "$TMP/args"
assert_fail "password is not on argv" has HUSH "$TMP/args"
assert_ok   "password reaches the browser JSON-encoded" has "password: $encoded" "$TMP/code"
assert_ok   "origin comes from the config" has 'origin = "http://localhost:3001";' "$TMP/code"
assert_fail "code file is deleted" test -e "$(cat "$TMP/path")"

PW_RC=1 bash "$RUN" login --config "$TMP/ok.json" s1 > "$TMP/out" 2>&1
assert_eq   "failed login exits non-zero" 1 "$?"
assert_fail "failed login hides the password" has HUSH "$TMP/out"
assert_fail "code file is deleted after a failure" test -e "$(cat "$TMP/path")"

rm -f "$TMP/args"
sed 's#http://localhost:3001/#https://app.example.com#' "$TMP/ok.json" > "$TMP/prod.json"
sed 's#credentials-bypass#none#' "$TMP/ok.json" > "$TMP/none.json"
assert_fail "production origin refused" bash "$RUN" login --config "$TMP/prod.json" s1
assert_fail "other strategies refused"  bash "$RUN" login --config "$TMP/none.json" s1
assert_fail "session is required"       bash "$RUN" login --config "$TMP/ok.json"
assert_fail "refusals never reach the browser" test -e "$TMP/args"

bash "$RUN" config "$TMP/ok.json" > "$TMP/out" 2>&1
assert_ok   "config shows the strategy" has credentials-bypass "$TMP/out"
assert_fail "config masks the password" has HUSH "$TMP/out"
printf '{"boot":"KEY=HUSH run","auth":{"strategy":"session-cookie","cookieFile":"state.json","cookie":"HUSH","pwd":"HUSH","keys":["HUSH"]}}' > "$TMP/cookie.json"
bash "$RUN" config "$TMP/cookie.json" > "$TMP/out" 2>&1
assert_ok   "config keeps file paths readable" has state.json "$TMP/out"
assert_fail "config masks every unknown key" has HUSH "$TMP/out"
finish_tests
