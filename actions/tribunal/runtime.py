#!/usr/bin/env python3
"""Trusted CI adapter: configuration, immutable releases, and the findings count.

This is setup/bookkeeping, not review logic. All subprocess arguments are arrays;
repository-controlled strings are never evaluated as shell programs.
"""
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
import tarfile
import urllib.parse

SOURCE_REPO = "xmartlabs/agent-skills"
MIN_VERSION = (116, 0, 0)
CHECK_NAME = "Tribunal findings"
# The engine's `plain_rereview::RAISED_AGAIN`: an earlier finding this run reported again, so it is
# already counted among this run's findings.
RAISED_AGAIN = "raised again by this run"
TIERS = {"critical": "blocking", "important": "should-fix"}
HUMAN_CHECK_NAME = "Tribunal human review"
HUMAN_SKIP_MODES = ("carry", "success", "pending")
NOT_REVIEWED = "Not reviewed by Tribunal"
# The legacy `permission` values that may clear the human review status (maintain reads as write).
WRITE_PERMISSIONS = ("admin", "maintain", "write")
# The mark every review the action posts is signed with, as run.sh's FOOTER_MARK.
FOOTER_MARK = "<sub>tribunal "


def setting(name, default=""):
    return os.environ.get("INPUT_" + name.upper().replace("-", "_"), default)


def semver(value):
    if not re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", value):
        raise ValueError("Tribunal version must be bundled, latest, or a stable x.y.z version")
    version = tuple(map(int, value.split(".")))
    if version < MIN_VERSION:
        raise ValueError(f"tribunal-version {value} is not supported: this action runs Tribunal 116.0.0 or later. To keep Tribunal 115.x, use tribunal-action-v1.5.7")
    return version


def validate():
    version = setting("tribunal-version", "bundled")
    if version not in ("bundled", "latest"):
        semver(version)
    for name, choices, default in (
        ("verdict", ("comment", "suggested", "no-approve"), "comment"),
        ("findings-check", ("off", "inform", "enforce"), "off"),
        ("effort", ("", "low", "medium", "high", "max"), ""),
        ("human-review-check", ("off", "on"), "off"),
        ("human-review-on-skip", HUMAN_SKIP_MODES, "carry"),
        ("fail-on", ("", "none", "blocker", "should", "nit"), "none"),
    ):
        if setting(name, default) not in choices:
            raise ValueError(f"{name} must be one of {', '.join(repr(c) for c in choices)}")
    value = setting("concurrency")
    if value and (not re.fullmatch(r"[0-9]+", value) or not 1 <= int(value) <= 2**31 - 1):
        raise ValueError("concurrency must be a positive whole number")
    if setting("needs-human-label") and setting("needs-human-label") == setting("label", "tribunal"):
        raise ValueError("needs-human-label must differ from label")
    value = setting("model")
    if value and not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:/-]*", value):
        raise ValueError("model must be a model identifier, not command-line arguments")


def review_args():
    args = []
    for name in ("model", "effort", "concurrency"):
        if setting(name):
            args += ["--" + name, setting(name)]
    return args


