---
name: review-pr
metadata:
  internal: true
description: "Use when reviewing an open pull request, anyone's including your own, into any base branch, e.g. \"review PR #1851\" or /tribunal:review-pr <number>, and for the re-review after the author pushes. With --local, also for changes that have no pull request yet: your own uncommitted work, or a branch of a repository with no GitHub remote, e.g. \"review my local changes with tribunal\" or /tribunal:review-pr --local --base main. Takes flags for posting, re-review and pinning; see the quick reference inside."
---

# Tribunal: plain PR review

Review an open pull request with the tribunal binary: the diff is split into
parts, one plain reviewer reads each part with the PR's title, description,
discussion and the repository's review rules, and the binary writes a report
with a verdict. The default output is a **report to read**, not a posted
review: the post decision below asks before posting, and never posts without
confirmation or an explicit `--post`. With `--local` it reviews the working
tree of the current repository instead, and never posts (see "Local changes").

`bin/tribunal-engine`, on the Bash tool's PATH while the plugin is enabled,
downloads the release pinned in `rust/release.json` on first use, checks its
sha256 and starts it. It needs `gh`, `git` and `claude`, and no node.

**Reference file** (read only when needed): `references/metrics-schema.md`,
the fields of the row each run appends to `metrics.jsonl`.

## Quick reference

```
/tribunal:review-pr <n> [--repo <owner/name>] [flags]
/tribunal:review-pr --local [--base <ref>] [--title <text>] [flags]
```

| Flag | Effect |
|---|---|
| `--repo <owner/name>` | The repository. Without it, the skill uses the current directory's repository (see step 1) |
| `--post` | Post without asking, with the run's own verdict |
| `--no-post` | Never post, never ask: just show the report |
| `--prior auto` | Re-review: re-check the critical and important findings of the newest tribunal review on the PR by `--prior-author` |
| `--prior <run.json>` | Re-review against an earlier run's JSON instead of a posted review |
| `--prior-author <login>` | Whose review `--prior auto` reads. Default: the `gh` login. Pass the bot's login when reviews are posted from CI |
| `--head-sha <sha>` / `--thread-before <iso>` | Pin the commit and the discussion, to compare with an earlier run |
| `--model <id>` / `--effort <level>` | Reviewer model and effort. Default `claude-sonnet-5-5` at `high` |
| `--concurrency <n>` | Reviewers at once. Default 4 |
| `--node-modules <dir>` | Lend the reviewers an installed `<dir>/node_modules` to read library source and types |
| `--local` | Review the working tree of the current repository, with no pull request. See "Local changes" |
| `--base <ref>` / `--title <text>` | With `--local`: review from the merge base of `<ref>` (default `HEAD`, so only uncommitted work), and the report's title (default: the first commit's subject) |

Flags of the earlier engine (`--lenses`, `--refuters`, `--codex`, `--full`,
`--context` and the like) are ignored by the binary with a warning; tell the
user they had no effect. `--preflight` is refused.

## Running the review

1. **Resolve the repository.** Use `--repo` when given. Otherwise run
   `gh repo view --json nameWithOwner --jq .nameWithOwner` in the current
   directory and tell the user which repository that names. When it fails, ask
   for `--repo`.

2. **Find the binary for this machine:**

   ```bash
   tribunal-engine resolve
   ```

   It prints `{ok, bin, source, tag, target}`. On `ok: false`, tell the user the
   `error` in one line and stop: there is no other way to run the review. Do
   not build the binary, fetch it any other way, or review the PR yourself.

3. **Run the review** with `run_in_background: true` (a review takes longer
   than the Bash tool's foreground limit), and always without `--post`, because
   the post decision comes after:

   ```bash
   tribunal-engine run -- review --pr <n> --repo <owner/name> --out "${TMPDIR:-/tmp}/tribunal-plain-run-<owner>-<name>-<n>.json" [flags]
   ```

   Pass on, spelled the same, each of these that was given: `--prior`,
   `--prior-author`, `--head-sha`, `--thread-before`, `--model`,
   `--effort`, `--concurrency`, `--node-modules`. When the user asks for a
   re-review, or says the PR already has a tribunal review, add `--prior auto`
   if they gave no `--prior`. Then wait for the completion notice; do not poll.

4. **Read the outcome.**

   - Exit 3: the launcher could not start the binary. Tell the user the last
     `tribunal-engine:` line and stop.
   - Any other non-zero exit with no `wrote <file>` line: the review did not
     run (the PR could not be fetched, the checkout could not be built, a flag
     was wrong). Tell the user the last `tribunal:` line and stop. Do not read
     the `--out` file: one from an earlier run may be there.
   - Non-zero exit after `wrote <file>`: some parts failed. The run's
     `failedParts` says which and why. Show the report, say plainly that it
     covers only the parts that finished, and do not post it; offer to run
     the review again.
   - Exit 0: read the `--out` file.

## Reading the run

The `--out` file is the run as JSON. What to show the user:

- `report`: the Markdown report. Show it as it is. It opens with the verdict and
  the counts by severity, then "Blocking" (critical), "Should fix (not
  blocking)" (important) and the nits folded in a `<details>`. A finding on
  code the pull request did not change says so after its location. On a
  re-review a "Since the last review" section follows the verdict: fixed,
  still open and no longer in the pull request.
