"""Offline tests for version resolution, the rules snapshot, the verdict and the findings count."""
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
                self.assertNotIn("homosapiens", selection)
                self.assertFalse((self.job / "source/plugins/homosapiens").exists())

    def bundled_checkout(self, root):
        for name, body in {
            "plugins/tribunal/.claude-plugin/plugin.json": json.dumps({"version": "115.2.0"}),
            "plugins/tribunal/rust/release.json": json.dumps({"tag": "tribunal-rust-v115.2.0"}),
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
                self.assertEqual("tribunal-rust-v115.2.0", selection["binary"])
                self.assertEqual(str(action.parent.parent / "plugins/tribunal"), selection["plugin"])

    def test_missing_freeze_never_falls_back_to_bundled(self):
        with patch.dict(os.environ, {"INPUT_TRIBUNAL_VERSION": "115.3.0"}), patch.object(runtime, "api_json", side_effect=ValueError("missing freeze")), self.assertRaisesRegex(ValueError, "missing freeze"):
            runtime.resolve(self.job, Path(__file__).resolve().parents[1])

    def test_profile_without_rules_and_no_default_file_passes_nothing(self):
        missing = subprocess.CompletedProcess([], 1, stdout=b"", stderr=b"gh: Not Found (HTTP 404)")
        for body in (b"{}", json.dumps({"reviewer": "backend"}).encode()):
            with self.subTest(body=body):
                profile = subprocess.CompletedProcess([], 0, stdout=body, stderr=b"")
                with patch.object(runtime.subprocess, "run", side_effect=[profile, missing, missing, missing]):
                    runtime.profile(self.job)
                self.assertEqual("", (self.job / "profile-args").read_text())

    def test_without_project_rules_the_default_file_is_passed(self):
        missing = subprocess.CompletedProcess([], 1, stdout=b"", stderr=b"gh: Not Found (HTTP 404)")
        rules = subprocess.CompletedProcess([], 0, stdout=b"Never log a token.", stderr=b"")
        with patch.object(runtime.subprocess, "run", side_effect=[missing, missing, missing, rules]) as run:
            runtime.profile(self.job)
        self.assertTrue(run.call_args_list[3].args[0][-1].endswith("contents/.claude/review-rules.md?ref=" + "b" * 40))
        self.assertEqual(b"Never log a token.", (self.job / "review-rules.md").read_bytes())
        self.assertEqual(f"--rules\n{self.job / 'review-rules.md'}\n", (self.job / "profile-args").read_text())

    def test_no_profile_anywhere_means_no_rules(self):
        missing = subprocess.CompletedProcess([], 1, stdout=b"", stderr=b"gh: Not Found (HTTP 404)")
        with patch.dict(os.environ, {"INPUT_REVIEWER": "mobile"}), patch.object(runtime.subprocess, "run", return_value=missing) as run:
            runtime.profile(self.job)
        self.assertEqual(6, run.call_count, "base, default branch and head are tried for the profile and for the default rules file")
        self.assertEqual("", (self.job / "profile-args").read_text())
        self.assertFalse((self.job / "review-rules.md").exists())

    def test_profile_error_other_than_missing_fails(self):
        denied = subprocess.CompletedProcess([], 1, stdout=b"", stderr=b"gh: Forbidden (HTTP 403)")
        with patch.object(runtime.subprocess, "run", return_value=denied), self.assertRaisesRegex(ValueError, "could not load"):
            runtime.profile(self.job)

    def test_missing_project_rules_names_the_file(self):
        profile = subprocess.CompletedProcess([], 0, stdout=json.dumps({"projectRules": ".claude/review-rules.md"}).encode(), stderr=b"")
        missing = subprocess.CompletedProcess([], 1, stdout=b"", stderr=b"gh: Not Found (HTTP 404)")
        with patch.object(runtime.subprocess, "run", side_effect=[profile, missing]), self.assertRaisesRegex(ValueError, r"\.claude/review-rules\.md"):
            runtime.profile(self.job)

    def test_project_rules_must_stay_in_the_repository(self):
        for path in ("/etc/passwd", "../other/rules.md"):
            profile = subprocess.CompletedProcess([], 0, stdout=json.dumps({"projectRules": path}).encode(), stderr=b"")
            with self.subTest(path=path), patch.object(runtime.subprocess, "run", return_value=profile), self.assertRaisesRegex(ValueError, "repository-relative"):
                runtime.profile(self.job)

    def test_rules_are_read_at_the_profiles_ref_and_passed(self):
        profile = subprocess.CompletedProcess([], 0, stdout=json.dumps({"projectRules": ".claude/review-rules.md"}).encode(), stderr=b"")
        rules = subprocess.CompletedProcess([], 0, stdout=b"Use the widget factory.", stderr=b"")
        with patch.object(runtime.subprocess, "run", side_effect=[profile, rules]) as run:
            runtime.profile(self.job)
        self.assertTrue(run.call_args_list[1].args[0][-1].endswith("contents/.claude/review-rules.md?ref=" + "b" * 40))
        self.assertEqual(b"Use the widget factory.", (self.job / "review-rules.md").read_bytes())
        self.assertEqual(f"--rules\n{self.job / 'review-rules.md'}\n", (self.job / "profile-args").read_text())

    def test_empty_configured_rules_are_snapshotted_and_passed(self):
        profile = json.dumps({"projectRules": ".claude/review-rules.md"}).encode()
        response = subprocess.CompletedProcess([], 0, stdout=profile, stderr=b"")
        empty = subprocess.CompletedProcess([], 0, stdout=b"", stderr=b"")
        with patch.object(runtime.subprocess, "run", side_effect=[response, empty]):
            runtime.profile(self.job)
        rules = self.job / "review-rules.md"
        self.assertTrue(rules.is_file(), "even empty rules must be materialized")
        self.assertEqual(b"", rules.read_bytes())
        self.assertIn("--rules\n" + str(rules), (self.job / "profile-args").read_text())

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