def call(*args, binary=False):
    result = subprocess.run(args, check=False, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if result.returncode:
        # Do not replay arbitrary tool output: it may contain credentials or PR text.
        raise ValueError(f"{args[0]} request failed (exit {result.returncode})")
    return result.stdout if binary else result.stdout.decode()


def api(path, binary=False):
    return call("gh", "api", path, binary=binary)


def api_json(path):
    return json.loads(api(path))


def pages(path, key=None):
    pages_ = json.loads(call("gh", "api", "--paginate", "--slurp", path))
    return [item for page in pages_ for item in (page[key] if key else page)]


def write(path, value):
    Path(path).write_text(json.dumps(value, sort_keys=True) + "\n")


def read(path):
    return json.loads(Path(path).read_text())


def select_latest(refs):
    candidates = []
    for ref in refs:
        value = ref.get("ref", "").removeprefix("refs/tags/tribunal/v")
        try:
            candidates.append((semver(value), value))
        except ValueError:
            pass
    if not candidates:
        raise ValueError("no supported stable Tribunal freeze was found")
    return max(candidates)[1]


def peel(obj):
    for _ in range(10):
        if obj.get("type") == "commit" and re.fullmatch(r"[0-9a-f]{40}", obj.get("sha", "")):
            return obj["sha"]
        if obj.get("type") != "tag":
            break
        obj = api_json(f"repos/{SOURCE_REPO}/git/tags/{obj['sha']}")["object"]
    raise ValueError("Tribunal freeze does not resolve to a commit")


def unpack_plugin(data, destination):
    """Extract only regular files in the tribunal plugin subtree; reject links."""
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        for member in archive:
            parts = PurePosixPath(member.name).parts
            if len(parts) < 4 or parts[1:3] != ("plugins", "tribunal"):
                continue
            rel = PurePosixPath(*parts[1:])
            if ".." in rel.parts or rel.is_absolute() or not (member.isfile() or member.isdir()):
                raise ValueError("unsafe entry in plugin archive")
            path = destination.joinpath(*rel.parts)
            if member.isdir():
                path.mkdir(parents=True, exist_ok=True)
            else:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(archive.extractfile(member).read())


def bundled_commit(root):
    """Best-effort label for the bundled checkout: a SHA, `ref:<ref>`, or `unknown`."""
    if (root / ".git").exists():
        return call("git", "-C", str(root), "rev-parse", "HEAD").strip()
    # Runners unpack `uses: owner/repo/path@ref` into .../_actions/<owner>/<repo>/<ref>/.
    if root.parent.parent.parent.name == "_actions":
        return root.name if re.fullmatch(r"[0-9a-f]{40}", root.name) else "ref:" + root.name
    return "unknown"


def resolve(job, action):
    requested = setting("tribunal-version", "bundled")
    root = action.parent.parent
    selected_version = None
    if requested == "bundled":
        # The plugin files ship in the same checkout as this script, so they are
        # already from the wrapper's commit; no download, works on forks and GHES.
        plugin = root / "plugins/tribunal"
        sha = bundled_commit(root)
    else:
        version = select_latest(pages(f"repos/{SOURCE_REPO}/git/matching-refs/tags/tribunal/v")) if requested == "latest" else requested
        semver(version)
        selected_version = version
        obj = api_json(f"repos/{SOURCE_REPO}/git/ref/tags/tribunal/v{version}")["object"]
        sha = peel(obj)
        source = job / "source"
        unpack_plugin(api(f"repos/{SOURCE_REPO}/tarball/{sha}", binary=True), source)
        plugin = source / "plugins/tribunal"
    manifest = read(plugin / ".claude-plugin/plugin.json")
    version = manifest["version"]
    semver(version)
    if selected_version is not None and version != selected_version:
        raise ValueError("selected freeze does not contain the requested plugin version")
    pin = read(plugin / "rust/release.json")
    # 117.0.0 removed methodology/; a freeze only needs the agents the engine loads.
    if not (plugin / "agents").is_dir():
        raise ValueError("selected freeze lacks required Tribunal files")
    write(job / "selection.json", {"version": version, "commit": sha, "binary": pin["tag"], "plugin": str(plugin)})
    (job / "plugin-path").write_text(str(plugin))


def event():
    return read(os.environ["GITHUB_EVENT_PATH"])["pull_request"]


def reviewed_head(job):
    """The commit the review read: the pull request's head when the review started (`head-sha`,
    which the review step writes), or the triggering event's head when no review step ran."""
    pinned = job / "head-sha"
    if pinned.is_file():
        return pinned.read_text().strip()
    return event()["head"]["sha"]


def finding_tier(finding):
    """`blocking`, `should-fix` or None: critical blocks, important is "Should fix (not blocking)"."""
    if not isinstance(finding, dict):
        return None
    return TIERS.get(finding.get("severity"))


def still_open(item):
    """Whether an earlier review's finding is still open and not already one of this run's findings."""
    return isinstance(item, dict) and item.get("status") == "still-open" and item.get("note") != RAISED_AGAIN


def open_findings(run):
    """The open blocking and should-fix findings after this run, each with where it comes from."""
    findings = run.get("findings")
    if not isinstance(findings, list):
        raise ValueError("the run has no findings list to count")

    def item(finding, source):
        return {"tier": finding_tier(finding), "file": finding.get("file"), "line": finding.get("line"),
                "title": finding.get("title"), "source": source}

    found = [item(f, "this review") for f in findings if finding_tier(f)]
    rereview = run.get("rereview")
    if isinstance(rereview, dict):
        found += [item(i, "earlier review, still open") for i in rereview.get("items") or []
                  if still_open(i) and finding_tier(i)]
    return found


def needs_human(job):
    """True or False from the run's `needsHuman`, None when it cannot be told.

    None covers no run.json, a run without `needsHuman` (the profile lists no `riskPaths`) and a
    `raised` that is not a boolean, so the label is never changed on a result nobody can read.
    """
    path = job / "run.json"
    if not path.is_file():
        return None
    run = read(path)
    if not isinstance(run, dict) or not isinstance(run.get("needsHuman"), dict):
        return None
    raised = run["needsHuman"].get("raised")
    return raised if isinstance(raised, bool) else None


def needs_human_reasons(job):
    reasons = read(job / "run.json")["needsHuman"].get("reasons") or []
    return [f"- {r.get('detail')}" for r in reasons if isinstance(r, dict)]


def post_state(job):
    """The `tribunal post --verdict` value for the job's `verdict`, or None to post the engine's own.

    The engine's verdict is REQUEST_CHANGES (a critical finding is open) or COMMENT, never an
    approval. `no-approve` passes it explicitly so the post step knows a comment was posted.
    """
    mode = (job / "verdict").read_text().strip()
    if mode == "suggested":
        return None
    if mode == "no-approve" and read(job / "run.json").get("verdict") == "REQUEST_CHANGES":
        return "request-changes"
    return "comment"


def findings_check(job):
    """The commit status for the reviewed head, the table for the job summary, and the two counts.

    A commit status, not a check run: a check run created with the job's token lands in whichever
    workflow's group GitHub picks, while a status shows on the pull request under its own name.
    """
    mode = setting("findings-check", "off")
    run = read(job / "run.json")
    head = reviewed_head(job)
    if run.get("headSha") != head:
        raise ValueError("reviewed HEAD differs from the head the review started on")
    run_url = f"{os.environ.get('GITHUB_SERVER_URL', 'https://github.com')}/{os.environ['GITHUB_REPOSITORY']}/actions/runs/{os.environ['GITHUB_RUN_ID']}"
    status = {"context": CHECK_NAME, "target_url": run_url}
    heading = f"### {CHECK_NAME}\n\nOpen findings after the tribunal review of `{head[:8]}` ({'enforced' if mode == 'enforce' else 'informative'})."
    try:
        found = open_findings(run)
    except ValueError as error:
        status.update(state="error", description="Open findings could not be counted: read the review")
        return status, f"{heading}\n\n{error}. This is not a clean review: read the review on the pull request.\n", None, None
    blocking = sum(1 for f in found if f["tier"] == "blocking")
    should_fix = sum(1 for f in found if f["tier"] == "should-fix")
    counts = f"{blocking} blocking, {should_fix} should fix open"
    if mode == "enforce" and blocking:
        state, description = "failure", counts
    elif mode == "enforce" and should_fix:
        state, description = "success", f"{counts} (should fix does not block)"
    elif blocking or should_fix:
        state, description = "success", f"{counts} (not enforced)"
    else:
        state, description = "success", "No blocking or should-fix findings open"
    lines = [heading, ""]
    if found:
        lines += ["| Tier | Where | Finding | Source |", "| --- | --- | --- | --- |"]
        for f in found:
            where = f"{f['file']}:{f['line']}" if f.get("line") is not None else str(f["file"])
            title_cell = str(f["title"] or "").replace("|", "\\|").replace("\n", " ")
            lines.append(f"| {'Blocking' if f['tier'] == 'blocking' else 'Should fix'} | `{where}` | {title_cell} | {f['source']} |")
    else:
        lines.append("Nothing open. Nits do not count.")
    status.update(state=state, description=description[:140])
    return status, "\n".join(lines) + "\n", blocking, should_fix


FAIL_LEVELS = {"critical": "blocker", "important": "should", "nit": "nit"}
FAIL_ORDER = ("blocker", "should", "nit")


def fail_on(job):
    """The log lines for `fail-on` and whether the job fails.

    It counts this run's findings and an earlier review's findings this run found still open, as
    `findings-check` does, but nits count too: critical is a blocker, important a should, nit a nit.
    A level fails on its findings and on every level above it.
    """
    level = setting("fail-on", "none") or "none"
    if level == "none":
        return [], False
    path = job / "run.json"
    if not path.is_file():
        return [f"fail-on {level}: no run record to count findings from"], True
    run = read(path)
    findings = run.get("findings") if isinstance(run, dict) else None
    if not isinstance(findings, list):
        return [f"fail-on {level}: the run record has no findings list to count"], True
    found = [f for f in findings if isinstance(f, dict)]
    rereview = run.get("rereview")
    if isinstance(rereview, dict):
        found += [i for i in rereview.get("items") or [] if still_open(i)]
    fails = FAIL_ORDER[: FAIL_ORDER.index(level) + 1]
    counts = dict.fromkeys(FAIL_ORDER, 0)
    failing = []
    for f in found:
        kind = FAIL_LEVELS.get(f.get("severity"))
        if not kind:
            continue
        counts[kind] += 1
        if kind in fails:
            where = str(f.get("file") or "no location")
            if f.get("file") and f.get("line") is not None:
                where += f":{f['line']}"
            failing.append(f"  {kind}: {f.get('title') or 'untitled'} ({where})")
    summary = ", ".join(f"{counts[k]} {k}" for k in FAIL_ORDER)
    if failing:
        return [f"fail-on {level}: the review has {summary}", *failing], True
    return [f"fail-on {level}: passes ({summary})"], False


def own_logins():
    logins = ["github-actions[bot]"]
    try:
        login = api_json("user").get("login")
        if login:
            logins.append(login)
    except (ValueError, KeyError, AttributeError):
        pass
    return logins


def human_review_status(job):
    """The "Tribunal human review" commit status for the reviewed head.

    Pending while the review raised needsHuman, success when it did not or when the profile lists
    no `riskPaths` (the run's `needsHuman` is null). A raised flag is cleared at once, as an
    approval would clear it, when a person who may clear it already approved the head (an approval
    given while the review ran). Raises ValueError when there is no run.json, `needsHuman` is
    malformed, or the head moved.
    """
    if not (job / "run.json").is_file():
        raise ValueError("no review ran (no run.json)")
    run = read(job / "run.json")
    if not isinstance(run, dict):
        raise ValueError("run.json is not a run record")
    pr = event()
    head = reviewed_head(job)
    if run.get("headSha") != head:
        raise ValueError("reviewed HEAD differs from the head the review started on")
    flag = run.get("needsHuman")
    if flag is not None and not (isinstance(flag, dict) and isinstance(flag.get("raised"), bool)):
        raise ValueError("the run's needsHuman is malformed: it does not say whether a person should look at it")
    repo = os.environ["GITHUB_REPOSITORY"]
    run_url = f"{os.environ.get('GITHUB_SERVER_URL', 'https://github.com')}/{repo}/actions/runs/{os.environ['GITHUB_RUN_ID']}"
    if flag is None:
        state, description = "success", "No riskPaths in the profile; no human review asked"
    elif flag["raised"]:
        approver = earlier_approver(repo, pr["number"], head)
        if approver:
            state, description = "success", f"Cleared by @{approver}'s approval"
        else:
            signals = ", ".join(str(r.get("signal")) for r in flag.get("reasons") or [] if isinstance(r, dict))
            state, description = "pending", f"A person should review: {signals}"
    else:
        state, description = "success", "No reason for a human review"
    return {"context": HUMAN_CHECK_NAME, "target_url": run_url, "state": state, "description": tagged(description, pr["number"])}


def pr_tag(number):
    """The suffix that marks a "Tribunal human review" status as this pull request's."""
    return f" (#{number})"


def tagged(description, number):
    """`description` with the pull request's tag, cut to GitHub's 140-character limit."""
    tag = pr_tag(number)
    return description[:140 - len(tag)] + tag


def owns_human_status(status, number):
    """Whether `status` is a "Tribunal human review" status this pull request posted.

    A commit's statuses belong to the commit, not to a pull request, so a commit shared with
    another pull request may carry that one's status. Every status the action posts ends with the
    pull request's tag; one without this pull request's tag never keeps, carries or clears a flag.
    """
    return (isinstance(status, dict) and status.get("context") == HUMAN_CHECK_NAME
            and str(status.get("description") or "").endswith(pr_tag(number)))


def carried_human_review(statuses_by_sha, number):
    """The state and description `carry` gives a commit Tribunal did not review.

    `statuses_by_sha` is the candidate commits in the order to try them: (sha, statuses) pairs, or
    (sha, statuses, True) for the commit the action's latest review read. Each commit's statuses are
    the latest per context (the combined status). The first candidate with a "Tribunal human
    review" status gives it, a status carried before keeping the commit it first came from. A
    reviewed commit without one gives pending: its status may not be posted yet. A status another
    pull request posted (the commit is shared) also gives pending: this pull request's own status on
    it is gone, and only an approval may turn it green. Without any, the commit gets success.
    """
    for sha, statuses, *reviewed in statuses_by_sha:
        found = next((s for s in statuses if isinstance(s, dict) and s.get("context") == HUMAN_CHECK_NAME), None)
        if found is not None and not owns_human_status(found, number):
            return {"state": "pending", "description": tagged(f"Status on {sha[:7]} is another pull request's; a person should review", number)}
        if found is None or found.get("state") not in ("pending", "success", "failure", "error"):
            if reviewed and reviewed[0]:
                return {"state": "pending", "description": tagged(f"Reviewed at {sha[:7]}; human review status not posted yet", number)}
            continue
        description = str(found["description"])[:-len(pr_tag(number))]
        if not re.match(r"Carried from [0-9a-f]{7}: ", description):
            description = f"Carried from {sha[:7]}: {description}"
        return {"state": found["state"], "description": tagged(description, number)}
    return {"state": "success", "description": tagged(NOT_REVIEWED, number)}


def pr_reviews(repo, number):
    """The pull request's reviews, oldest first: the listing the gate's `once` reads too."""
    listed = call("gh", "api", "--paginate", f"repos/{repo}/pulls/{number}/reviews?per_page=100", "--jq", ".[] | tojson")
    return [r for r in (json.loads(line) for line in listed.splitlines() if line.strip()) if isinstance(r, dict)]


def latest_own_review_commit(repo, number):
    """The commit the action's latest own review read (the reviews the gate's `once` counts), or None."""
    logins = own_logins()
    commit = None
    for review in pr_reviews(repo, number):
        if ((review.get("user") or {}).get("login") in logins
                and FOOTER_MARK in (review.get("body") or "") and review.get("commit_id")):
            commit = review["commit_id"]
    return commit


def combined_statuses(repo, sha):
    """A commit's combined status: the latest status of each context, every page of it.

    GitHub pages the combined status's `statuses` (30 by default, at most 100), so a commit with
    more contexts than one page holds is read page by page until `total_count` are in.
    """
    statuses, page = [], 1
    while True:
        listed = json.loads(api(f"repos/{repo}/commits/{sha}/status?per_page=100&page={page}"))
        if not isinstance(listed, dict) or not isinstance(listed.get("statuses"), list):
            return statuses
        statuses += listed["statuses"]
        total = listed.get("total_count")
        if not listed["statuses"] or not isinstance(total, int) or len(statuses) >= total:
            return statuses
        page += 1


def approval_refusal(repo, review, head, logins):
    """Why `review` cannot clear the human review status of `head`, or None when it can.

    It can when it is an approval of `head` by a user who is not a bot, not one of the action's own
    `logins`, and has write, maintain or admin access. A permission that cannot be read counts as
    no write access.
    """
    user = review.get("user") if isinstance(review.get("user"), dict) else {}
    login, commit, state = user.get("login") or "", review.get("commit_id") or "", str(review.get("state") or "")
    if state.lower() != "approved":
        return f"the review is {state or 'without a state'}, not an approval"
    if not login:
        return "the review has no author"
    if user.get("type") == "Bot":
        return f"@{login} is a bot"
    if not head or commit != head:
        return f"the approval is of {commit[:7] or 'an unknown commit'}, not the head {head[:7]}"
    if login in logins:
        return f"@{login} is the action's own identity"
    try:
        path = f"repos/{repo}/collaborators/{urllib.parse.quote(login, safe='')}/permission"
        permission = call("gh", "api", path, "--jq", ".permission").strip()
    except ValueError:
        return f"could not read @{login}'s permission"
    if permission not in WRITE_PERMISSIONS:
        return f"@{login} has {permission or 'no'} access, not write"
    return None


def earlier_approver(repo, number, head):
    """The login of a person whose approval of `head`, already on the pull request, clears the flag.

    Each user's latest approval, change request or dismissal counts, so an approval its author
    later took back does not. None when there is none, or the reviews cannot be read (the status
    then stays pending, the safe side).
    """
    try:
        reviews = pr_reviews(repo, number)
    except ValueError as error:
        print(f"tribunal: could not list the reviews for an earlier approval: {error}", file=sys.stderr)
        return None
    latest = {}
    for review in reviews:
        login = (review.get("user") or {}).get("login") if isinstance(review.get("user"), dict) else None
        if login and str(review.get("state") or "").upper() in ("APPROVED", "CHANGES_REQUESTED", "DISMISSED"):
            latest[login] = review
    if not latest:
        return None
    logins = own_logins()
    for login, review in latest.items():
        if approval_refusal(repo, review, head, logins) is None:
            return login
    return None


def human_review_approval_status():
    """The "Tribunal human review" status a `pull_request_review` event clears, or why it does not.

    Returns (status, None) when a `submitted` review passes `approval_refusal` while the head's
    newest human review status is pending, else (None, reason). An absent status is not cleared: a
    review that failed must not be cleared blind.
    """
    repo, payload = os.environ["GITHUB_REPOSITORY"], read(os.environ["GITHUB_EVENT_PATH"])
    if payload.get("action") != "submitted":
        return None, f"the review event is {payload.get('action') or 'without an action'}, not submitted"
    review = payload.get("review") if isinstance(payload.get("review"), dict) else {}
    pr = payload.get("pull_request") if isinstance(payload.get("pull_request"), dict) else {}
    head = (pr.get("head") or {}).get("sha") or ""
    reason = approval_refusal(repo, review, head, own_logins())
    if reason:
        return None, reason
    found = next((s for s in combined_statuses(repo, head)
                  if isinstance(s, dict) and s.get("context") == HUMAN_CHECK_NAME), None)
    if found is not None and not owns_human_status(found, pr.get("number")):
        return None, f"the head's {HUMAN_CHECK_NAME} status belongs to another pull request"
    if found is None or found.get("state") != "pending":
        current = found.get("state") if found else "none"
        return None, f"the head's {HUMAN_CHECK_NAME} status is {current}, not pending"
    login = review["user"]["login"]
    run_url = f"{os.environ.get('GITHUB_SERVER_URL', 'https://github.com')}/{repo}/actions/runs/{os.environ['GITHUB_RUN_ID']}"
    return {"context": HUMAN_CHECK_NAME, "target_url": run_url, "state": "success",
            "description": tagged(f"Cleared by @{login}'s approval", pr["number"])}, None


def human_review_skip_status():
    """The "Tribunal human review" status for the event's head, which Tribunal did not review.

    None when the head already has one of this pull request's: an event that did not change the
    head (an edit, a reopen) must not replace the status a review or an approval left on it. One
    another pull request left (the head is shared) is replaced. `carry` looks, in order, at the
    previous head of a push (still readable after a force-push), the commit the action's latest
    review read, and the pull request's earlier commits, newest first.
    """
    mode = setting("human-review-on-skip", "carry")
    if mode not in HUMAN_SKIP_MODES:
        raise ValueError(f"human-review-on-skip must be one of {', '.join(repr(m) for m in HUMAN_SKIP_MODES)}")
    repo, payload = os.environ["GITHUB_REPOSITORY"], read(os.environ["GITHUB_EVENT_PATH"])
    pr = payload["pull_request"]
    head = pr["head"]["sha"]

    def statuses(sha):
        return combined_statuses(repo, sha)

    if any(owns_human_status(s, pr["number"]) for s in statuses(head)):
        return None
    if mode == "success":
        state = {"state": "success", "description": tagged(NOT_REVIEWED, pr["number"])}
    elif mode == "pending":
        state = {"state": "pending", "description": tagged(f"{NOT_REVIEWED}; a person should review", pr["number"])}
    else:
        def candidates():
            before = payload.get("before")
            if payload.get("action") == "synchronize" and isinstance(before, str) and before and before != head:
                yield before, statuses(before)
            reviewed = latest_own_review_commit(repo, pr["number"])
            if reviewed:
                yield reviewed, statuses(reviewed), True
            shas = call("gh", "api", "--paginate", f"repos/{repo}/pulls/{pr['number']}/commits", "--jq", ".[].sha").split()
            for sha in reversed(shas):
                if sha != head:
                    yield sha, statuses(sha)
        state = carried_human_review(candidates(), pr["number"])
    run_url = f"{os.environ.get('GITHUB_SERVER_URL', 'https://github.com')}/{repo}/actions/runs/{os.environ['GITHUB_RUN_ID']}"
    return {"context": HUMAN_CHECK_NAME, "target_url": run_url, **state}


def main():
    command = sys.argv[1]
    job = Path(os.environ["RUNNER_TEMP"]) / "tribunal"
    if command == "validate":
        validate()
    elif command == "args":
        print("\n".join(review_args()))
    elif command == "resolve":
        resolve(job, Path(__file__).resolve().parent)
    elif command == "findings-check":
        status, table, blocking, should_fix = findings_check(job)
        write(job / "status.json", status)
        (job / "findings-table.md").write_text(table)
        with open(os.environ.get("GITHUB_OUTPUT", os.devnull), "a") as outputs:
            outputs.write(f"blocking={'' if blocking is None else blocking}\nshould-fix={'' if should_fix is None else should_fix}\n")
        print(f"{status['state']}: {status['description']}")
    elif command == "human-review-check":
        status = human_review_status(job)
        write(job / "human-status.json", status)
        print(f"{status['state']}: {status['description']}")
    elif command == "human-review-skip":
        (job / "human-status.json").unlink(missing_ok=True)
        status = human_review_skip_status()
        if status is None:
            print(f"left as it is: the head already has a {HUMAN_CHECK_NAME} status")
        else:
            write(job / "human-status.json", status)
            print(f"{status['state']}: {status['description']}")
    elif command == "human-review-approve":
        (job / "human-status.json").unlink(missing_ok=True)
        status, reason = human_review_approval_status()
        if status is None:
            print(f"not cleared: {reason}")
        else:
            write(job / "human-status.json", status)
            print(f"{status['state']}: {status['description']}")
    elif command == "needs-human":
        flag = None
        (job / "needs-human.md").unlink(missing_ok=True)
        try:
            flag = needs_human(job)
            if flag:
                (job / "needs-human.md").write_text("\n".join(needs_human_reasons(job)) + "\n")
        except (OSError, ValueError) as error:
            flag = None
            print(f"needs-human: {error}", file=sys.stderr)
        with open(os.environ.get("GITHUB_OUTPUT", os.devnull), "a") as outputs:
            outputs.write(f"needs-human={'' if flag is None else str(flag).lower()}\n")
    elif command == "fail-on":
        lines, failed = fail_on(job)
        for line in lines:
            print(f"tribunal: {line}", file=sys.stderr)
        if failed:
            sys.exit(1)
    elif command == "post-state":
        print(post_state(job) or "")
    elif command == "check-head":
        if read(job / "run.json").get("headSha") != reviewed_head(job):
            raise ValueError("reviewed HEAD differs from the head the review started on; refusing to publish")
    else:
        raise ValueError("unknown runtime command")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, OSError, TypeError, tarfile.TarError) as error:
        print(f"tribunal: {error}", file=sys.stderr)
        sys.exit(1)
    except Exception as error:  # one line for the log and job summary, never a traceback
        print(f"tribunal: unexpected {type(error).__name__}: {error}", file=sys.stderr)
        sys.exit(1)
