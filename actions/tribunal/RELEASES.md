# Tribunal action releases

One section per action tag: the commit it freezes, the Tribunal plugin and binary it bundles, and
what changed. The README names no exact tag or bundled version; this file is where they live.

## Releasing

For each `tribunal-action-v1.<minor>.<patch>` tag:

1. Merge through a PR; never push a branch directly to `main`.
2. Run the action's tests (`.github/workflows/tribunal-action.yml` runs them on the PR). The
   manifest test fails when an input or output is missing from the README's tables, or when the
   README names an exact action tag.
3. Read the README's examples and defaults against `action.yml`, and fix whatever the release made
   stale. A behavior that depends on the Tribunal version says the minimum version, not the
   bundled one.
4. Turn "Unreleased" below into the new tag's section: the commit, the bundled plugin version and
   binary tag (from `plugins/tribunal/.claude-plugin/plugin.json` and `rust/release.json` at that
   commit), and the changes.
5. With explicit publishing authorization, create the tag at the verified commit and move
   `tribunal-action-v1` to the same commit.
6. Publish a GitHub Release for the exact tag, never for `tribunal-action-v1`:

   ```bash
   tag=tribunal-action-v1.<minor>.<patch>
   gh release create "$tag" --repo xmartlabs/agent-skills --verify-tag --latest=false \
     --title "$tag" \
     --notes "Release notes: https://github.com/xmartlabs/agent-skills/blob/main/actions/tribunal/RELEASES.md"
   gh api "repos/xmartlabs/agent-skills/releases/tags/$tag" --jq .immutable   # must print true
   ```

   The repository has release immutability on, so once the release is published its tag can no
   longer be moved or deleted, and a workflow that pins the exact tag runs the same commit every
   time, as a SHA pin would. A tag with no release stays movable, and so does
   `tribunal-action-v1`, which has to move with each release. `--latest=false` keeps the
   repository's latest release on the Tribunal binaries. If the check prints `false`, delete
   nothing: the tag is still usable, but say in its section below that it is not immutable.

A plugin freeze alone does not move the action's tags: `bundled` is the plugin at the action's
own commit.

## Unreleased

Needs a bundled binary whose `tribunal post` takes `--allow-newer-head` (the first `tribunal-rust`
release after this change). Tag it only with that binary: an older one refuses the flag and posts
nothing.

What changes for a review:

- The review reads the pull request's head when it starts, not the commit the label was added
  on. A push right after adding the label no longer ends the run with "PR head moved before
  review; add the label again".
- A push while the review runs no longer stops the post. The review goes on the commit it read
  and opens with a warning that the newer commits were not reviewed. The findings and human
  review statuses go on that commit too. Such a post never approves, dismisses no earlier change
  request and does not remove the needs-human label.

## v1.8.0 — bundles Tribunal 117.1.0

Tag `tribunal-action-v1.8.0` (and `tribunal-action-v1`) at `d53929a`, published as an immutable
GitHub Release. Bundled Tribunal plugin `117.1.0` with binary `tribunal-rust-v117.1.0`.

What changes for a review:

- `reviewPaths` in `.claude/review-profile.json`, read at the base branch, brings hand-written
  files in folders that look generated (`dist`, `generated`, `__generated__`, `node_modules`)
  back into the review.
- When every changed file is left out as generated, built or binary, the review says "nothing was
  reviewed" instead of "nothing blocks", and asks for a person with the `nothing-reviewed` signal
  whether the profile lists `riskPaths` or not. With `human-review-check: on` the "Tribunal human
  review" status is pending for such a pull request, and `needs-human-label` is added.
- Since Tribunal 117.0.0 the plugin no longer ships the standalone reviewer agents or
  `methodology/`; the action's freeze check no longer requires that folder.

## v1.7.0 — bundles Tribunal 116.0.1

Tag `tribunal-action-v1.7.0` (and `tribunal-action-v1`) at `8d4028b`, published as an immutable
GitHub Release. Bundled Tribunal plugin `116.0.1` with binary `tribunal-rust-v116.0.1`.

New input `fail-on` (`none` by default, so existing workflows behave as before). After the review
is posted, the job fails when the review has findings at the chosen level or above: `blocker`
(critical findings), `should` (blockers or important findings) or `nit` (any finding). It counts
the same findings as `findings-check`, and the failing step lists each one with its file and line.
An unknown level fails before the review starts, so it spends no tokens.

