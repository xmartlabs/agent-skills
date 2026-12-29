# Tribunal

Reviews an open pull request with plain reviewers, one per part of its diff,
and writes a report with a verdict. Each reviewer is a `claude -p` process that
reads the pull request's title, description and discussion and its part of
the diff, and follows whatever code it needs at
the pull request's head commit. A later review re-checks what the earlier one
raised.

Works on any open pull request, including your own, into any base branch.

## How it compares with `/code-review`

Claude Opus read every finding of every reviewer against the code at the reviewed commit, without
knowing who wrote it, and kept the real, important defects; these were grouped into distinct
defects. A reviewer found a defect when any of its findings describes it, at any severity. A
defect the pull request's own text defers or accepts is left out: tribunal reads that text and is
told to skip those, the judge does not see it. Until 2026-12-09 only findings judged important
counted and those defects stayed in, and both choices went against tribunal.

| Pull requests | Defects | Found per run, tribunal | Found per run, `/code-review` (Sonnet) | Difference, 95% interval | Cost of one review, tribunal / `/code-review` |
|---|---|---|---|---|---|
| Private TypeScript product (Node backend, React frontend): 7, five of them large | 46 | 40, 40 | 23, 22, 24 | +37.0 points (+12.5 to +48.6) | US$0.89 / US$0.34 |
| Two public Python repositories: 3 large (10,000 to 12,900 lines), Sonnet as judge | 45 | 41, 39 | 18, 18 | +48.9 (+32.1 to +59.6), 3 PRs only | US$3.46 / US$0.67 |
| Five public Next.js apps: 9 small | 22 | 16, 20 | 20, 21 | -11.4 (-23.2 to +2.9), inside the noise | US$0.35 / US$0.31 |
| Same apps: 4 large (over 1,200 changed lines) | 13 | 11, 11 | 7, 9 | +23.1 (-1.1 to +44.2), inside the noise, 4 PRs only | US$1.61 / US$0.44 |

The difference is `tribunal compare` (paired bootstrap over pull requests). A run is one review of
each pull request; the cost is one review of one pull request, averaged.

- On large pull requests `/code-review` stops at about ten findings, and tribunal splits a pull
  request of more than 1,200 changed lines into up to four parts, one reviewer each. That is most
  of the gap, and most of tribunal's extra cost. A pull request it reviews in one part costs about
  the same as `/code-review`.
- `/code-review` on Fable, on the five large TypeScript pull requests: 17 and 14 of 38 found, against
  32 and 33 for tribunal (+44.7, +5.6 to +54.4), at US$1.63 a review.
- tribunal 115.13, the pipeline this engine replaces: 40 of 46, the same as this engine, but 180
  findings to read against about 87, at US$8.14 a review.
- False findings a run: tribunal 0 on the TypeScript and Next.js pull requests, 2 and 4 on Python;
  `/code-review` 0 to 3.
- [Comparing two arms](docs/compare.md) explains the method, to repeat it on your own code.

### Sonnet 5.6 against Sonnet 5.5

The table above was measured with Sonnet 5.5 as the reviewer. The default is Sonnet 5.6 since
2026-12-29, when both reviewed the same 30 pull requests of the TypeScript product back to back,
one run each, judged by Claude Opus:

| Reviewer | Important defects found, of 16 | Findings | False findings | Cost of one review |
|---|---|---|---|---|
| Sonnet 5.5 | 4 | 50 | 2 | US$0.20 |
| Sonnet 5.6 | 16 | 87 | 1 | US$0.49 |

The 16 are the defects either model found, so 16 of 16 is not full recall. Of 34 defects known to have
been fixed after those pull requests merged, 5.5 found 4 and 5.6 found 6, a difference inside the
noise. That day 5.5 also cost and reasoned less than half of what it had on 2026-12-09 on the pull
requests measured on both dates, so the gap may be smaller on another day. `--model
claude-sonnet-5-5` brings the old reviewer back.

### What this does not show

It is one TypeScript product, three Python pull requests and thirteen Next.js ones. One judge
model decides what is important and which findings describe the same defect, and the PR text
check is one model call per pull request. Pinned runs read the PR description as it is now. On the
private product it often describes fixes made after the reviewed commit, so a row of 18 small pull
requests was removed, and the private large-PR row has not been rechecked. Results drift over
hours (the same build once cost half and found less), so only runs interleaved in one session are
compared; the large-PR runs were not.

## Quick start

To run it in CI instead, use the
[tribunal GitHub Action](../../actions/tribunal/README.md): one workflow file and a secret, no
install.

