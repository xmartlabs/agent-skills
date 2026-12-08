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
MIN_VERSION = (115, 2, 0)
CHECK_NAME = "Tribunal findings"
# The engine's `plain_rereview::RAISED_AGAIN`: an earlier finding this run reported again, so it is
# already counted among this run's findings.
RAISED_AGAIN = "raised again by this run"
TIERS = {"critical": "blocking", "important": "should-fix"}


def setting(name, default=""):
    return os.environ.get("INPUT_" + name.upper().replace("-", "_"), default)


def semver(value):
    if not re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", value):
        raise ValueError("Tribunal version must be bundled, latest, or a stable x.y.z version")
    version = tuple(map(int, value.split(".")))
    if version < MIN_VERSION:
        raise ValueError("Tribunal versions before 115.2.0 are not supported by this action")
    return version


def validate():
    version = setting("tribunal-version", "bundled")
    if version not in ("bundled", "latest"):
        semver(version)
    for name, choices, default in (
        ("verdict", ("comment", "suggested", "no-approve"), "comment"),
        ("findings-check", ("off", "inform", "enforce"), "off"),
        ("effort", ("", "low", "medium", "high", "max"), ""),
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
    if not (plugin / "agents").is_dir() or not (plugin / "methodology").is_dir():
        raise ValueError("selected freeze lacks required Tribunal files")
    write(job / "selection.json", {"version": version, "commit": sha, "binary": pin["tag"], "plugin": str(plugin)})
    (job / "plugin-path").write_text(str(plugin))


def event():
    return read(os.environ["GITHUB_EVENT_PATH"])["pull_request"]


DEFAULT_RULES = ".claude/review-rules.md"


def profile(job):
    """The repository's rules file, passed to the engine with `--rules`.

    It is the file the profile names in `projectRules`, read where the profile is. Without a
    profile, or without `projectRules`, it is `.claude/review-rules.md`, tried at the same refs;
    when that is missing too the review has no rules.
    """
    pr = event()
    repo = os.environ["GITHUB_REPOSITORY"]
    base = pr["base"].get("sha") or pr["base"]["ref"]
    head = pr["head"]["sha"]
    raw = None
    selected = None
    for ref in (base, None, head):
        query = "" if ref is None else "?ref=" + urllib.parse.quote(ref, safe="")
        path = f"repos/{repo}/contents/.claude/review-profile.json{query}"
        result = subprocess.run(["gh", "api", "-H", "Accept: application/vnd.github.raw", path], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        if result.returncode == 0:
            raw, selected = result.stdout, query
            break
        if b"HTTP 404" not in result.stderr:
            raise ValueError("could not load the repository review profile")
    args = []
    if raw is not None:
        (job / "review-profile.json").write_bytes(raw)
        data = json.loads(raw)
        rule_path = data.get("projectRules") if isinstance(data, dict) else None
        if rule_path:
            if not isinstance(rule_path, str) or PurePosixPath(rule_path).is_absolute() or ".." in PurePosixPath(rule_path).parts:
                raise ValueError("projectRules must be a repository-relative path")
            result = subprocess.run(["gh", "api", "-H", "Accept: application/vnd.github.raw", f"repos/{repo}/contents/{urllib.parse.quote(rule_path, safe='/')}{selected}"], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            if result.returncode != 0:
                where = f"at {selected[len('?ref='):]}" if selected else "on the default branch"
                if b"HTTP 404" in result.stderr:
                    raise ValueError(f"projectRules file {rule_path} was not found {where}")
                raise ValueError(f"could not load projectRules file {rule_path} {where}")
            (job / "review-rules.md").write_bytes(result.stdout)
            args = ["--rules", str(job / "review-rules.md")]
    if not args:
        for ref in (base, None, head):
            query = "" if ref is None else "?ref=" + urllib.parse.quote(ref, safe="")
            result = subprocess.run(["gh", "api", "-H", "Accept: application/vnd.github.raw", f"repos/{repo}/contents/{DEFAULT_RULES}{query}"], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            if result.returncode == 0:
                (job / "review-rules.md").write_bytes(result.stdout)
                args = ["--rules", str(job / "review-rules.md")]
                break
            if b"HTTP 404" not in result.stderr:
                raise ValueError(f"could not load {DEFAULT_RULES}")
    (job / "profile-args").write_text("".join(a + "\n" for a in args))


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
    head = event()["head"]["sha"]
    if run.get("headSha") != head:
        raise ValueError("reviewed HEAD differs from the triggering event")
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


def main():
    command = sys.argv[1]
    job = Path(os.environ["RUNNER_TEMP"]) / "tribunal"
    if command == "validate":
        validate()
    elif command == "args":
        print("\n".join(review_args()))
    elif command == "resolve":
        resolve(job, Path(__file__).resolve().parent)
    elif command == "profile":
        profile(job)
    elif command == "findings-check":
        status, table, blocking, should_fix = findings_check(job)
        write(job / "status.json", status)
        (job / "findings-table.md").write_text(table)
        with open(os.environ.get("GITHUB_OUTPUT", os.devnull), "a") as outputs:
            outputs.write(f"blocking={'' if blocking is None else blocking}\nshould-fix={'' if should_fix is None else should_fix}\n")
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
    elif command == "post-state":
        print(post_state(job) or "")
    elif command == "check-head":
        if read(job / "run.json").get("headSha") != event()["head"]["sha"]:
            raise ValueError("reviewed HEAD differs from the triggering event; refusing to publish")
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