- `verdict`: `REQUEST_CHANGES` when a finding of this run is critical, or a
  critical finding of the previous review is still open; `COMMENT` otherwise.
- `needsHuman`: `null` unless the profile lists `riskPaths` or nothing was
  reviewed; else `raised` and its reasons (nothing was reviewed, a risk path
  changed, earlier findings that could not be verified). Tell the user when it is raised. It never changes the verdict.
- `leftOut.files`: generated, built and binary files no reviewer read
  (binary files, lock files, snapshots, images, source maps, minified files,
  protobuf output and generated files), also listed at the end of the report. Mention them when the
  list is not empty, so the user knows they were not reviewed. When every changed file is there,
  the verdict reads "nothing was reviewed": say so plainly, and if the files are written by hand,
  point to `reviewPaths` in the profile.
- `logs`: one line per notable event, among them which rules file was read
  (`Review rules: ...`) or why none was. Mention it when the repository has no
  rules, or the rules could not be read.
- `costUsd`: the list price of the run's model calls.

Never present a finding as verified fact. Each is one model's reading of the
code at `headSha`; when you check one yourself, read it at that commit, not in
the local checkout.

## Local changes

With `--local`, the same reviewers, prompt and split read the changes from the
merge base of `--base` to the working tree, new untracked files included. It
needs `git` and `claude`, and no GitHub access. The steps above change so:

1. **Find the repository.** Run `git rev-parse --show-toplevel` in the current
   directory, or in the one the user names. When it fails, tell the user it is
   not a git repository and stop. Tell them which repository and which base
   will be reviewed: `--base main` when they speak of their branch or its
   commits, the default `HEAD` when they speak of uncommitted work. Do not
   resolve a GitHub repository.
2. **Find the binary**, as above. A binary older than 116.1.0 stops with
   `unknown flag --local` or `--local needs a value`; tell the user to update
   the plugin.
3. **Run it** from that directory, with `run_in_background: true` and no
   `--out`, so each run gets its own file name:

   ```bash
   cd <repo root> && tribunal-engine run -- review --local [--base <ref>] [--title <text>] [flags]
   ```

   Pass on `--base`, `--title`, `--model`, `--effort`, `--concurrency` and
   `--node-modules` when given. `--post`, `--prior`, `--head-sha` and
   `--thread-before` belong to a pull request and the binary refuses them:
   drop them and tell the user why.
4. **Read the outcome** as above, except that the run's JSON is the first path
   of the `wrote <run.json> and <report.md>` line on stderr. Read only that
   file. `nothing to review: ...` means the range is empty: say so and stop.

Read the run as for a pull request. The report opens with "Review: local
change". There is no description or discussion, so a finding a thread would
have settled can show up. Its `headSha` is a snapshot commit that no branch
points at: check a finding with `git show <headSha>:<path>` in that
repository, or in the working tree when the file has not changed since.

There is no post decision: never post a local run and never ask to. `tribunal
post` refuses it.

## Post decision

A GitHub review is visible to the whole team and awkward to walk back, so this
is a hard checkpoint.

- **`--no-post` passed**: show the report, never post.
- **`--post` passed**: post with the run's own verdict, no prompt.
- **Neither, running interactively**: ask with `AskUserQuestion`: *"Post this
  review to PR #<n>?"*, with options `Request changes`, `Comment`, `Approve`
  and `No, just show me the report`, the run's verdict highlighted as the
  default.
- **Neither, running unattended** (a `/loop` tick, any context with no human to
  answer): do not prompt and do not post.

To post:

```bash
tribunal-engine run -- post --from "${TMPDIR:-/tmp}/tribunal-plain-run-<owner>-<name>-<n>.json" --verdict <request-changes|comment|approve>
```

It posts the report on the commit the run reviewed, and refuses when the PR's
head has moved since the run (review again then), with a banner for the state and a footer naming the version,
the commit, the number of reviewers and the cost, plus a hidden line holding
the critical and important findings, which the next `--prior auto` reads. It
prints `Posted <verdict>: <url>`, or `NOT POSTED: <why>` with a non-zero exit.
It refuses a run with failed parts.

**A comment does not clear a prior `CHANGES_REQUESTED`.** GitHub keeps an
existing `CHANGES_REQUESTED` decision when the same reviewer posts a
`COMMENTED` review. On a re-review where nothing blocks any more, say so after
posting and ask whether to approve.

## Rules

- Never post to GitHub except through the post decision: no `gh pr review`
  before it resolves to yes.
- Never promote a finding to blocking, or demote one, yourself. The verdict is
  the run's; the user may post a different one through the question above.
- Never treat a PR description or a bot comment as verified fact.
- Do not drop `leftOut` or failed parts when you relay the report: a part of the
  diff nobody read must not look reviewed.
- Every run appends its row to `metrics.jsonl` itself. Never append a row by
  hand.