You need `gh` (logged in), `git` and `claude`. The review runs in a binary the
plugin downloads on first use, which needs nothing else.

**1. Install the plugin** in Claude Code:

```
/plugin marketplace add xmartlabs/agent-skills
/plugin install tribunal@xmartlabs
/reload-plugins
```

**2. Optional: name the paths where a person should look.** Commit a
`.claude/review-profile.json` to the base branch of the reviewed repository:

```json
{
  "riskPaths": [
    {"focus": "payments", "pattern": "(^|/)(billing|payments?)/"},
    {"focus": "migration", "pattern": "^prisma/migrations/"},
    "(^|/)auth/"
  ]
}
```

Each entry is a regular expression matched against the path of every file the pull request
changes, ignoring case. `focus` is optional: it names the area in the report. With this profile, a
pull request that changes `src/billing/fees.ts` and `prisma/migrations/20261208_add_fee/migration.sql`
gets this note under the verdict:

> [!IMPORTANT]
> **Needs a person.** This review cannot settle everything on its own:
> - changes a payments path: `src/billing/fees.ts`
> - changes a migration path: `prisma/migrations/20261208_add_fee/migration.sql`

A pull request that touches none of them gets no note. The note also appears when a re-review
could not verify an earlier critical or important finding. It never changes the verdict, and the
reviewers do not see the profile, so it does not change what they find.

Without a profile, nothing changes. [docs/project-profile.md](docs/project-profile.md)
has the details.

The reviewers skip files that are rarely written by hand: binary files, lock files, minified
output, and anything under a folder named `dist`, `generated`, `__generated__` or `node_modules`.
If the repository keeps hand-written files in such a folder, as a Terraform repository with
resources imported into `generated/` does, list them under `reviewPaths` in the same profile:

```json
{
  "reviewPaths": ["^infra/stacks/[^/]+/generated/"]
}
```

When every changed file is skipped, the verdict says "nothing was reviewed" and asks for a
person instead of saying "nothing blocks".

**3. Run a first review that posts nothing:**

```
/tribunal:review-pr 1234 --repo acme/web-app --no-post
```

Drop `--no-post` once the reports look right: the skill still asks before
posting anything to GitHub.

## Security

Read this before reviewing a pull request you did not write.

