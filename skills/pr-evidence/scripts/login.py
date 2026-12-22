#!/usr/bin/env python3
"""login.py CONFIG ORIGIN SESSION: log an open playwright-cli session in (credentials-bypass).

Called by `run.sh login`, which validates ORIGIN. The caller is an agent, so the credentials must
not reach its context: they go to playwright-cli in a private temp file (never on argv), and
playwright-cli's output is dropped because `run-code` prints back the code it ran.
"""
import json
import os
import subprocess
import sys
import tempfile

SNIPPET = """async page => {
  const origin = %s;
  const csrf = await (await page.request.get(origin + '/api/auth/csrf')).json();
  await page.request.post(origin + '/api/auth/callback/credentials', {
    form: { email: %s, password: %s, csrfToken: csrf.csrfToken, json: 'true' },
    maxRedirects: 0
  });
  const session = await (await page.request.get(origin + '/api/auth/session')).json();
  if (!session || !session.user) throw new Error('no session');
}"""


def fail(msg):
    sys.exit("login: " + msg)


def main():
    config, origin, session = sys.argv[1:4]
    with open(config) as f:
        auth = json.load(f).get("auth")
    auth = auth if isinstance(auth, dict) else {}
    if auth.get("strategy") != "credentials-bypass":
        fail("auth.strategy is not credentials-bypass")
    email, password = auth.get("email"), auth.get("password")
    if not all(isinstance(v, str) and v for v in (email, password)):
        fail("auth.email and auth.password must be non-empty strings")
    fd, path = tempfile.mkstemp(suffix=".js")  # created with mode 0600
    try:
        with os.fdopen(fd, "w") as f:
            f.write(SNIPPET % tuple(json.dumps(v) for v in (origin.rstrip("/"), email, password)))
        rc = subprocess.run(
            ["playwright-cli", "-s=" + session, "run-code", "--filename=" + path],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=60).returncode
    except FileNotFoundError:
        fail("playwright-cli not found on PATH")
    except subprocess.TimeoutExpired:
        fail("timed out")
    finally:
        os.unlink(path)
    if rc != 0:
        fail("failed (is session '%s' open, and does the app accept the configured account?)" % session)
    print("logged in")


main()