From this tag on, each exact tag is published as an immutable GitHub Release: its tag cannot be
moved or deleted. Earlier tags have no release and are not protected that way.

## v1.6.1 — bundles Tribunal 116.0.1

Tag `tribunal-action-v1.6.1` (and `tribunal-action-v1`) at `2b7da43`. Bundled Tribunal plugin
`116.0.1` with binary `tribunal-rust-v116.0.1`.

The action itself is unchanged. The reviewer now rates a race between concurrent requests or
jobs, or a failure part way through a sequence of writes, as important when it sits on a busy
production path and can leave data inconsistent, lose a session or fail a request. Such findings
used to come out as nits, so expect a few more should-fix findings; nothing new blocks.

## v1.6.0 — bundles Tribunal 116.0.0

Tag `tribunal-action-v1.6.0` (and `tribunal-action-v1`) at `29557ab`. Bundled Tribunal plugin
`116.0.0` with binary `tribunal-rust-v116.0.0`.

Runs Tribunal 116, the per-part reviewer, in place of the lens pipeline. Workflows on
`@tribunal-action-v1` keep working without edits.

- Every input of v1.5.7 is still accepted. Inputs that only the lens pipeline used (`reviewer`,
  `review-mode`, `codex`, `openai-api-key`, `codex-model`, `bot-comments`, `max-panels`,
  `max-agents`, `max-output-tokens`, `prior-verify`, `lens-samples`, `typecheck-dir`,
  `conventions-token`) are gone; GitHub logs a warning for them and the run goes on.
- The review runs `tribunal review --prior auto`, so a later push re-checks the critical and
  important findings of the action's previous review.
- "Tribunal findings": a critical finding blocks and an important one is should-fix, earlier
  findings still open included. `enforce` fails only on blocking findings.
- `needs-human-label`, `human-review-check`, `human-review-on-skip` and the `needs-human` and
  `approval` outputs work as before, on the new `needsHuman`. It is raised only when
  `.claude/review-profile.json` lists `riskPaths`; without them the label is never added and the
  human review status is success.
- The repository's rules file (`projectRules`, `.claude/review-rules.md`) is no longer read, and
  the homosapiens plugin is no longer installed.
- No baseline artifact: the re-review reads the previous review from the pull request.
- `tribunal-version` must be 116.0.0 or later; to keep 115.x, pin `tribunal-action-v1.5.7`.

## v1.5.7 — bundles Tribunal 115.13.0

Tag `tribunal-action-v1.5.7` (and `tribunal-action-v1`) at `cf608a6`. Bundled Tribunal plugin
`115.13.0` with binary `tribunal-rust-v115.13.0`, as in v1.5.6.

- The human review inputs now require Tribunal 115.13.0, the first engine that writes `needsHuman`.
  v1.5.6 checked for 115.9.0, so a run that pinned `tribunal-version` to 115.9.0 through 115.12.0
  and set `needs-human-label` or `human-review-check` passed the check and then failed after the
  review with a misleading error. The bundled engine was not affected.

## v1.5.6 — bundles Tribunal 115.13.0

Tag `tribunal-action-v1.5.6` (and `tribunal-action-v1`) at `6f62a34`. Bundled Tribunal plugin
`115.13.0` with binary `tribunal-rust-v115.13.0`.

The engine adds `dependencySources`: a profile can let the reviewers read the source of the
libraries the repo calls, at the versions its `uv.lock` or requirements file pins. Nothing changes
for a profile without it.

The features below need Tribunal 115.13.0 (this tag checks for 115.9.0 by mistake; v1.5.7
fixes it). With `needs-human-label` or `human-review-check` set, an older engine fails the run.

- New output `needs-human`: `true` when the review says a person should look at the pull request,
  `false` when it does not, empty when no review ran or the engine is older.
- New input `needs-human-label`: a label added while the flag is raised and removed when it is not.
  Needs `pull-requests: write`.
- New input `human-review-check` (`off` default, `on`): a "Tribunal human review" commit status on
  the reviewed commit, pending while the flag is raised. Needs `statuses: write`.
- New input `human-review-on-skip` (`carry` default, `success`, `pending`): the status on a commit
  the action does not review. `carry` copies the previous head's, the latest review's or an earlier
  commit's. Both status inputs are also on the `gate` action, whose job then needs `statuses: write`.
- Every "Tribunal human review" status ends with the pull request's number, such as `(#12)`. A
  status another pull request left on a shared commit is never kept, carried or cleared.