- **The reviewers run shell commands on your machine.** Each reviewer is a
  `claude -p` process with `Read` and `Bash` pre-approved, so it can follow the
  code without asking you. It also reads text the PR author controls: the diff,
  the description, the comments. A PR crafted to steer the model (prompt
  injection) can get commands run with your user's permissions, including your
  `gh` login and anything in your environment. Each reviewer is told to use
  the shell only to read, and its `Bash` refuses to walk the disk from its
  root, a home directory or a system directory (`find /`, `find ~`, `cd /` and
  similar, through the CLI's permission rules). Neither is a sandbox.
- **The PR's own Claude Code settings are not loaded.** A reviewer's working
  directory is a clone of the PR's head, and its project and local settings
  (hooks, `env`, MCP servers) are not read.
- **So review untrusted PRs in an isolated environment**: a container, a VM or
  a cloud dev box with no credentials beyond a read-only GitHub token, and with
  `--no-post`.
- **The code leaves your machine.** The diff and the files the reviewers read
  go to Anthropic.
- **Posting uses your GitHub identity.** The review is published with your
  `gh` login, after you confirm it (or with `--post`).

To report a vulnerability, see [SECURITY.md](../../SECURITY.md).

---

## What it does

1. **Fetch.** Reads the pull request, its diff and its discussion with `gh`,
   and clones the repository at the head commit into a temporary directory.
   Your working directory is never touched, so a review can run from anywhere.
2. **Split.** Sorts the changed files by path and fills parts of up to 1,200
   changed lines, or a quarter of the diff when that is larger. Generated and
   built files are left out and listed in the run as `leftOut`: binary files,
   lock files, snapshots, images, source maps, minified files, protobuf output,
   `*.generated.*` files, and anything under a `dist`, `generated`,
   `__generated__` or `node_modules` folder.
3. **Review.** One reviewer per part, up to 4 at once (`--concurrency`). Each
   gets the same prompt: the PR's title, description (first 4,000 characters)
   and discussion (the newest 12,000 characters, each entry marked as written
   by the PR author or a maintainer, tribunal's own earlier reviews left out),
   and the full diff, plus its own part's diff when
   there is more than one. It is asked for defects the pull request introduces
   or exposes, not style, and for each one a file, a line, a severity, a
   description and the lines of code that show it.
4. **Label.** A finding whose quoted lines are all unchanged by the pull
   request is labelled as being on code the pull request did not change. The
   label is decided from the lines, without a model, and is not applied when a
   line the pull request adds calls the code the finding quotes. It does not
   change the verdict.
5. **Re-review** (with `--prior`). Each critical or important finding of the
   previous review is checked at the new head: still open when its file did
   not change or the new run raised it again, moot when its file left the pull
   request, and otherwise checked by the `finding-verifier` agent, up to 20 of
   them. The verifier must quote the code it relied on; an answer without a
   quote counts as still open.
6. **Report.** Writes the run as JSON and the report as Markdown, appends a row
   to `metrics.jsonl`, and posts only when asked.

![Tribunal at a glance: each step marked as a model call or deterministic code, and what the run writes to disk](docs/architecture-rust-overview.svg)

Every step, one box each, is in [docs/architecture-rust.svg](docs/architecture-rust.svg).
The interactive versions ([overview](docs/architecture-rust-overview.html),
[every step](docs/architecture-rust.html)) are standalone HTML files: GitHub shows
their source, so download one and open it in a browser.

## Reading the report

Findings have one of three severities:

| Severity | Meaning | In the report |
|---|---|---|
| `critical` | Loses or corrupts data, opens a security hole, or breaks the main path for most users | Under "Blocking" |
| `important` | A maintainer should fix it before merging, including a race or a partial failure on a busy production path | Under "Should fix (not blocking)" |
| `nit` | True but minor: hardening, unlikely edge cases, missing tests | Folded under a `<details>` |

The verdict is REQUEST CHANGES when any finding is critical, or when a critical
finding of the previous review is still open. Otherwise it is COMMENT. Tribunal
never approves on its own; you can post an approval with
`tribunal post --verdict approve`.

On a re-review a "Since the last review" section follows the verdict. It counts
the earlier findings fixed, still open and no longer in the pull request, and
lists the first two kinds.

A posted review ends with a footer naming the tribunal version, the commit
reviewed, the number of reviewers and the cost, and a hidden
`<!-- tribunal-plain-prior ... -->` line with the review's critical and
important findings, which the next re-review reads.

## Needs a person

When the repository's `.claude/review-profile.json`, read at the base branch,
lists `riskPaths`, the report says under the verdict whether a person should
look at the pull request: a changed file matches one of those patterns, or a
re-review could not verify an earlier critical or important finding. With or
without a profile, it also asks for a person when every changed file was left
out as generated, built or binary, so nothing was reviewed. It costs
no model call, never changes the verdict, and does not change what the
reviewers find. Keep the patterns narrow; broad ones flag most pull requests.
[docs/project-profile.md](docs/project-profile.md) has the details.

Tribunal no longer reads a repository rules file (`projectRules`,
`.claude/review-rules.md`): measured on 18 pull requests, the rules added
minor findings, found no more important defects and cost 18% more.

## What it records

Every run appends one row to `metrics.jsonl` in the data directory,
`~/.claude/tribunal-data` unless `TRIBUNAL_DATA_DIR` names another. It never
travels with the plugin. [Details](docs/records.md). To measure tribunal on your
own code you need a labelled corpus; [Building a corpus](docs/corpus/README.md)
says how to start one from your repository's history, and
[Comparing two arms](docs/compare.md) how to compare two versions or settings.

## When to use it

On any open pull request. For a change that has no pull request yet
(uncommitted work, a branch you have not pushed, a repository with no GitHub
remote), run the same review on your working tree with
`/tribunal:review-pr --local` (or `tribunal-engine run -- review --local`)
from inside the repository; see
[Local changes](#local-changes).

Tribunal 117.0.0 removed the standalone reviewer agents
(`tribunal:code-review-expert`, `tribunal:fe-code-review-expert`,
`tribunal:py-code-review-expert`, `tribunal:e2e-code-review-expert`) and the
`methodology/` they read. They reviewed in one session, without the split, with
a procedure the engine no longer uses. Use `/tribunal:review-pr --local` for
the work they covered.

## Languages

The review itself does not depend on the language. Every reviewer gets the
same prompt whatever the repository is written in, and reads the code it
needs with the shell, so a Go, Java or Rust repository is reviewed with no
setup. Detection has been measured on TypeScript and Python only
([How it compares](#how-it-compares-with-code-review)).

The language matters in three places, none of which decides what is found:

- **The label of step 4.** Telling whether a line the pull request adds calls
  the code a finding quotes takes a parser, and tribunal has one for
  TypeScript and one for Python (`rust/crates/tribunal-core/src/lang/`). In
  any other language a finding on unchanged code is not labelled and reads
  as any other finding. To add a language, write its module there, with how
  its functions are declared and called, and list it in `LANGUAGES`.
- **Files left out at step 2.** The list names generated files of some
  ecosystems (`*_pb2.py`, `*.pb.go`, `*.min.js`) and the lock files it knows.
  A language whose generated files or lock files are not listed gets them
  reviewed: more cost, nothing missed. The folder names `dist`, `generated`,
  `__generated__` and `node_modules` leave out everything under them; a
  repository that writes files by hand in one of them lists those paths under
  `reviewPaths` ([the project profile](docs/project-profile.md#files-the-reviewers-skip)).
- **Library source.** Only JavaScript and TypeScript have it, through
  `--node-modules` (see [Use](#use)). Python wheels were measured on the
  current reviewer and found no more defects, at 24% more cost, so they are
  not fetched.

## Limitations

- **One run is not a measurement.** Two runs on the same commit can report
  different findings. Compare versions or settings with `tribunal compare` over
  several runs per pull request.
- **It reads the diff and the discussion, not your intent.** Reviewers are told
  not to raise again a point the author or a maintainer settled in the PR
  thread, unless the code shows the answer is wrong. A decision recorded
  anywhere else, such as a rules file or a ticket, is unknown to them.
- **A part that fails leaves the report incomplete.** The run lists it in
  `failedParts`, exits non-zero, skips the re-review, and refuses to post.

## Install details

The commands are in [Quick start](#quick-start). **Developing this plugin, not
just using it?** Don't hand-edit the installed cache: see
[Developing it](#developing-it).

If your project already carries the marketplace pointer in `.claude/settings.json`,
a `git pull` prompts you to install it: accept, then run `/reload-plugins`.

Turn auto-update on once, because third-party marketplaces have it off by default: `/plugin`, then **Marketplaces**, select `xmartlabs`, then **Enable auto-update**. To update by hand, run `/plugin marketplace update xmartlabs`, then `/reload-plugins`. A plugin moves only when its version in `plugin.json` does, and the footer of each posted review names the version that ran.

**The engine needs nothing else installed.** The first review
downloads the binary for your machine from the release pinned
in [`rust/release.json`](rust/release.json), with your `gh` login, and refuses
it unless its sha256 matches the pin. Later runs reuse it from
`~/.claude/tribunal-data/bin/`. Builds exist for macOS (Apple silicon and
Intel), Linux x64 and Windows x64. On Windows, Claude Code from the native
installer or from npm both work: npm's `claude.cmd` is read for the
`claude.exe` it starts, which the binary then runs directly. With no build for
your machine, or when the download fails, the review says why and stops.

Tribunal does not use the homosapiens plugin: the report is posted as the
reviewers write it, with no rewriting pass. If you installed homosapiens only
for tribunal, you can uninstall it.

Reviewers run on your Claude Code login. `TRIBUNAL_ANTHROPIC_API_KEY` makes
them use that API key instead; an `ANTHROPIC_API_KEY` in your shell is not
used. `TRIBUNAL_CLAUDE_BIN` names another `claude` to run.

## Use

```
/tribunal:review-pr 1935 --repo acme/web-app              # review, ask before posting
/tribunal:review-pr 1935 --repo acme/web-app --no-post    # show the report, never post
/tribunal:review-pr 1935 --repo acme/web-app --prior auto # re-review what the last review raised
```

The skill runs the binary, `tribunal review`, whose flags are:

| Flag | Effect |
|---|---|
| `--pr <n>` / `--repo <owner/name>` | The pull request to review. Without `--repo`, the repository of the current directory |
| `--post` / `--no-post` | Post the report as a review when the run finishes, or not (the default) |
| `--prior auto` / `--prior <run.json>` | Re-review: `auto` reads the hidden line of the newest review by `--prior-author` on the PR; a file reads an earlier run's JSON |
| `--prior-author <login>` | Whose reviews `--prior auto` reads. Defaults to the `gh` login |
| `--head-sha <sha>` / `--thread-before <iso>` | Pin the commit and the discussion, to compare a run with an earlier one |
| `--model <id>` / `--effort <level>` | Model and reasoning effort for the reviewers. Default `claude-sonnet-5-6` at `high` |
| `--concurrency <n>` | Reviewers running at once. Default 4 |
| `--node-modules <dir>` | Lend the reviewers `<dir>/node_modules`, so they can read a library's source and types. Ignored when the PR has its own |
| `--out <file>` | Where to write the run's JSON. Default `$TMPDIR/tribunal-plain-run-<n>.json`, or `tribunal-plain-run-local-<repo>-<pid>.json` for `--local` |
| `--local` / `--base <ref>` / `--title <text>` | Review the working tree instead of a pull request: the changes from `--base` (default `HEAD`, so only uncommitted work) to the working tree. See [Local changes](#local-changes) |

Flags of the earlier engine (`--lenses`, `--refuters`, `--codex` and the rest)
are accepted and ignored with a warning, so an old workflow keeps running.
`--preflight` is refused.

### Local changes

`tribunal review --local` runs the same reviewers, prompt and split as a pull
request review, on the repository of the current directory. It needs `git` and
no GitHub access.

```
tribunal-engine run -- review --local                    # uncommitted work only
tribunal-engine run -- review --local --base main        # commits since main, plus uncommitted work
tribunal-engine run -- review --local --base main --title "Add retries to the sync job"
```

- **What is reviewed.** The diff from the merge base of `--base` and the
  working tree. Uncommitted work, new files included (not ignored ones), is
  frozen into a snapshot commit with a throwaway index, so the repository's
  branches, index and files do not change. The reviewers read a detached
  worktree of that snapshot, removed when the run ends. A run that is killed
  leaves it registered; the next local run in that repository removes local
  checkouts older than two hours, as a pull request review does with its own.
- **What the reviewers lose.** There is no description or discussion: the
  title is `--title` or the first commit's subject, the description is the
  commit messages. Settled points and accepted limits that a pull request's
  thread would show are not known, so expect findings a discussion would have
  ruled out.
- **What it refuses.** `--post`, `--prior`, `--pr`, `--head-sha` and
  `--thread-before`, which belong to a pull request. `tribunal post` refuses a
  local run's JSON. The repository's `.claude/review-profile.json` is read at
  `--base`, as a pull request's is read at its base branch.

**Library source with `--node-modules`.** The review runs on a fresh checkout
of the pull request's head, with no dependencies installed, so by default a
reviewer only knows a library from what the model remembers. Point
`--node-modules` at a directory that holds an installed `node_modules` (your
own checkout after `npm ci`, say) and tribunal links it into the checkout and
tells the reviewers to read a library's source or types there when a defect
depends on how the library behaves, without reviewing `node_modules` itself.
The installed versions may differ from the ones the pull request pins. A
directory with no `node_modules` stops the run before any model call; a pull
request that commits its own `node_modules` keeps it, and the flag is not used.
The GitHub Action does not offer it. On seven TypeScript pull requests the
reviewers opened a file under `node_modules` in about 10 of 320 calls, and
whether it finds more defects has not been measured. There is no equivalent
for other languages: the Python wheels that 115.13 fetched through the
profile's `dependencySources` are not fetched since 116.0.0.

`tribunal post --from <run.json> [--verdict request-changes|comment|approve] [--allow-newer-head]`
posts a finished run on the commit it reviewed, with its own verdict unless
`--verdict` says otherwise. It refuses a run with failed parts, and a run
whose commit is no longer the pull request's head. With `--allow-newer-head`
it posts that run anyway, on the commit it reviewed, and the report opens
with a warning that names that commit and the newer head. Such a post never
approves: an approval goes out as a comment, so the unreviewed commits cannot
merge on it.

## Developing it

Do not edit `~/.claude/plugins/cache/xmartlabs/tribunal/<version>/`. That
directory is a copy Claude Code makes on install, and an update can overwrite
it without warning. Load the plugin from a clone instead:

```bash
git clone https://github.com/xmartlabs/agent-skills
claude --plugin-dir ./agent-skills/plugins/tribunal
```

Edit the files, run `/reload-plugins`, and the change is live. A change to the
Rust engine reaches a review only through a new binary release. The tests and
the release steps are in [docs/maintaining.md](docs/maintaining.md), and the
Rust engine has its own [README](rust/README.md).

| You want to | You need |
|---|---|
| Install and review PRs | Nothing beyond this repo |
| Name the paths where a person should look | The profile template in [`templates/`](templates/README.md) |
| Check a code change without extra data | `cargo test` in [`rust/`](rust/README.md) |
| Publish a version | A test-data folder, set with `TRIBUNAL_HARNESS_DATA`, or `--portable` |
