"""Offline tests for version resolution, the verdict, the findings count and the human review status."""
import importlib.util
import io
import json
import re
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location("runtime", Path(__file__).resolve().parents[1] / "runtime.py")
runtime = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(runtime)


def finding(file, line, title, severity, **extra):
    return {"file": file, "line": line, "title": title, "severity": severity, "description": "d", "evidence": "e", **extra}


class RuntimeTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.job = Path(self.temp.name) / "tribunal"
        self.job.mkdir(parents=True)
        self.pr = {"number": 12, "base": {"ref": "main", "sha": "b" * 40}, "head": {"sha": "a" * 40, "ref": "feature/widgets"}}
        self.env = patch.dict(os.environ, {"RUNNER_TEMP": self.temp.name, "GITHUB_REPOSITORY": "acme/web-app", "GITHUB_RUN_ID": "8"}, clear=True)
        self.env.start()
        self.addCleanup(self.env.stop)
        self.event = patch.object(runtime, "event", return_value=self.pr)
        self.event.start()
        self.addCleanup(self.event.stop)

    def run_json(self, **fields):
        run = {"engine": "plain-parts", "repo": "acme/web-app", "pr": "12", "headSha": "a" * 40, "verdict": "COMMENT",
               "report": "r", "findings": [], "rereview": None, "failedParts": []}
        run.update(fields)
        runtime.write(self.job / "run.json", run)
        return run

    def test_latest_ignores_other_tools_legacy_and_prereleases(self):
        refs = [{"ref": "refs/tags/" + x} for x in ("tribunal/v116", "tribunal/v115.13.0", "tribunal/v116.0.0", "tribunal/v116.10.0", "tribunal/v117.0.0-rc.1", "tribunal-rust-v999.0.0", "other/v999.0.0")]
        self.assertEqual("116.10.0", runtime.select_latest(refs))

    def test_latest_requires_supported_freeze(self):
        with self.assertRaises(ValueError):
            runtime.select_latest([{"ref": "refs/tags/tribunal/v114.0.0"}])

    def test_a_115_version_points_to_the_last_115_action(self):
        for version in ("115.13.0", "115.2.0"):
            with self.subTest(version=version), self.assertRaisesRegex(ValueError, r"tribunal-version " + re.escape(version) + r" is not supported: this action runs Tribunal 116\.0\.0 or later\. To keep Tribunal 115\.x, use tribunal-action-v1\.5\.7"):
                runtime.semver(version)
        self.assertEqual((116, 0, 0), runtime.semver("116.0.0"))

    def test_exact_version_cannot_be_shell_argument(self):
        for version in ("116.0.0;echo x", "../main", "116.0.0-rc.1", "v116.0.0", "116.00.0"):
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
        with patch.dict(os.environ, {"INPUT_TRIBUNAL_VERSION": "latest"}), patch.object(runtime, "pages", return_value=[{"ref": "refs/tags/tribunal/v116.3.0"}]), patch.object(runtime, "api_json", return_value={"object": {"type": "commit", "sha": "e" * 40}}), patch.object(runtime, "api", return_value=b"archive"), patch.object(runtime, "unpack_plugin"), patch.object(runtime, "read", return_value={"version": "116.0.0"}):
            with self.assertRaisesRegex(ValueError, "requested plugin version"):
                runtime.resolve(self.job, Path(__file__).resolve().parents[1])

    def plugin_archive(self, version="116.3.0"):
        files = {
            "plugins/tribunal/.claude-plugin/plugin.json": json.dumps({"version": version}),
            "plugins/tribunal/rust/release.json": json.dumps({"tag": "tribunal-rust-v" + version}),
            "plugins/tribunal/agents/lens.md": "Lens from selected commit",
            "plugins/tribunal/methodology/review.md": "Methodology from selected commit",
            "plugins/homosapiens/skills/homosapiens/SKILL.md": "Outside the tribunal plugin",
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
        for requested in ("116.3.0", "latest"):
            with self.subTest(requested=requested):
                action = Path(self.temp.name) / "no-git/actions/tribunal"
                archive = self.plugin_archive()
                with patch.dict(os.environ, {"INPUT_TRIBUNAL_VERSION": requested, "ACTION_REF": "tribunal-action-v1"}), patch.object(runtime, "pages", return_value=[{"ref": "refs/tags/tribunal/v116.3.0"}]), patch.object(runtime, "api_json", return_value={"sha": "e" * 40, "object": {"type": "commit", "sha": "e" * 40}}), patch.object(runtime, "api", return_value=archive) as api:
                    runtime.resolve(self.job, action)
                api.assert_called_once_with("repos/xmartlabs/agent-skills/tarball/" + "e" * 40, binary=True)
                selection = runtime.read(self.job / "selection.json")
                self.assertEqual("116.3.0", selection["version"])
                self.assertEqual("e" * 40, selection["commit"])
                self.assertEqual("tribunal-rust-v116.3.0", selection["binary"])
                self.assertIn("selected commit", (Path(selection["plugin"]) / "agents/lens.md").read_text())
                self.assertNotIn("homosapiens", selection)
                self.assertFalse((self.job / "source/plugins/homosapiens").exists())

    def bundled_checkout(self, root):
        for name, body in {
            "plugins/tribunal/.claude-plugin/plugin.json": json.dumps({"version": "116.0.0"}),
            "plugins/tribunal/rust/release.json": json.dumps({"tag": "tribunal-rust-v116.0.0"}),
            "plugins/tribunal/agents/lens.md": "Local lens",
            "plugins/tribunal/methodology/review.md": "Local methodology",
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
                self.assertEqual("tribunal-rust-v116.0.0", selection["binary"])
                self.assertEqual(str(action.parent.parent / "plugins/tribunal"), selection["plugin"])

    def test_missing_freeze_never_falls_back_to_bundled(self):
        with patch.dict(os.environ, {"INPUT_TRIBUNAL_VERSION": "116.3.0"}), patch.object(runtime, "api_json", side_effect=ValueError("missing freeze")), self.assertRaisesRegex(ValueError, "missing freeze"):
            runtime.resolve(self.job, Path(__file__).resolve().parents[1])

    def test_structured_arguments_keep_values_separate(self):
        with patch.dict(os.environ, {"INPUT_MODEL": "claude-model", "INPUT_EFFORT": "high", "INPUT_CONCURRENCY": "2", "INPUT_BOT_COMMENTS": "true", "INPUT_CODEX": "true", "INPUT_LENS_SAMPLES": "2"}):
            self.assertEqual(["--model", "claude-model", "--effort", "high", "--concurrency", "2"], runtime.review_args())
        self.assertEqual([], runtime.review_args())

    def test_validate_rejects_bad_settings(self):
        for name, value in (("INPUT_VERDICT", "approve"), ("INPUT_FINDINGS_CHECK", "on"), ("INPUT_EFFORT", "extreme"),
                            ("INPUT_CONCURRENCY", "0"), ("INPUT_CONCURRENCY", "two"), ("INPUT_MODEL", "--post"),
                            ("INPUT_TRIBUNAL_VERSION", "114.0.0")):
            with self.subTest(name=name, value=value), patch.dict(os.environ, {name: value}), self.assertRaises(ValueError):
                runtime.validate()
        with patch.dict(os.environ, {"INPUT_VERDICT": "no-approve", "INPUT_FINDINGS_CHECK": "enforce", "INPUT_CONCURRENCY": "4", "INPUT_MODEL": "claude-model"}):
            runtime.validate()

    def test_needs_human_label_must_differ_from_label(self):
        with patch.dict(os.environ, {"INPUT_NEEDS_HUMAN_LABEL": "tribunal"}), self.assertRaises(ValueError):
            runtime.validate()
        with patch.dict(os.environ, {"INPUT_LABEL": "review", "INPUT_NEEDS_HUMAN_LABEL": "review"}), self.assertRaises(ValueError):
            runtime.validate()
        with patch.dict(os.environ, {"INPUT_NEEDS_HUMAN_LABEL": "needs human"}):
            runtime.validate()

    def test_needs_human_reads_the_run(self):
        self.assertIsNone(runtime.needs_human(self.job))
        self.run_json()
        self.assertIsNone(runtime.needs_human(self.job))
        self.run_json(needsHuman={"raised": True, "reasons": [{"signal": "prior-unverified", "detail": "1 finding(s) of the previous review could not be verified"}]})
        self.assertTrue(runtime.needs_human(self.job))
        self.assertEqual(["- 1 finding(s) of the previous review could not be verified"], runtime.needs_human_reasons(self.job))
        self.run_json(needsHuman={"raised": False, "reasons": []})
        self.assertIs(False, runtime.needs_human(self.job))
        self.run_json(needsHuman={"raised": "yes"})
        self.assertIsNone(runtime.needs_human(self.job))

    def test_unexpected_errors_print_one_line(self):
        script = Path(__file__).resolve().parents[1] / "runtime.py"
        (self.job / "run.json").write_text("[]")  # .get on a list: an AttributeError, not a ValueError
        env = dict(os.environ, RUNNER_TEMP=self.temp.name)
        result = subprocess.run([sys.executable, str(script), "check-head"], env=env, capture_output=True, text=True)
        self.assertEqual(1, result.returncode)
        self.assertNotIn("Traceback", result.stderr)
        self.assertEqual(1, len(result.stderr.strip().splitlines()))

    def test_verdict_mapping(self):
        cases = (
            ("comment", "REQUEST_CHANGES", "comment"),
            ("comment", "COMMENT", "comment"),
            ("suggested", "REQUEST_CHANGES", None),
            ("suggested", "COMMENT", None),
            ("no-approve", "REQUEST_CHANGES", "request-changes"),
            ("no-approve", "COMMENT", "comment"),
            ("no-approve", "REQUEST CHANGES", "comment"),
        )
        for mode, verdict, expected in cases:
            with self.subTest(mode=mode, verdict=verdict):
                (self.job / "verdict").write_text(mode + "\n")
                self.run_json(verdict=verdict)
                self.assertEqual(expected, runtime.post_state(self.job))

    def test_finding_tier_follows_severity(self):
        self.assertEqual("blocking", runtime.finding_tier(finding("a", 1, "t", "critical")))
        self.assertEqual("should-fix", runtime.finding_tier(finding("a", 1, "t", "important")))
        self.assertIsNone(runtime.finding_tier(finding("a", 1, "t", "nit")))
        self.assertIsNone(runtime.finding_tier(finding("a", 1, "t", "blocking")))
        self.assertIsNone(runtime.finding_tier("critical"))
        self.assertEqual("blocking", runtime.finding_tier(finding("a", 1, "t", "critical", preExistingCode=True)))

    def test_open_findings_count_this_run_and_earlier_still_open(self):
        run = self.run_json(
            findings=[finding("src/a.ts", 3, "Skips the last item", "critical"), finding("src/b.ts", 9, "Retries", "important"),
                      finding("src/c.ts", 1, "Naming", "nit")],
            rereview={"priorSha": "d" * 40, "items": [
                {**finding("src/d.ts", 4, "Leaks the handle", "critical"), "status": "still-open"},
                {**finding("src/e.ts", 5, "Unchecked error", "important"), "status": "still-open"},
                {**finding("src/a.ts", 3, "Skips the last item", "critical"), "status": "still-open", "note": "raised again by this run"},
                {**finding("src/f.ts", 6, "Fixed one", "critical"), "status": "fixed"},
                {**finding("src/g.ts", 7, "Moot one", "critical"), "status": "moot"},
                {**finding("src/h.ts", 8, "Old nit", "nit"), "status": "still-open"},
            ]})
        found = runtime.open_findings(run)
        self.assertEqual([("blocking", "src/a.ts", "this review"), ("should-fix", "src/b.ts", "this review"),
                          ("blocking", "src/d.ts", "earlier review, still open"), ("should-fix", "src/e.ts", "earlier review, still open")],
                         [(f["tier"], f["file"], f["source"]) for f in found])

    def test_open_findings_without_rereview(self):
        for rereview in (None, {}, {"priorSha": "d" * 40, "items": None}):
            with self.subTest(rereview=rereview):
                run = self.run_json(findings=[finding("src/a.ts", 3, "t", "important")], rereview=rereview)
                self.assertEqual(["should-fix"], [f["tier"] for f in runtime.open_findings(run)])

    def check(self, mode):
        with patch.dict(os.environ, {"INPUT_FINDINGS_CHECK": mode}):
            return runtime.findings_check(self.job)

    def test_findings_check_counts_and_concludes_by_mode(self):
        self.run_json(findings=[finding("src/a.ts", 3, "Skips | the\nlast item", "critical"), finding("src/b.ts", None, "Retries", "important")],
                      rereview={"priorSha": "d" * 40, "items": [{**finding("src/d.ts", 4, "Leaks", "critical"), "status": "still-open"}]})
        status, table, blocking, should_fix = self.check("inform")
        self.assertEqual((2, 1), (blocking, should_fix))
        self.assertEqual(("success", "2 blocking, 1 should fix open (not enforced)"), (status["state"], status["description"]))
        self.assertIn("| Blocking | `src/a.ts:3` | Skips \\| the last item | this review |", table)
        self.assertIn("| Should fix | `src/b.ts` | Retries | this review |", table)
        self.assertIn("| Blocking | `src/d.ts:4` | Leaks | earlier review, still open |", table)
        status, _, _, _ = self.check("enforce")
        self.assertEqual(("failure", "2 blocking, 1 should fix open"), (status["state"], status["description"]))

    def test_findings_check_important_never_fails_enforce(self):
        self.run_json(findings=[finding("src/b.ts", 9, "Retries", "important")],
                      rereview={"priorSha": "d" * 40, "items": [{**finding("src/e.ts", 5, "Unchecked", "important"), "status": "still-open"}]})
        status, _, blocking, should_fix = self.check("enforce")
        self.assertEqual((0, 2), (blocking, should_fix))
        self.assertEqual("success", status["state"])
        self.assertEqual("0 blocking, 2 should fix open (should fix does not block)", status["description"])

    def test_findings_check_clean_review(self):
        self.run_json(findings=[finding("src/c.ts", 1, "Naming", "nit")])
        status, table, blocking, should_fix = self.check("enforce")
        self.assertEqual((0, 0, "success"), (blocking, should_fix, status["state"]))
        self.assertEqual("No blocking or should-fix findings open", status["description"])
        self.assertIn("Nothing open.", table)

    def test_findings_check_without_findings_is_never_green(self):
        self.run_json(findings=None)
        status, table, blocking, should_fix = self.check("inform")
        self.assertEqual(("error", None, None), (status["state"], blocking, should_fix))
        self.assertIn("not a clean review", table)

    def test_status_description_fits_github_limit(self):
        self.run_json(findings=[finding("src/a.ts", n, "t", "critical") for n in range(10 ** 3)])
        status, _, _, _ = self.check("inform")
        self.assertLessEqual(len(status["description"]), 140)

    def test_findings_check_refuses_another_head(self):
        self.run_json(headSha="c" * 40)
        with self.assertRaisesRegex(ValueError, "reviewed HEAD differs"):
            self.check("inform")

    def human_run(self, needs_human, head="a" * 40, reviews=()):
        """A run.json with `needs_human` as its needsHuman; every review author has write access."""
        self.run_json(headSha=head, needsHuman=needs_human)
        for name, value in (("pr_reviews", list(reviews)), ("own_logins", ["github-actions[bot]"])):
            stub = patch.object(runtime, name, return_value=value)
            stub.start()
            self.addCleanup(stub.stop)
        stub = patch.object(runtime, "call", return_value="write\n")
        stub.start()
        self.addCleanup(stub.stop)

    @staticmethod
    def raised(*signals):
        return {"raised": True, "reasons": [{"signal": s, "detail": "x"} for s in signals]}

    @staticmethod
    def approval(login="dev", state="APPROVED", commit="a" * 40, user_type="User"):
        return {"user": {"login": login, "type": user_type}, "state": state, "commit_id": commit}

    def test_human_review_status_pending_when_raised(self):
        self.human_run(self.raised("risk-path-touched", "prior-unverified"))
        with patch.dict(os.environ, {"GITHUB_SERVER_URL": "https://github.com"}):
            status = runtime.human_review_status(self.job)
        self.assertEqual({"context": "Tribunal human review", "target_url": "https://github.com/acme/web-app/actions/runs/8", "state": "pending",
                          "description": "A person should review: risk-path-touched, prior-unverified (#12)"}, status)

    def test_human_review_status_success_when_quiet(self):
        self.human_run({"raised": False, "reasons": []})
        status = runtime.human_review_status(self.job)
        self.assertEqual(("success", "No reason for a human review (#12)"), (status["state"], status["description"]))

    def test_human_review_status_without_risk_paths_is_success(self):
        self.human_run(None)
        status = runtime.human_review_status(self.job)
        self.assertEqual(("success", "No riskPaths in the profile; no human review asked (#12)"), (status["state"], status["description"]))
        self.run_json()
        self.assertNotIn("needsHuman", runtime.read(self.job / "run.json"))
        self.assertEqual("success", runtime.human_review_status(self.job)["state"])
        runtime.pr_reviews.assert_not_called()

    def test_human_review_status_refuses_a_malformed_flag(self):
        for flag in ({"raised": "yes"}, {"reasons": []}, True, []):
            with self.subTest(flag=flag):
                self.human_run(flag)
                with self.assertRaisesRegex(ValueError, "malformed"):
                    runtime.human_review_status(self.job)

    def test_human_review_status_needs_a_run(self):
        with self.assertRaisesRegex(ValueError, "no review ran"):
            runtime.human_review_status(self.job)

    def test_human_review_status_refuses_a_moved_head(self):
        self.human_run(self.raised("risk-path-touched"), head="e" * 40)
        with self.assertRaisesRegex(ValueError, "reviewed HEAD differs"):
            runtime.human_review_status(self.job)
        self.human_run(None, head="e" * 40)
        with self.assertRaisesRegex(ValueError, "reviewed HEAD differs"):
            runtime.human_review_status(self.job)

    def test_human_review_status_description_fits_github_limit(self):
        self.human_run(self.raised(*["s" * 30] * 8))
        description = runtime.human_review_status(self.job)["description"]
        self.assertEqual(140, len(description))
        self.assertTrue(description.endswith("s (#12)"), description)

    def test_human_review_status_counts_an_earlier_approval(self):
        self.human_run(self.raised("risk-path-touched"), reviews=[self.approval()])
        status = runtime.human_review_status(self.job)
        self.assertEqual(("success", "Cleared by @dev's approval (#12)"), (status["state"], status["description"]))
        runtime.call.assert_called_once_with("gh", "api", "repos/acme/web-app/collaborators/dev/permission", "--jq", ".permission")

    def test_human_review_status_ignores_approvals_that_cannot_clear(self):
        for reviews in ([self.approval(commit="e" * 40)], [self.approval(user_type="Bot")],
                        [self.approval(login="github-actions[bot]")], [self.approval(state="COMMENTED")],
                        [self.approval(), self.approval(state="CHANGES_REQUESTED")]):
            with self.subTest(reviews=reviews):
                self.human_run(self.raised("risk-path-touched"), reviews=reviews)
                self.assertEqual("pending", runtime.human_review_status(self.job)["state"])

    def test_human_review_status_ignores_an_approval_below_write(self):
        for permission in ("read\n", "triage\n", "none\n", ""):
            with self.subTest(permission=permission):
                self.human_run(self.raised("risk-path-touched"), reviews=[self.approval()])
                runtime.call.return_value = permission
                self.assertEqual("pending", runtime.human_review_status(self.job)["state"])

    def test_approval_refusal_requires_write_access(self):
        with patch.object(runtime, "call", return_value="write\n"):
            self.assertIsNone(runtime.approval_refusal("acme/web-app", self.approval(), "a" * 40, ["github-actions[bot]"]))
        for permission in ("read\n", "triage\n", "none\n"):
            with self.subTest(permission=permission), patch.object(runtime, "call", return_value=permission):
                self.assertIn("not write", runtime.approval_refusal("acme/web-app", self.approval(), "a" * 40, ["github-actions[bot]"]))
        with patch.object(runtime, "call", side_effect=ValueError("gh request failed (exit 1)")):
            self.assertIn("could not read", runtime.approval_refusal("acme/web-app", self.approval(), "a" * 40, ["github-actions[bot]"]))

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

    @staticmethod
    def human_status(state, description, context="Tribunal human review"):
        return {"context": context, "state": state, "description": description}

    def test_carry_takes_the_newest_earlier_status(self):
        history = [
            ("c" * 40, [self.human_status("success", "x (#12)", context="Tribunal findings")]),
            ("d" * 40, [self.human_status("pending", "A person should review: risk-path-touched (#12)"), self.human_status("success", "No reason for a human review (#12)")]),
            ("e" * 40, [self.human_status("success", "No reason for a human review (#12)")]),
        ]
        self.assertEqual({"state": "pending", "description": "Carried from ddddddd: A person should review: risk-path-touched (#12)"}, runtime.carried_human_review(history, 12))

    def test_carry_without_history_is_success(self):
        self.assertEqual({"state": "success", "description": "Not reviewed by Tribunal (#12)"}, runtime.carried_human_review([], 12))
        only_other = [("c" * 40, [self.human_status("failure", "2 blocking (#12)", context="Tribunal findings")])]
        self.assertEqual({"state": "success", "description": "Not reviewed by Tribunal (#12)"}, runtime.carried_human_review(only_other, 12))

    def test_carry_cleared_status_carries_success(self):
        cleared = [("d" * 40, [self.human_status("success", "Cleared by dev's approval (#12)"), self.human_status("pending", "A person should review: risk-path-touched (#12)")])]
        self.assertEqual({"state": "success", "description": "Carried from ddddddd: Cleared by dev's approval (#12)"}, runtime.carried_human_review(cleared, 12))

    def test_carry_reviewed_commit_without_status_is_pending(self):
        history = [("b" * 40, []), ("d" * 40, [], True), ("e" * 40, [self.human_status("success", "No reason for a human review (#12)")])]
        self.assertEqual({"state": "pending", "description": "Reviewed at ddddddd; human review status not posted yet (#12)"}, runtime.carried_human_review(history, 12))

    def test_carry_order_follows_the_candidates(self):
        history = [("b" * 40, [self.human_status("pending", "A person should review: risk-path-touched (#12)")]), ("d" * 40, [self.human_status("success", "x (#12)")], True)]
        self.assertEqual("Carried from bbbbbbb: A person should review: risk-path-touched (#12)", runtime.carried_human_review(history, 12)["description"])

    def test_carry_keeps_the_first_origin_and_fits_github_limit(self):
        carried = [("d" * 40, [self.human_status("pending", "Carried from ccccccc: A person should review: risk-path-touched (#12)")])]
        self.assertEqual("Carried from ccccccc: A person should review: risk-path-touched (#12)", runtime.carried_human_review(carried, 12)["description"])
        long = [("d" * 40, [self.human_status("pending", "s" * 200 + " (#12)")])]
        description = runtime.carried_human_review(long, 12)["description"]
        self.assertEqual(140, len(description))
        self.assertTrue(description.endswith("s (#12)"), description)

    def test_carry_never_takes_another_pull_requests_status(self):
        for foreign in ("No reason for a human review (#7)", "Not reviewed by Tribunal (#7)", "Not reviewed by Tribunal",
                        "Cleared by @dev's approval (#123)", "Carried from ccccccc: No reason for a human review (#7)",
                        "No riskPaths in the profile; no human review asked (#7)"):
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

    def test_latest_own_review_commit_reads_both_footers(self):
        reviews = [{"user": {"login": "github-actions[bot]"}, "body": "Old\n<sub>tribunal v115.2.0</sub>", "commit_id": "c" * 40},
                   {"user": {"login": "dev"}, "body": "<sub>tribunal 0.9.0</sub>", "commit_id": "e" * 40},
                   {"user": {"login": "github-actions[bot]"}, "body": "New\n<sub>tribunal 0.9.0 (plain-parts)</sub>", "commit_id": "d" * 40},
                   {"user": {"login": "github-actions[bot]"}, "body": "No footer", "commit_id": "f" * 40}]
        with patch.object(runtime, "pr_reviews", return_value=reviews), patch.object(runtime, "own_logins", return_value=["github-actions[bot]"]):
            self.assertEqual("d" * 40, runtime.latest_own_review_commit("acme/web-app", 12))

    def test_human_review_modes_are_validated(self):
        for name, value in (("INPUT_HUMAN_REVIEW_CHECK", "maybe"), ("INPUT_HUMAN_REVIEW_CHECK", "true"), ("INPUT_HUMAN_REVIEW_ON_SKIP", "fail")):
            with self.subTest(name=name, value=value), patch.dict(os.environ, {name: value}), self.assertRaises(ValueError):
                runtime.validate()
        with patch.dict(os.environ, {"INPUT_HUMAN_REVIEW_CHECK": "on", "INPUT_HUMAN_REVIEW_ON_SKIP": "pending"}):
            runtime.validate()

    def test_check_head_reads_the_plain_run(self):
        script = Path(__file__).resolve().parents[1] / "runtime.py"
        event = Path(self.temp.name) / "event.json"
        event.write_text(json.dumps({"pull_request": self.pr}))
        env = dict(os.environ, RUNNER_TEMP=self.temp.name, GITHUB_EVENT_PATH=str(event))
        self.run_json()
        ok = subprocess.run([sys.executable, str(script), "check-head"], env=env, capture_output=True, text=True)
        self.assertEqual(0, ok.returncode, ok.stderr)
        self.run_json(headSha="c" * 40)
        moved = subprocess.run([sys.executable, str(script), "check-head"], env=env, capture_output=True, text=True)
        self.assertEqual(1, moved.returncode)
        self.assertIn("refusing to publish", moved.stderr)


if __name__ == "__main__":
    unittest.main()