- A `pull_request_review` event with `human-review-check: on` now clears a pending status when a
  non-bot user with write access approves the current head, and sets the new output `approval`.
  The action's own identity cannot clear it, and only a `submitted` event clears. An approval given
  while the review ran still counts. With the check off, review events behave as before.
- With `verdict: suggested`, a raised flag turns an engine approval into a comment.
- README: new section "Ask for a human review".

## v1.5.5 — bundles Tribunal 115.12.0

Tag `tribunal-action-v1.5.5` (and `tribunal-action-v1`) at `3cb0c92`. Bundled Tribunal plugin
`115.12.0` with binary `tribunal-rust-v115.12.0`. The action's own code is unchanged.

- The metrics row names the repository files a lens or a scenario question read outside the pull
  request (`filesReadOutside`). Nothing changes in what is reviewed, in the posted comment or in
  the verdict.

## v1.5.4 — bundles Tribunal 115.11.0

Tag `tribunal-action-v1.5.4` (and `tribunal-action-v1`) at `e23c46f`. Bundled Tribunal plugin
`115.11.0` with binary `tribunal-rust-v115.11.0`. The action's own code is unchanged.

- A full review of a pull request above 1,000 changed lines is cut into 2 to 4 parts by module, and
  the lenses and scenario questions run once per part. The review, the posted comment and the
  metrics row stay one. On such pull requests a review costs about twice as much and puts more
  findings in the report. Pull requests up to 1,000 lines are reviewed as before.

## v1.5.3 — bundles Tribunal 115.10.0

Tag `tribunal-action-v1.5.3` (and `tribunal-action-v1`) at `9b15a47`. Bundled Tribunal plugin
`115.10.0` with binary `tribunal-rust-v115.10.0`. The action's own code is unchanged.

- A scenario-question finding ranked worth 2 or 3 stays in the report when two or three candidates
  were merged into it, and never blocks. Before, it went to "Questions to review", which the posted
  review leaves out, so a review now posts more findings.
- One registry for the languages of the reviewed code. For Python: pytest file names count as tests,
  a refuter's scope widens for a cited `.py` file, the pre-existing rule spares a `def` the pull
  request newly calls, and a `backend` profile with `language: "python"` runs the Python reviewer.
- A review logs the analyses it lacks for a language and records them as `languageSupport`.

## v1.5.2 — bundles Tribunal 115.9.0

Tag `tribunal-action-v1.5.2` (and `tribunal-action-v1`) at `16ff234`. Bundled Tribunal plugin
`115.9.0` with binary `tribunal-rust-v115.9.0`. The action's own code is unchanged.

- Lens prompts tell agents never to search from the filesystem root.
- Before a review tree is removed, the engine kills any process still running inside it (Linux and
  macOS), so a command an agent left behind does not outlive the review.
- Metrics record the finding pairs a proximity veto kept apart.
- The binary adds `tribunal corpus collect` and `tribunal corpus read`; a review does not use them.

## v1.5.1 — bundles Tribunal 115.8.0

Tag `tribunal-action-v1.5.1` (and `tribunal-action-v1`) at `71027f2`. Bundled Tribunal plugin
`115.8.0` with binary `tribunal-rust-v115.8.0`. The action's own code is unchanged.

- A backend profile may set `language`. The backend methodology is one role template filled by
  language modules (TypeScript, Python); a language with no module, such as Go, is reviewed with
  language-neutral wording and a warning. The `backend` and `python` reviewers read the same
  methodology as before.
- A profile may set `lensLineBudget` to cap the lens count by changed lines. The cap never drops a
  focus a risk path forced, nor the correctness lens.
- "Findings by area" lists areas with no findings on one line instead of one heading each.

## v1.5.0 — bundles Tribunal 115.7.0

Tag `tribunal-action-v1.5.0` (and `tribunal-action-v1`) at `e8caa57`. Bundled Tribunal plugin
`115.7.0` with binary `tribunal-rust-v115.7.0`.

