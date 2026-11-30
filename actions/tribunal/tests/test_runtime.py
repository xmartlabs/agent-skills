"""Offline tests for immutable version resolution and artifact provenance."""
import copy
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

SPEC = importlib.util.spec_from_file_location("runtime", Path(__file__).resolve().parents[1] / "runtime.py")
runtime = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(runtime)


# What `tribunal post` really prints: the PR URL from `gh pr view --json url`, with no review anchor.
ENGINE_POST_LOG = "Posted COMMENT: https://github.com/acme/web-app/pull/12\n"


class RuntimeTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.job = Path(self.temp.name) / "tribunal"
        (self.job / "data").mkdir(parents=True)
        self.pr = {"number": 12, "base": {"ref": "main", "sha": "b" * 40}, "head": {"sha": "a" * 40, "ref": "feature/widgets"}}
        self.env = patch.dict(os.environ, {"RUNNER_TEMP": self.temp.name, "GITHUB_REPOSITORY": "acme/web-app", "GITHUB_RUN_ID": "8", "GITHUB_WORKFLOW_REF": "acme/web-app/.github/workflows/tribunal.yml@refs/pull/12/merge"}, clear=True)
        self.env.start()
        self.addCleanup(self.env.stop)
        self.event = patch.object(runtime, "event", return_value=self.pr)
        self.event.start()
        self.addCleanup(self.event.stop)
        runtime.write(self.job / "selection.json", {"version": "115.2.0", "commit": "c" * 40, "binary": "tribunal-rust-v115.2.0"})
        runtime.write(self.job / "profile-hashes.json", {"profile": "profile-hash", "rules": "rules-hash"})
        self.row = {"schemaVersion": 3, "repo": "acme/web-app", "pr": 12, "headSha": "d" * 40, "posted": True, "ts": "2026-11-05T12:00:00Z", "findings": [{"id": "F1", "severity": "important", "body": "Check this finding"}]}
        self.review = {"id": 99, "commit_id": "d" * 40, "state": "COMMENTED", "user": {"login": "github-actions[bot]"}, "body": "Review\n<sub>tribunal v115.2.0</sub>"}
        self.payload = {"schemaVersion": 1, "identity": runtime.identity(self.job), "workflow": "acme/web-app/.github/workflows/tribunal.yml", "run": 7, "review": 99, "row": self.row}
        self.artifact = {"id": 20, "name": "tribunal-baseline-pr-12-7-1", "expired": False, "workflow_run": {"id": 7}}
        self.run_artifacts = {8: [], 7: [self.artifact]}
        self.reviews = [self.review]
        self.source_run = {"workflow_id": 10, "path": ".github/workflows/tribunal.yml", "event": "pull_request", "head_repository": {"full_name": "acme/web-app"}, "pull_requests": [{"number": 12}]}

    def archive(self, payload=None, extra=False):
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w") as archive:
            archive.writestr("baseline.json", json.dumps(payload or self.payload))
            if extra:
                archive.writestr("auth.json", "secret")
        return buf.getvalue()

    def api(self, path):
        return {"repos/acme/web-app/actions/runs/8": {"workflow_id": 10}, "repos/acme/web-app/actions/runs/7": self.source_run, "repos/acme/web-app/pulls/12/reviews/99": self.review, "user": {"login": "dev"}}[path]

    def pages(self, path, key=None):
        if path.startswith("repos/acme/web-app/actions/workflows/10/runs?"):
            self.assertIn("branch=feature%2Fwidgets", path)
            self.assertEqual("workflow_runs", key)
            return [{"id": run} for run in self.run_artifacts]
        if path.startswith("repos/acme/web-app/actions/runs/"):
            self.assertEqual("artifacts", key)
            return self.run_artifacts[int(path.split("/")[5])]
        if path.startswith("repos/acme/web-app/pulls/12/reviews"):
            return self.reviews
        raise AssertionError("unexpected listing " + path)

    def restore(self, archive=None):
        with patch.object(runtime, "api_json", side_effect=self.api), patch.object(runtime, "pages", side_effect=self.pages), patch.object(runtime, "api", return_value=archive or self.archive()):
            runtime.restore_baseline(self.job)

    def save(self):
        with patch.object(runtime, "api_json", side_effect=self.api), patch.object(runtime, "pages", side_effect=self.pages):
            runtime.save_baseline(self.job)

    def test_latest_ignores_other_tools_legacy_and_prereleases(self):
        refs = [{"ref": "refs/tags/" + x} for x in ("tribunal/v115", "tribunal/v115.1.0", "tribunal/v115.2.0", "tribunal/v115.10.0", "tribunal/v116.0.0-rc.1", "tribunal-rust-v999.0.0", "other/v999.0.0")]
        self.assertEqual("115.10.0", runtime.select_latest(refs))

    def test_latest_requires_supported_freeze(self):
        with self.assertRaises(ValueError):
            runtime.select_latest([{"ref": "refs/tags/tribunal/v114.0.0"}])

    def test_exact_version_cannot_be_shell_argument(self):
        for version in ("115.2.0;echo x", "../main", "115.2.0-rc.1", "v115.2.0", "115.02.0"):
            with self.subTest(version=version), self.assertRaises(ValueError):
                runtime.semver(version)

    def test_annotated_tag_is_peeled_once_to_commit(self):
        with patch.object(runtime, "api_json", return_value={"object": {"type": "commit", "sha": "e" * 40}}) as api:
            self.assertEqual("e" * 40, runtime.peel({"type": "tag", "sha": "f" * 40}))
            api.assert_called_once()

    def test_tag_cycle_is_rejected(self):
        with patch.object(runtime, "api_json", return_value={"object": {"type": "tag", "sha": "f" * 40}}), self.assertRaises(ValueError):
            runtime.peel({"type": "tag", "sha": "f" * 40})

    def test_archive_rejects_symlinks_and_traversal(self):
        for name, kind in (("repo/plugins/tribunal/../../escape", tarfile.REGTYPE), ("repo/plugins/tribunal/link", tarfile.SYMTYPE)):
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w:gz") as archive:
                item = tarfile.TarInfo(name)
                item.type = kind
                archive.addfile(item, io.BytesIO())
            with self.subTest(name=name), self.assertRaises(ValueError):
                runtime.unpack_plugin(buf.getvalue(), self.job / "source")

    def test_latest_manifest_must_match_selected_tag(self):
        with patch.dict(os.environ, {"INPUT_TRIBUNAL_VERSION": "latest"}), patch.object(runtime, "pages", return_value=[{"ref": "refs/tags/tribunal/v115.3.0"}]), patch.object(runtime, "api_json", return_value={"object": {"type": "commit", "sha": "e" * 40}}), patch.object(runtime, "api", return_value=b"archive"), patch.object(runtime, "unpack_plugin"), patch.object(runtime, "read", return_value={"version": "115.2.0"}):
            with self.assertRaisesRegex(ValueError, "requested plugin version"):
                runtime.resolve(self.job, Path(__file__).resolve().parents[1])

    def plugin_archive(self, version="115.3.0"):
        files = {
            "plugins/tribunal/.claude-plugin/plugin.json": json.dumps({"version": version}),
            "plugins/tribunal/rust/release.json": json.dumps({"tag": "tribunal-rust-v" + version}),
            "plugins/tribunal/agents/lens.md": "Lens from selected commit",
            "plugins/tribunal/methodology/review.md": "Methodology from selected commit",
            "plugins/homosapiens/skills/homosapiens/SKILL.md": "Homosapiens from selected commit",
        }
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w:gz") as archive:
            for name, body in files.items():
                item = tarfile.TarInfo("snapshot/" + name)
                data = body.encode()
                item.size = len(data)
                archive.addfile(item, io.BytesIO(data))
        return buf.getvalue()

    def test_exact_and_latest_archives_bind_every_asset_to_commit(self):
        for requested in ("115.3.0", "latest"):
            with self.subTest(requested=requested):
                action = Path(self.temp.name) / "no-git/actions/tribunal"
                archive = self.plugin_archive()
                with patch.dict(os.environ, {"INPUT_TRIBUNAL_VERSION": requested, "ACTION_REF": "tribunal-action-v1"}), patch.object(runtime, "pages", return_value=[{"ref": "refs/tags/tribunal/v115.3.0"}]), patch.object(runtime, "api_json", return_value={"sha": "e" * 40, "object": {"type": "commit", "sha": "e" * 40}}), patch.object(runtime, "api", return_value=archive) as api:
                    runtime.resolve(self.job, action)
                api.assert_called_once_with("repos/xmartlabs/agent-skills/tarball/" + "e" * 40, binary=True)
                selection = runtime.read(self.job / "selection.json")
                self.assertEqual("115.3.0", selection["version"])
                self.assertEqual("e" * 40, selection["commit"])
                self.assertEqual("tribunal-rust-v115.3.0", selection["binary"])
                self.assertIn("selected commit", (Path(selection["plugin"]) / "agents/lens.md").read_text())
                self.assertIn("selected commit", (Path(selection["homosapiens"]) / "SKILL.md").read_text())

    def bundled_checkout(self, root):
        for name, body in {
            "plugins/tribunal/.claude-plugin/plugin.json": json.dumps({"version": "115.2.0"}),
            "plugins/tribunal/rust/release.json": json.dumps({"tag": "tribunal-rust-v115.2.0"}),
            "plugins/tribunal/agents/lens.md": "Local lens",
            "plugins/tribunal/methodology/review.md": "Local methodology",
            "plugins/homosapiens/skills/homosapiens/SKILL.md": "Local homosapiens",
        }.items():
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_text(body)
        return root / "actions/tribunal"

    def test_bundled_uses_local_files_without_network(self):
        for layout, commit in (("_actions/acme/agent-skills/tribunal-action-v1", "ref:tribunal-action-v1"), ("_actions/acme/agent-skills/" + "e" * 40, "e" * 40), ("plain-copy", "unknown")):
            with self.subTest(layout=layout):
                action = self.bundled_checkout(Path(self.temp.name) / "work" / layout)
                with patch.dict(os.environ, {"INPUT_TRIBUNAL_VERSION": "bundled"}), patch.object(runtime, "api", side_effect=AssertionError("network")), patch.object(runtime, "api_json", side_effect=AssertionError("network")):
                    runtime.resolve(self.job, action)
                selection = runtime.read(self.job / "selection.json")
                self.assertEqual(commit, selection["commit"])
                self.assertEqual("tribunal-rust-v115.2.0", selection["binary"])
                self.assertEqual(str(action.parent.parent / "plugins/tribunal"), selection["plugin"])

    def test_reviewer_is_only_checked_when_the_template_is_used(self):
        with patch.dict(os.environ, {"INPUT_REVIEWER": "mobile"}):
            runtime.validate()
            profile = subprocess.CompletedProcess([], 0, stdout=b"{}", stderr=b"")
            with patch.object(runtime.subprocess, "run", return_value=profile):
                runtime.profile(self.job, Path("unused-plugin"))
            missing = subprocess.CompletedProcess([], 1, stdout=b"", stderr=b"gh: Not Found (HTTP 404)")
            with patch.object(runtime.subprocess, "run", return_value=missing), self.assertRaisesRegex(ValueError, "reviewer must be one of"):
                runtime.profile(self.job, Path("unused-plugin"))

    def test_missing_project_rules_names_the_file(self):
        profile = subprocess.CompletedProcess([], 0, stdout=json.dumps({"projectRules": ".claude/review-rules.md"}).encode(), stderr=b"")
        missing = subprocess.CompletedProcess([], 1, stdout=b"", stderr=b"gh: Not Found (HTTP 404)")
        with patch.object(runtime.subprocess, "run", side_effect=[profile, missing]), self.assertRaisesRegex(ValueError, r"\.claude/review-rules\.md"):
            runtime.profile(self.job, Path("unused-plugin"))

    def test_unexpected_errors_print_one_line(self):
        script = Path(__file__).resolve().parents[1] / "runtime.py"
        (self.job / "run.json").write_text("[]")  # .get on a list: an AttributeError, not a ValueError
        env = dict(os.environ, RUNNER_TEMP=self.temp.name)
        result = subprocess.run([sys.executable, str(script), "check-head"], env=env, capture_output=True, text=True)
        self.assertEqual(1, result.returncode)
        self.assertNotIn("Traceback", result.stderr)
        self.assertEqual(1, len(result.stderr.strip().splitlines()))

    def test_conventions_token_refuses_an_engine_that_would_leak_it(self):
        action = self.bundled_checkout(Path(self.temp.name) / "wrapper")
        with patch.dict(os.environ, {"HAS_CONVENTIONS_TOKEN": "true"}):
            with self.assertRaisesRegex(ValueError, "conventions-token needs Tribunal 115.4.0"):
                runtime.resolve(self.job, action)
        with patch.dict(os.environ, {"HAS_CONVENTIONS_TOKEN": "false"}):
            runtime.resolve(self.job, action)
        manifest = action.parent.parent / "plugins/tribunal/.claude-plugin/plugin.json"
        manifest.write_text(json.dumps({"version": "115.4.0"}))
        with patch.dict(os.environ, {"HAS_CONVENTIONS_TOKEN": "true"}):
            runtime.resolve(self.job, action)

    def test_needs_human_inputs_require_115_13(self):
        action = self.bundled_checkout(Path(self.temp.name) / "wrapper")
        manifest = action.parent.parent / "plugins/tribunal/.claude-plugin/plugin.json"
        manifest.write_text(json.dumps({"version": "115.12.0"}))
        both = "needs-human-label, human-review-check need Tribunal 115.13.0 or later"
        with patch.dict(os.environ, {"INPUT_NEEDS_HUMAN_LABEL": "needs-human-review", "INPUT_HUMAN_REVIEW_CHECK": "on"}):
            with self.assertRaisesRegex(ValueError, both):
                runtime.resolve(self.job, action)
        with patch.dict(os.environ, {"INPUT_NEEDS_HUMAN_LABEL": "needs-human-review", "INPUT_HUMAN_REVIEW_CHECK": "off"}):
            with self.assertRaisesRegex(ValueError, "^needs-human-label needs Tribunal 115.13.0 or later"):
                runtime.resolve(self.job, action)
        with patch.dict(os.environ, {"INPUT_NEEDS_HUMAN_LABEL": "", "INPUT_HUMAN_REVIEW_CHECK": "on"}):
            with self.assertRaisesRegex(ValueError, "^human-review-check needs Tribunal 115.13.0 or later"):
                runtime.resolve(self.job, action)
        with patch.dict(os.environ, {"INPUT_NEEDS_HUMAN_LABEL": "", "INPUT_HUMAN_REVIEW_CHECK": "off"}):
            runtime.resolve(self.job, action)
        manifest.write_text(json.dumps({"version": "115.13.0"}))
        with patch.dict(os.environ, {"INPUT_NEEDS_HUMAN_LABEL": "needs-human-review", "INPUT_HUMAN_REVIEW_CHECK": "on"}):
            runtime.resolve(self.job, action)

    def test_missing_freeze_never_falls_back_to_bundled(self):
        with patch.dict(os.environ, {"INPUT_TRIBUNAL_VERSION": "115.3.0"}), patch.object(runtime, "api_json", side_effect=ValueError("missing freeze")), self.assertRaisesRegex(ValueError, "missing freeze"):
            runtime.resolve(self.job, Path(__file__).resolve().parents[1])

    def test_clean_posted_row_is_saved_but_not_reused(self):
        self.row["headSha"] = self.pr["head"]["sha"]
        self.row["findings"] = []
        self.review["commit_id"] = self.row["headSha"]
        (self.job / "post.log").write_text(ENGINE_POST_LOG)
        (self.job / "data/metrics.jsonl").write_text(json.dumps(self.row) + "\n")
        self.save()
        payload = runtime.read(self.job / "baseline/baseline.json")
        self.assertEqual([], payload["row"]["findings"])
        payload["run"] = 7
        self.pr["head"]["sha"] = "f" * 40
        with self.assertRaisesRegex(ValueError, "no findings"):
            self.restore(self.archive(payload))

    def test_empty_configured_rules_are_snapshotted_and_passed(self):
        profile = json.dumps({"projectRules": ".claude/review-rules.md"}).encode()
        response = subprocess.CompletedProcess([], 0, stdout=profile, stderr=b"")
        empty = subprocess.CompletedProcess([], 0, stdout=b"", stderr=b"")
        with patch.object(runtime.subprocess, "run", side_effect=[response, empty]):
            runtime.profile(self.job, Path("unused-plugin"))
        rules = self.job / "review-rules.md"
        self.assertTrue(rules.is_file(), "even empty rules must be materialized")
        self.assertEqual(b"", rules.read_bytes())
        self.assertIn("--rules\n" + str(rules), (self.job / "profile-args").read_text())
        self.assertEqual(runtime.digest(b""), runtime.read(self.job / "profile-hashes.json")["rules"])

    def test_structured_arguments_keep_values_separate(self):
        with patch.dict(os.environ, {"INPUT_MODEL": "claude-model", "INPUT_EFFORT": "high", "INPUT_CONCURRENCY": "2", "INPUT_BOT_COMMENTS": "true"}):
            self.assertEqual(["--model", "claude-model", "--effort", "high", "--concurrency", "2", "--no-codex", "--bot-comments"], runtime.review_args())

    def test_verified_baseline_is_restored(self):
        self.restore()
        self.assertEqual(self.row, json.loads((self.job / "data/metrics.jsonl").read_text()))
        self.assertEqual(self.row, runtime.read(self.job / "prior-row.json"))

    @staticmethod
    def kept(title, file="src/a.ts", **fields):
        return {"file": file, "line": 3, "title": title, "survived": True, "severity": "important", **fields}

    def test_finding_tier_follows_the_report_sections(self):
        kept = self.kept
        self.assertEqual("blocking", runtime.finding_tier(kept("b", blocking=True)))
        self.assertEqual("should-fix", runtime.finding_tier(kept("s", blocking=False, rankedBelowBlocking=True, rankWorth=4)))
        for name, finding in (
            ("worth 3", kept("q", blocking=False, rankedBelowBlocking=True, rankWorth=3)),
            ("pre-existing", kept("p", blocking=False, rankedBelowBlocking=True, rankWorth=5, preExistingCode=True)),
            ("demoted by the gate", kept("d", blocking=False, verifiedByGateNote="no anchor")),
            ("killed", {**kept("k", blocking=True), "survived": False}),
            ("nit", kept("n", blocking=False, severity="nit")),
            ("boolean worth", kept("w", blocking=False, rankedBelowBlocking=True, rankWorth=True)),
        ):
            with self.subTest(name):
                self.assertIsNone(runtime.finding_tier(finding))

    def findings_run(self, findings, **metrics):
        runtime.write(self.job / "run.json", {"metrics": {"headSha": "a" * 40, "reviewMode": "full", "findings": findings, **metrics}})

    def check(self, mode):
        with patch.dict(os.environ, {"INPUT_FINDINGS_CHECK": mode}):
            return runtime.findings_check(self.job)

    def test_findings_check_counts_and_concludes_by_mode(self):
        self.findings_run([self.kept("b", blocking=True), self.kept("s", file="src/b.ts", blocking=False, rankedBelowBlocking=True, rankWorth=5)])
        status, table, blocking, should_fix = self.check("inform")
        self.assertEqual((1, 1), (blocking, should_fix))
        self.assertEqual(("Tribunal findings", "success"), (status["context"], status["state"]))
        self.assertEqual("1 blocking, 1 should fix open (not enforced)", status["description"])
        self.assertIn("`src/b.ts:3`", table)
        status = self.check("enforce")[0]
        self.assertEqual(("failure", "1 blocking, 1 should fix open"), (status["state"], status["description"]))
        self.findings_run([self.kept("n", blocking=False, severity="nit")])
        status, table, blocking, should_fix = self.check("enforce")
        self.assertEqual(("success", 0, 0), (status["state"], blocking, should_fix))
        self.assertEqual("No blocking or should-fix findings open", status["description"])

    def test_findings_check_without_a_row_is_never_green(self):
        runtime.write(self.job / "run.json", {"report": "x", "metrics": {"headSha": "a" * 40}})
        for mode in ("inform", "enforce"):
            status, table, blocking, should_fix = self.check(mode)
            self.assertEqual(("error", None, None), (status["state"], blocking, should_fix))
            self.assertIn("could not be counted", status["description"])
            self.assertIn("not a clean review", table)

    def test_status_description_fits_github_limit(self):
        self.findings_run([self.kept(str(i), file=f"src/{i}.ts", blocking=True) for i in range(3)])
        self.assertLessEqual(len(self.check("inform")[0]["description"]), 140)

    def test_findings_check_refuses_another_head(self):
        runtime.write(self.job / "run.json", {"metrics": {"headSha": "e" * 40, "findings": []}})
        with self.assertRaises(ValueError):
            self.check("inform")

    def test_incremental_check_keeps_prior_findings_until_fixed(self):
        prior = {"findings": [
            self.kept("fixed", file="src/1.ts", blocking=True),
            self.kept("still open", file="src/2.ts", blocking=True),
            self.kept("unclear", file="src/3.ts", blocking=False, rankedBelowBlocking=True, rankWorth=4),
            self.kept("carried", file="src/4.ts", blocking=True),
            self.kept("raised again", file="src/5.ts", blocking=True),
            self.kept("old nit", file="src/6.ts", blocking=False, severity="nit"),
        ]}
        runtime.write(self.job / "prior-row.json", prior)
        verification = [
            {"file": "src/1.ts", "title": "fixed", "blocking": True, "verdict": "FIXED"},
            {"file": "src/2.ts", "title": "still open", "blocking": True, "verdict": "STILL_OPEN"},
            {"file": "src/3.ts", "title": "unclear", "blocking": False, "verdict": "CANNOT_TELL"},
        ]
        # Raised again, now ranked below blocking: its new tier wins and it is counted once.
        self.findings_run([self.kept("raised again", file="src/5.ts", blocking=False, rankedBelowBlocking=True, rankWorth=4)],
                          reviewMode="incremental", priorVerification=verification)
        status, summary, blocking, should_fix = self.check("inform")
        self.assertEqual((2, 2), (blocking, should_fix))
        self.assertNotIn("| fixed |", summary)
        self.assertIn("re-checked: still open", summary)
        self.assertIn("re-checked: could not tell", summary)
        self.assertIn("carried forward without a re-check", summary)
        self.assertEqual(1, summary.count("raised again"))

    def test_full_review_ignores_the_prior_row(self):
        runtime.write(self.job / "prior-row.json", {"findings": [self.kept("old", blocking=True)]})
        self.findings_run([], reviewMode="full")
        self.assertEqual("No blocking or should-fix findings open", self.check("inform")[0]["description"])

    def test_no_approve_never_posts_an_approval(self):
        for mode, verdict, expected in (
            ("no-approve", "APPROVE", "comment"),
            ("no-approve", "COMMENT", "comment"),
            ("no-approve", "REQUEST CHANGES", "request-changes"),
            ("no-approve", None, "comment"),
            ("comment", "REQUEST CHANGES", "comment"),
            ("suggested", "APPROVE", None),
        ):
            with self.subTest(mode=mode, verdict=verdict):
                (self.job / "verdict").write_text(mode + "\n")
                runtime.write(self.job / "run.json", {"verdict": verdict})
                self.assertEqual(expected, runtime.post_state(self.job))
        with patch.dict(os.environ, {"INPUT_VERDICT": "no-approve"}):
            runtime.validate()

    def test_needs_human_reads_run_json(self):
        raised = {"needsHuman": {"raised": True, "reasons": [{"signal": "panel-cut", "detail": "the panel was cut"}]}}
        for name, run, expected in (
            ("raised", raised, True),
            ("not raised", {"needsHuman": {"raised": False, "reasons": []}}, False),
            ("older engine", {}, None),
            ("no raised key", {"needsHuman": {"reasons": []}}, None),
            ("raised null", {"needsHuman": {"raised": None}}, None),
            ("raised a string", {"needsHuman": {"raised": "true"}}, None),
            ("skipped", {"skipped": True, "reason": "draft"}, None),
            ("no file", None, None),
        ):
            with self.subTest(name):
                (self.job / "run.json").unlink(missing_ok=True)
                if run is not None:
                    runtime.write(self.job / "run.json", run)
                self.assertEqual(expected, runtime.needs_human(self.job))

    def test_suggested_never_approves_while_raised(self):
        (self.job / "verdict").write_text("suggested\n")
        for verdict, raised, expected in (
            ("APPROVE", True, "comment"),
            ("APPROVE", False, None),
            ("REQUEST CHANGES", True, None),
        ):
            with self.subTest(verdict=verdict, raised=raised):
                runtime.write(self.job / "run.json", {"verdict": verdict, "needsHuman": {"raised": raised, "reasons": []}})
                self.assertEqual(expected, runtime.post_state(self.job))
        runtime.write(self.job / "run.json", {"verdict": "APPROVE"})
        self.assertIsNone(runtime.post_state(self.job))

    def human_run(self, raised, reasons=(), head="a" * 40, reviews=()):
        """A run.json; the pull request's reviews are `reviews`, and every author has write access."""
        runtime.write(self.job / "run.json", {"metrics": {"headSha": head}, "needsHuman": {"raised": raised, "reasons": list(reasons)}})
        for name, value in (("pr_reviews", list(reviews)), ("own_logins", ["github-actions[bot]"])):
            stub = patch.object(runtime, name, return_value=value)
            stub.start()
            self.addCleanup(stub.stop)
        stub = patch.object(runtime, "call", return_value="write\n")
        stub.start()
        self.addCleanup(stub.stop)

    @staticmethod
    def approval(login="dev", state="APPROVED", commit="a" * 40, user_type="User"):
        return {"user": {"login": login, "type": user_type}, "state": state, "commit_id": commit}

    def test_human_review_status_counts_an_earlier_approval(self):
        self.human_run(True, [{"signal": "panel-cut", "detail": "x"}], reviews=[self.approval()])
        status = runtime.human_review_status(self.job)
        self.assertEqual(("success", "Cleared by @dev's approval (#12)"), (status["state"], status["description"]))
        runtime.call.assert_called_once_with("gh", "api", "repos/acme/web-app/collaborators/dev/permission", "--jq", ".permission")

    def test_human_review_status_ignores_approvals_that_cannot_clear(self):
        for reviews in ([self.approval(commit="e" * 40)], [self.approval(user_type="Bot")],
                        [self.approval(login="github-actions[bot]")], [self.approval(state="COMMENTED")],
                        [self.approval(), self.approval(state="CHANGES_REQUESTED")]):
            with self.subTest(reviews=reviews):
                self.human_run(True, [{"signal": "panel-cut", "detail": "x"}], reviews=reviews)
                self.assertEqual("pending", runtime.human_review_status(self.job)["state"])

    def test_human_review_status_ignores_an_approval_below_write(self):
        self.human_run(True, [{"signal": "panel-cut", "detail": "x"}], reviews=[self.approval()])
        runtime.call.return_value = "read\n"
        self.assertEqual("pending", runtime.human_review_status(self.job)["state"])

    def test_human_review_status_names_an_engine_skip(self):
        runtime.write(self.job / "run.json", {"skipped": True, "reason": "deployment pull request"})
        with self.assertRaisesRegex(ValueError, "engine skipped"):
            runtime.human_review_status(self.job)
        (self.job / "run.json").unlink()
        with self.assertRaisesRegex(ValueError, "no review ran"):
            runtime.human_review_status(self.job)

    def test_combined_statuses_reads_every_page(self):
        statuses = [{"context": f"ci/{i}", "state": "success"} for i in range(130)]
        asked = []

        def api(path):
            asked.append(path)
            page = int(path.rsplit("page=", 1)[1])
            return json.dumps({"total_count": len(statuses), "statuses": statuses[(page - 1) * 100:page * 100]})

        with patch.object(runtime, "api", side_effect=api):
            self.assertEqual(statuses, runtime.combined_statuses("acme/web-app", "a" * 40))
        self.assertEqual([f"repos/acme/web-app/commits/{'a' * 40}/status?per_page=100&page={n}" for n in (1, 2)], asked)

    def test_human_review_status_pending_when_raised(self):
        self.human_run(True, [{"signal": "panel-cut", "detail": "x"}, {"signal": "lens-empty", "detail": "y"}])
        with patch.dict(os.environ, {"GITHUB_SERVER_URL": "https://github.com"}):
            status = runtime.human_review_status(self.job)
        self.assertEqual({"context": "Tribunal human review", "target_url": "https://github.com/acme/web-app/actions/runs/8", "state": "pending", "description": "A person should review: panel-cut, lens-empty (#12)"}, status)

    def test_human_review_status_success_when_quiet(self):
        self.human_run(False)
        status = runtime.human_review_status(self.job)
        self.assertEqual(("success", "No reason for a human review (#12)"), (status["state"], status["description"]))

    def test_human_review_status_description_fits_github_limit(self):
        self.human_run(True, [{"signal": "s" * 30, "detail": "x"} for _ in range(8)])
        description = runtime.human_review_status(self.job)["description"]
        self.assertEqual(140, len(description))
        self.assertTrue(description.endswith("s (#12)"), description)

    def test_human_review_status_refuses_a_moved_head(self):
        self.human_run(True, [{"signal": "panel-cut", "detail": "x"}], head="e" * 40)
        with self.assertRaises(ValueError):
            runtime.human_review_status(self.job)

    def test_human_review_status_refuses_an_old_engine(self):
        runtime.write(self.job / "run.json", {"metrics": {"headSha": "a" * 40}})
        with self.assertRaises(ValueError):
            runtime.human_review_status(self.job)

    @staticmethod
    def human_status(state, description, context="Tribunal human review"):
        return {"context": context, "state": state, "description": description}

    def test_carry_takes_the_newest_earlier_status(self):
        history = [
            ("c" * 40, [self.human_status("success", "x (#12)", context="Tribunal findings")]),
            ("d" * 40, [self.human_status("pending", "A person should review: panel-cut (#12)"), self.human_status("success", "No reason for a human review (#12)")]),
            ("e" * 40, [self.human_status("success", "No reason for a human review (#12)")]),
        ]
        self.assertEqual({"state": "pending", "description": "Carried from ddddddd: A person should review: panel-cut (#12)"}, runtime.carried_human_review(history, 12))

    def test_carry_without_history_is_success(self):
        self.assertEqual({"state": "success", "description": "Not reviewed by Tribunal (#12)"}, runtime.carried_human_review([], 12))
        only_other = [("c" * 40, [self.human_status("failure", "2 blocking (#12)", context="Tribunal findings")])]
        self.assertEqual({"state": "success", "description": "Not reviewed by Tribunal (#12)"}, runtime.carried_human_review(only_other, 12))

    def test_carry_cleared_status_carries_success(self):
        cleared = [("d" * 40, [self.human_status("success", "Cleared by dev's approval (#12)"), self.human_status("pending", "A person should review: panel-cut (#12)")])]
        self.assertEqual({"state": "success", "description": "Carried from ddddddd: Cleared by dev's approval (#12)"}, runtime.carried_human_review(cleared, 12))

    def test_carry_reviewed_commit_without_status_is_pending(self):
        history = [("b" * 40, []), ("d" * 40, [], True), ("e" * 40, [self.human_status("success", "No reason for a human review (#12)")])]
        self.assertEqual({"state": "pending", "description": "Reviewed at ddddddd; human review status not posted yet (#12)"}, runtime.carried_human_review(history, 12))

    def test_carry_order_follows_the_candidates(self):
        history = [("b" * 40, [self.human_status("pending", "A person should review: panel-cut (#12)")]), ("d" * 40, [self.human_status("success", "x (#12)")], True)]
        self.assertEqual("Carried from bbbbbbb: A person should review: panel-cut (#12)", runtime.carried_human_review(history, 12)["description"])

    def test_carry_keeps_the_first_origin_and_fits_github_limit(self):
        carried = [("d" * 40, [self.human_status("pending", "Carried from ccccccc: A person should review: panel-cut (#12)")])]
        self.assertEqual("Carried from ccccccc: A person should review: panel-cut (#12)", runtime.carried_human_review(carried, 12)["description"])
        long = [("d" * 40, [self.human_status("pending", "s" * 200 + " (#12)")])]
        description = runtime.carried_human_review(long, 12)["description"]
        self.assertEqual(140, len(description))
        self.assertTrue(description.endswith("s (#12)"), description)

    def test_carry_never_takes_another_pull_requests_status(self):
        """Fede's case: a commit shared with PR 7 carries PR 7's success. PR 12 must not turn green."""
        for foreign in ("No reason for a human review (#7)", "Not reviewed by Tribunal (#7)", "Not reviewed by Tribunal",
                        "Cleared by @dev's approval (#123)", "Carried from ccccccc: No reason for a human review (#7)"):
            with self.subTest(foreign=foreign):
                history = [("d" * 40, [self.human_status("success", foreign)]),
                           ("e" * 40, [self.human_status("success", "No reason for a human review (#12)")])]
                self.assertEqual({"state": "pending", "description": "Status on ddddddd is another pull request's; a person should review (#12)"},
                                 runtime.carried_human_review(history, 12))

    def test_status_ownership_reads_the_suffix(self):
        own, other = self.human_status("success", "x (#12)"), self.human_status("success", "x (#123)")
        self.assertTrue(runtime.owns_human_status(own, 12))
        self.assertFalse(runtime.owns_human_status(other, 12))
        self.assertFalse(runtime.owns_human_status(self.human_status("success", "x (#12)", context="Tribunal findings"), 12))
        self.assertFalse(runtime.owns_human_status({"context": "Tribunal human review", "state": "success"}, 12))

    def test_human_review_on_skip_mode_is_validated(self):
        with patch.dict(os.environ, {"INPUT_HUMAN_REVIEW_ON_SKIP": "fail"}), self.assertRaises(ValueError):
            runtime.validate()

    def test_human_review_check_mode_is_validated(self):
        with patch.dict(os.environ, {"INPUT_HUMAN_REVIEW_CHECK": "maybe"}), self.assertRaises(ValueError):
            runtime.validate()

    def test_findings_check_mode_is_validated(self):
        with patch.dict(os.environ, {"INPUT_FINDINGS_CHECK": "on"}), self.assertRaises(ValueError):
            runtime.validate()

    def test_restore_rejects_incompatible_identity(self):
        for field, bad in (("repository", "other/repo"), ("pr", 13), ("version", "115.3.0"), ("base", "wrong"), ("hashes", {}), ("pluginCommit", "wrong")):
            payload = copy.deepcopy(self.payload)
            payload["identity"][field] = bad
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.restore(self.archive(payload))

    def test_restore_rejects_untrusted_source_workflow(self):
        for field, bad in (("workflow_id", 11), ("event", "push"), ("head_repository", {"full_name": "fork/web-app"}), ("pull_requests", [{"number": 13}])):
            original = self.source_run[field]
            self.source_run[field] = bad
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.restore()
            self.source_run[field] = original

    def test_restore_rejects_unpublished_wrong_head_wrong_author_or_empty_findings(self):
        for field, bad in (("posted", False), ("findings", []), ("schemaVersion", 2), ("headSha", "wrong")):
            payload = copy.deepcopy(self.payload)
            payload["row"][field] = bad
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.restore(self.archive(payload))
        self.review["user"]["login"] = "someone-else"
        with self.assertRaises(ValueError):
            self.restore()

    def test_restore_rejects_missing_expired_or_current_artifact(self):
        for changes in ({"expired": True}, {"name": "another-artifact"}):
            original = dict(self.artifact)
            self.artifact.update(changes)
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.restore()
            self.artifact.clear()
            self.artifact.update(original)
        current = dict(self.artifact, name="tribunal-baseline-pr-12-8-1", workflow_run={"id": 8})
        self.run_artifacts = {8: [current], 7: []}
        with self.assertRaisesRegex(ValueError, "no prior baseline"):
            self.restore()

    def test_restore_takes_newest_run_with_a_baseline(self):
        self.run_artifacts = {8: [], 9: [], 7: [self.artifact], 6: [dict(self.artifact, id=5, name="tribunal-baseline-pr-12-6-1", workflow_run={"id": 6})]}
        self.restore()
        self.assertEqual(self.row, json.loads((self.job / "data/metrics.jsonl").read_text()))

    def test_restore_rejects_deleted_head_repository_without_traceback(self):
        self.source_run["head_repository"] = None
        with self.assertRaisesRegex(ValueError, "another workflow"):
            self.restore()

    def test_restore_rejects_extra_files_and_malformed_archive(self):
        for archive in (self.archive(extra=True), b"not-a-zip"):
            with self.subTest(archive=archive[:10]), self.assertRaises((ValueError, zipfile.BadZipFile)):
                self.restore(archive)

    def test_save_keeps_only_posted_metrics_and_provenance(self):
        self.row["headSha"] = self.pr["head"]["sha"]
        self.row["secret"] = "not-for-artifact"
        self.review["commit_id"] = self.row["headSha"]
        (self.job / "post.log").write_text(ENGINE_POST_LOG)
        (self.job / "data/metrics.jsonl").write_text(json.dumps(self.row) + "\n")
        self.save()
        saved = runtime.read(self.job / "baseline/baseline.json")
        self.assertNotIn("secret", saved["row"])
        self.assertEqual(99, saved["review"])

    def test_save_finds_review_from_real_engine_output(self):
        self.row["headSha"] = self.pr["head"]["sha"]
        self.review["commit_id"] = self.row["headSha"]
        older = dict(self.review, id=50)
        human = dict(self.review, id=120, user={"login": "someone-else"})
        stale = dict(self.review, id=110, commit_id="f" * 40)
        self.reviews = [older, self.review, stale, human]
        (self.job / "post.log").write_text(ENGINE_POST_LOG)
        (self.job / "data/metrics.jsonl").write_text(json.dumps(self.row) + "\n")
        self.save()
        self.assertEqual(99, runtime.read(self.job / "baseline/baseline.json")["review"])

    def test_save_refuses_when_no_own_review_matches(self):
        self.row["headSha"] = self.pr["head"]["sha"]
        self.reviews = [dict(self.review, user={"login": "someone-else"}, commit_id=self.row["headSha"])]
        (self.job / "post.log").write_text(ENGINE_POST_LOG)
        (self.job / "data/metrics.jsonl").write_text(json.dumps(self.row) + "\n")
        with self.assertRaisesRegex(ValueError, "published review"):
            self.save()

    def test_save_refuses_unposted_metrics(self):
        self.row["posted"] = False
        (self.job / "post.log").write_text(ENGINE_POST_LOG)
        (self.job / "data/metrics.jsonl").write_text(json.dumps(self.row) + "\n")
        with self.assertRaises(ValueError):
            runtime.save_baseline(self.job)


if __name__ == "__main__":
    unittest.main()