- Docs: `lens-samples: '2'` is documented as an opt-in for large or high-risk PRs, with its
  measured cost and no measured detection gain (see the README's input table). The default
  stays empty.
- New input `typecheck-dir`: a checkout of the reviewed repository with its dependencies installed.
  The action passes it to the engine, so the grounded typecheck runs instead of reporting
  `DEGRADED_WRONG_REPO` on every review. The README's "Optional typecheck" shows the steps.
- The bundled engine adds opt-in cohesion review for PRs that touch several self-contained areas:
  a profile's `lightPaths` keeps non-logic files away from the lenses, `groupBy` groups each
  area's files into one lens group, and the posted review gets a "Findings by area" section with
  one verdict. Repos whose profile sets neither are reviewed as before. It also stops a run whose
  file list comes back empty from a PR with changes, instead of reviewing no files.

## v1.4.7 — bundles Tribunal 115.6.2

Tag `tribunal-action-v1.4.7` (and `tribunal-action-v1`) at `4756c0c`. Bundled Tribunal plugin
`115.6.2` with binary `tribunal-rust-v115.6.2`.

No change to the action itself. The bundled engine leaves "Questions to review" out of the posted
review. Those findings never blocked or counted toward the findings status; they stay in the run's
report and metrics row, and the fidelity gate no longer asks the body for them.

## v1.4.6 — bundles Tribunal 115.6.1

Tag `tribunal-action-v1.4.6` (and `tribunal-action-v1`) at `95dc478`. Bundled Tribunal plugin
`115.6.1` with binary `tribunal-rust-v115.6.1`.

No change to the action itself. The bundled engine changes what a review does:

- A review no longer fails the job when its posted body misses an annotation. The `(found by: ...)`
  annotation is required only for a finding merged from two or more different lenses, a question
  to review can carry it, and a gap the patch rounds cannot close is posted with a note naming it.
- An important finding the ranking rates at the blocking bar asks for changes on its own.
- The ranking rates at most 4 a finding that needs the infrastructure to fail at one moment (the
  database, the network, a queue or a third-party service between two steps), unless the pull
  request makes that failure likely. Such a finding is listed under "Should fix" and does not block.
- The posted body no longer calls a finding low-confidence because of how its line was located,
  and leaves out the panel's numbers (refuteFraction, the kill threshold, vote counts), keeping
  the panel's reasons in words.

## v1.4.5 — bundles Tribunal 115.6.0

Tag `tribunal-action-v1.4.5` (and `tribunal-action-v1`) at `9ab961a`. Bundled Tribunal plugin
`115.6.0` with binary `tribunal-rust-v115.6.0`.

No change to the action itself. The bundled engine changes what a review does:

- On a public repository the engine reads no private sibling repository: it keeps only sibling
  sources confirmed public and tells the agents to read no other repository. This closes, inside
  the engine, the leak path that v1.4.4 closed in the action's artifacts and job summary.
- The metrics row records the effort and its source, the Claude CLI version, the action ref passed
  as `TRIBUNAL_ACTION_REF` since v1.4.4, the anchor repair counts, the files each lens read and the
  text of each question.
- The ranking step scores 4 and 5 by what goes wrong if the pull request merges as it is, the
  verifiedBy anchor repairs run again on findings that skip the panel, a finding on unchanged code
  that the pull request newly calls counts toward the verdict, and the posted body no longer carries
  the banner asking the reader to run the review from a checkout.

## v1.4.4 — bundles Tribunal 115.5.3

Tag `tribunal-action-v1.4.4` (and `tribunal-action-v1`) at `f41ccd0`. Bundled Tribunal plugin
`115.5.3` with binary `tribunal-rust-v115.5.3`.

- On a public repository, or when the event does not say the repository is private, the action
  publishes nothing the review produced beyond the posted review: no artifacts (run record, report,
  logs, transcripts or incremental baseline, whatever `upload-run` and `upload-transcripts` say), no
  report or findings table in the job summary, and no engine output in the job log. The run record
  and report quote code, including code `conventions-token` read from other private repositories.
- `run.sh` passes the action's ref to the engine as `TRIBUNAL_ACTION_REF`, recorded as `actionRef`
  in the metrics row from the next Tribunal release on.

## v1.4.3 — bundles Tribunal 115.5.3

Tag `tribunal-action-v1.4.3` (and `tribunal-action-v1`) at `10d351e`. Bundled Tribunal plugin
`115.5.3` with binary `tribunal-rust-v115.5.3`. No change to the action itself.

- A review is posted when the compose step answers with the body instead of writing it to the
  file. Before, the run ended with "the compose step wrote no body" and posted nothing, although
  the body was in the answer. When the answer carries no body either, the compose step runs once
  more before the post is held.

## v1.4.2 — bundles Tribunal 115.5.2

Tag `tribunal-action-v1.4.2` (and `tribunal-action-v1`) at `98e6230`. Bundled Tribunal plugin
`115.5.2` with binary `tribunal-rust-v115.5.2`. No change to the action itself.

- Questions to review stay out of "Should fix" in the posted review, which now has a section for
  them. Before, the review could list them under Should fix while the findings status counted none.

## v1.4.1 — bundles Tribunal 115.5.1

Tag `tribunal-action-v1.4.1` (and `tribunal-action-v1`) at `9ad475d`. Bundled Tribunal plugin
`115.5.1` with binary `tribunal-rust-v115.5.1`. No change to the action itself.

- The review is posted on the commit it read. Before, a push while the review's body was being
  composed (an "Update branch" merge, for example) filed the review on the new head.
- The posted review leaves out the "Refutation panel: off" and "Clean-verdict sweep: off" lines,
  and the "Verdict suggestion: APPROVE" line when the review is posted as a comment, as
  `verdict: comment` and `verdict: no-approve` do. The run's report keeps them.

## v1.4.0 — a commit status for findings, and a verdict that never approves

Tag `tribunal-action-v1.4.0` (and `tribunal-action-v1`) at `4ee9289`. Bundled Tribunal plugin
`115.5.0` with binary `tribunal-rust-v115.5.0`.

- Add `verdict: no-approve`. The action posts a change request when the engine's verdict is
  REQUEST CHANGES and a comment otherwise, an engine APPROVE included. When a later review no
  longer asks for changes, it dismisses the action's own earlier change requests so a fixed pull
  request is not left blocked. `comment` and `suggested` behave as before.

- `findings-check` now sets a "Tribunal findings" commit status instead of creating a check run.
  GitHub filed the check run, created with the job's token, inside another workflow's group on the
  pull request, so it was easy to miss; a status shows under its own name. The job needs
  `statuses: write` instead of `checks: write`.
- A status has no neutral state. With open findings, `inform` sets success and the description
  says the count is not enforced; `enforce` sets failure. Findings that cannot be counted set
  error in both modes. The table of open findings moves to the job summary, which the status links.
- A workflow that still grants only `checks: write` keeps getting reviews; the summary says the
  status is missing and asks for `statuses: write`.

## v1.3.0 — findings check and a separate token for other repos

Tag `tribunal-action-v1.3.0` (and `tribunal-action-v1`) at `50ea79b`. Bundled Tribunal plugin
`115.5.0` with binary `tribunal-rust-v115.5.0`.

- Add `findings-check` (`off` by default, `inform` or `enforce`). After a posted review, a
  "Tribunal findings" check run on the reviewed commit counts the open blocking and should-fix
  findings, and the `blocking` and `should-fix` outputs carry the counts. On an incremental review,
  the previous review's open findings stay open until a later review finds them fixed. The check
  needs `checks: write`; without it the review still posts and the summary says so. With `off`
  nothing changes and no extra API call is made.
- Add `conventions-token`, a read-only token for the repos a profile's `conventionSources` and
  `crossRepoAnchors` name. `github-token` keeps the reviewed repo and posting, so reviews post as
  `github-actions[bot]` while conventions come from a private repo.
- Model calls do not get the token: docs are written to the job's directory, and each anchor repo is
  shallow-cloned there.
- Backward compatible: without the new inputs, reads, prompts and outputs do not change. With
  `conventions-token`, a run that selects a Tribunal older than `115.4.0` fails during setup.
- The bundled Tribunal changes defaults from `115.4.0` on: the refutation panel runs only with
  `codex`, and a finding blocks only when the ranking rates it worth 5. From `115.5.0` on, a
  finding about code the pull request did not change does not block.
- The README names no exact action tag or bundled version, and points here for both.

## v1.2.0 — CI parity

Tag `tribunal-action-v1.2.0` (and `tribunal-action-v1`) at `7a3bd5b`. Bundled
Tribunal plugin `115.2.0` with binary `tribunal-rust-v115.2.0`.

Backward-compatible defaults: bundled Tribunal, full reviews, Claude-only panels,
frontend fallback, and comment publication. As before, the engine also runs a Gemini
panel when the job environment has `GEMINI_API_KEY`; the action does not pass
`--gemini` or `--no-gemini`.

- Select a bundled, exact, or latest stable Tribunal version with coherent plugin
  assets and checksum-verified binaries.
- Configure models, effort, budgets, bot-comment vetting, and all generic profiles.
- Opt into suggested verdicts, Codex refutation, and verified incremental reviews.
- Preserve a dedicated posted baseline independently of diagnostic uploads.

Released with the checks recorded in [the SDD tasks](docs/ci-parity/tasks.md).
