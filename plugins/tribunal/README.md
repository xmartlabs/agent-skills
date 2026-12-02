# Tribunal

Reviews an open pull request with several independent lenses, then checks what
they found before reporting it: it merges duplicates, confirms claimed compile
errors with the repository's own type check where there is one, and asks a
completeness critic what the lenses missed. It also writes scenario questions
about the change and answers each one, which finds defects the lenses alone
miss (`--no-scenario-questions` turns that off). A refutation panel whose job is to
kill each serious finding can run too (`--refuters`, or `--codex` for a second
model). It is off by default: on measured runs it removed about 3% of what it
saw and cost about a quarter of a run.

Works on any open PR, including your own.

> **Built for JavaScript and TypeScript, measured on Python too.** It was
> measured on a Node, Express and Prisma backend, a React frontend and five
> public Python repositories. Several steps only understand JS/TS files, so on
> other languages the review runs but with less to go on. Details in
> [Which stacks it works on](#which-stacks-it-works-on).

> **It runs shell commands while it reads the PR.** Review pull requests from
> people you do not trust only in an isolated environment: see
> [Security](#security).

**Cost scales with the PR, and the spread is wide.** Read
[What it costs](#what-it-costs) before launching a run on anything large.

## Quick start

To run it in CI instead, on every pull request that gets a `tribunal` label, use the
[tribunal GitHub Action](../../actions/tribunal/README.md): one workflow file and a secret, no
install.

You need `gh` (logged in) and `claude`. The review runs in a binary the plugin
downloads on first use, which needs nothing else; on a TypeScript repository it
also runs the repository's own type check with that repository's `npm`/`npx`
when they are there.
The `codex` CLI is optional; with `--codex` it adds a second model to the
refutation panel and turns the panel on.

**1. Install both plugins** in Claude Code. Tribunal runs its report through
homosapiens before posting, so install it too.

```
/plugin marketplace add xmartlabs/agent-skills
/plugin install tribunal@xmartlabs
/plugin install homosapiens@xmartlabs
/reload-plugins
```

**2. Add two files to the repo you want reviewed**, committed to its base
branch. Without the first one the review stops.

| File | Start from | What to change |
|---|---|---|
| `.claude/review-profile.json` | [`review-profile.backend.json`](templates/review-profile.backend.json), [`review-profile.frontend.json`](templates/review-profile.frontend.json), [`review-profile.e2e.json`](templates/review-profile.e2e.json) or [`review-profile.python.json`](templates/review-profile.python.json) | `project`, `repo`, `baseBranch`, `deployBranches`, and the `riskPaths` that matter in your code |
| `.claude/review-rules.md` | [`review-rules.md`](templates/review-rules.md) | The `intro` and `project-traps` blocks: your stack and the mistakes your team keeps making |

Every field is explained in [templates/README.md](templates/README.md). Before
you commit them, check both files with tribunal's own loaders:

```
<tribunal>/templates/check.sh .claude/review-profile.json .claude/review-rules.md
```

`<tribunal>` is this plugin's directory: `plugins/tribunal` in a clone of this
repository, or `~/.claude/plugins/cache/xmartlabs/tribunal/<version>` once
installed. [`templates/check.sh`](templates/check.sh) needs `python3` and the
binary, which it downloads on first use like a review does.

**3. Run a first review that posts nothing**, from a checkout of that repo:

```
/tribunal:review-pr 1234 --no-post
```

Drop `--no-post` once the reports look right: tribunal still asks before
posting anything to GitHub.

## Security

Read this before reviewing a pull request you did not write.

- **The reviewers run shell commands on your machine.** Each lens and refuter
  is a `claude -p` process with `Read` and `Bash` pre-approved, so it can
  follow the code without asking you. It also reads text the PR author
  controls: the diff, the description, the comments. A PR crafted to steer the
  model (prompt injection) can get commands run with your user's permissions,
  including your `gh` login and anything in your environment.
  Their `Bash` refuses to walk the disk from its root, a home directory or a
  system directory (`find /`, `find ~`, `cd /` and similar, through the CLI's
  permission rules), and they are told to search only the checkout and the
  directories their prompt names. That keeps a lens from scanning your disk
  for a library's source; it is not a sandbox.
- **So review untrusted PRs in an isolated environment**: a container, a VM or
  a cloud dev box with no credentials beyond a read-only GitHub token, and with
  `--no-post`. PRs from your own team are the case it was built for.
- **`--runtime-confirm` runs the PR's code.** It imports the functions a
  finding names and runs them with the repo's vitest. The child gets only
  `PATH`, an empty `HOME`, a timeout and capped output, which keeps tokens in
  your environment out of its reach but is not a sandbox: it can read any
  file you can, and the modules it imports run their top-level code. Off by
  default; turn it on only for PRs whose tests you would run. A module that
  validates its environment when it is imported cannot load there, so claims
  about it come back inconclusive.
- **The code leaves your machine.** The diff and the files the reviewers read
  go to Anthropic (Claude). Codex, on by default, sends the same context to
  OpenAI, and `--gemini` to Google. Use `--no-codex` if your code may only go
  to Anthropic. Codex runs with `--sandbox read-only` and Gemini with
  `--approval-mode plan`, so neither of those two can run commands.
- **`dependencySources` downloads third-party code.** Only when the profile has
  the field: the engine fetches, from `files.pythonhosted.org` (and PyPI's
  JSON API for a requirements file), a pure-Python wheel of each listed
  package the base branch's lock already names, checks its sha256 and unpacks
  it without running anything. The reviewers then read that source, so, like
  the diff, it is text that can try to steer them. A PR cannot add a package
  to the list, but it can move a listed one to another published version.
- **`TRIBUNAL_CONVENTIONS_TOKEN` is kept from the reviewers' environment, not
  from your user.** The engine removes it from its own environment at startup,
  but a reviewer runs as the same user as the shell that set it. Keep it
  read-only and limited to the repos it needs.
- **Posting uses your GitHub identity.** The review is published with your
  `gh` login, after you confirm it (or with `--post`).

To report a vulnerability, see [SECURITY.md](../../SECURITY.md).

---

## What it does

1. **Context**: fetches the PR, pins its head in a git worktree, determines what
   changed since the last review it posted, and sizes the review to the diff.
   The same step lists the unchanged code that calls what the PR changed,
   resolved by binding rather than by name and ranked by whether the call is
   awaited, inside a `try`, or on a request or job path. It also parses the
   changed JavaScript and TypeScript and lists
   **syntax facts**: a value returned from a `catch` that callers read as an
   answer, a check that answers 403 before the 401 it should follow, a new
   writer that leaves empty a column its readers filter on, a test that cannot
   fail. Nothing is judged at this step; the facts tell the lenses where to look.
2. **Lenses**: independent reviewers run in parallel over a partition of the
   changed files, so coverage is total and no two lenses read the same code.
   Each gets the callers list and the syntax facts. Each also says what it
   did not reach and why, and a `riskPaths` file that every
   lens holding it left unread for lack of budget keeps the verdict from
   APPROVE.
3. **Gaps**: a completeness critic asks what no lens read. A gap it traces in
   the code becomes a finding and goes through the same checks and panel as a
   lens finding. The engine hands the critic the changed files no finding
   names and what the lenses reported they did not reach, works those lists out
   in code, and gives it the diff already on disk and about 20 tool calls. It also
   gets a short list of siblings: code outside the PR that calls a name the changed
   lines call, or writes a model they write, nearest directory first.
4. **Panel** (off by default; `--refuters`, `--codex`, `--gemini` or
   `--runtime-confirm` runs it):
   each critical or behavior-changing candidate faces refuters that try to
   disprove it, with **Codex** as a second model family when asked for. Verdicts
   come from a weighted vote: a finding dies when it's *refuted*, not when a
   reviewer is merely unsure. Without the panel every candidate survives, the
   critic's gaps included, and the report says that no panel ran. One check the panel made still runs without it: a candidate
   that repeats a DEFERRED, BY-DESIGN or SPLIT-OUT decision from the PR's thread
   goes to "Pre-decided", decided by one call and held to the refuters' citation
   rule. The outside heads only vote on panels, so without one Codex and
   Gemini do not run, and neither does the clean-verdict Codex sweep.
5. **Rank and report**: one dispatch rates every survivor against the others,
   worth 1 to 5. A survivor blocks only at worth 5 (`--block-min-worth`, see
   [What blocks a pull request](docs/blocking.md)); one at worth 4 is listed
   under "Should fix". The report carries a suggested verdict built from that.
   Nothing reaches GitHub until you confirm.

**A Rust binary runs the review.** Judgement stays with the model: every lens,
refuter, critic and the report writer is a `claude -p` call on your own login.
The deterministic steps are Rust code in the same process.

![Tribunal at a glance: each step marked as a model call or deterministic code, and what the run writes to disk along the way](docs/architecture-rust-overview.svg)

Each box says whether it calls a model. The run writes to disk at several
points, not only at the end: a start marker before any lens, a transcript and
the token usage of every model call, each outside model's vote file, the
metrics row when it finishes, and the row's update when the review is posted.

Every step, one box each, is in [docs/architecture-rust.svg](docs/architecture-rust.svg)
([interactive](docs/architecture-rust.html)).

Three properties worth knowing, since they explain what the machinery is for:

- **Votes are reconciled against the CLI's own artifacts**, not against what a
  wrapper agent reported saying. Across 35 runs of the earlier Workflow engine
  where that check ran, it caught **216 mismatched votes** in 16 of them.
- **When the panel runs, a finding it never adjudicated can't be reported as
  blocking.** When the panel budget runs out, the dropped candidates are listed
  explicitly rather than silently omitted.
- **Changes to tribunal are validated offline before they cost a run**: the
  Rust test suite and a release gate that every version has to pass.

## How well it finds defects

Measured against a labelled corpus: 126 pull requests from one team's backend,
frontend and end-to-end test repositories, with 237 defects judged real at the
commit that was reviewed. Each run is pinned to that commit and cut off from
the review thread that later found the defect. Its findings are matched to the
labels by word overlap, with a model judge and a person reading the cases they
disagree on.

| Mode | Pull requests | Labelled defects found per run |
|---|---|---|
| Lenses only | 8 backend | 48% |
| With scenario questions | the same 8 | 71% |
| Lenses only | 9 frontend and test | 36% |
| With scenario questions | the same 9 | 87% |

Found means a finding states the defect, at any severity. Both gains have
bootstrap intervals above zero, and wide ones: +1 to +44 points on the backend
set and +25 to +78 on the other. Those question runs used three generator
samples; the default is one dispatch writing three passes, which found as many
labelled defects in replays.

What a report holds, with every finding in its body judged against the code
at that commit (by a model, not a person) on the 8 backend pull requests:

| Per review | Lenses only | With scenario questions |
|---|---|---|
| Findings | 8.5 | 18.2 |
| Real defects | 1.8 (21%) | 4.9 (27%) |
| Worth reporting | 2.6 | 5.9 |
| Not a defect | 1.6 | 5.4 |

The rest are real but minor. Why the lenses miss what they miss: asked one
pointed question about a labelled defect, a lens reported it in 62 of 64 cases;
reviewing the same code open-ended, in about 2%. Scenario questions are an
attempt to ask those questions without knowing the answer.

## Scenario questions (on by default)

A review adds a planning step that runs beside the lenses;
`--no-scenario-questions` turns it off. One dispatch
writes three independent passes of up to 12 concrete scenarios ("if the
provider times out after charging the card, does the retry charge it again?"),
and each one is answered in its own dispatch by the lens that covers its file.
It exists because, on labelled defects the lenses almost never found, a lens
asked one pointed question about the defect reported it nearly every time. On
8 backend pull requests it raised the share of labelled defects seen from 48%
to 71%, at about 1.9 times the cost.

The answers add findings, many of them true but minor, so a ranking step weighs
each question finding against the rest of the review. One ranked below the
report's bar moves to a "Questions to review" section, outside the verdict.
That section stays in the operator's report; the review posted on the pull
request leaves it out.
The prompt that does this ranking was not written by hand: an evolutionary
search produced it, as the next section describes.

### An evolutionary search wrote the ranking prompt

Starting from a hand-written prompt, each generation kept the two best prompts
and asked a model for two variants of each. The model saw the current prompt's
worst mistakes: real defects it had ranked low and non-defects it had ranked
high, each with the reason from its label. A prompt's fitness was how well its
ranking separated labelled real defects from the rest, measured as AUC (the
chance that a random real defect ranks above a random non-defect), on 7 pull
requests with 176 labelled findings. A variant that named a project, product or
business domain was thrown out, so the prompt stays usable on any repository.

Five generations produced 18 candidates for about US$19. On 3 pull requests the
search never saw (74 findings, 9 real defects), the winner reached an AUC of
0.75 and 0.79 in two runs, against 0.71 and 0.72 for the hand-written prompt.
That held-out set is small, and some defect classes the winner lists came from
the training examples, so read the gain as measured on one team's code, not as
a general result. The prompt is `RANK_PROMPT` in
`rust/crates/tribunal-pipeline/src/questions.rs`.

The search's list of defect classes to rank 4-5 has since been replaced by a
rubric about consequence: 5 when a traced path leads to a wrong outcome a user,
the stored data or another system would see, 4 when that path depends on a
condition the ranking could not confirm. The method and refutation paragraphs
are the search's. The rubric was tested offline, re-ranking with the engine's
own dispatch the findings of 52 pull requests that later had to be fixed and
52 matched ones that did not, two draws each. With blocking at worth 5, the
defect that had to be fixed blocked in more draws on 6 of those pull requests
and in fewer on none (21 of 52 per draw before, 24 and 25 after), and the clean
pull requests that block stayed level (11 and 12 before, 11 and 11 after). The
AUC the search optimised was not measured again.

The method follows published work on evolving prompts, such as EvoPrompt and
Promptbreeder (2023) and the reflective mutation of GEPA (2025). What is
particular here is the task, ranking code-review findings against labels from
real pull requests, and the check on pull requests the search never saw.

## What blocks a pull request

A finding blocks only when the ranking after the panel rates it worth 5 of 5
(`--block-min-worth`, on by default since 115.4.0; `--no-block-min-worth`
returns to severity alone), and from 115.6.1 any `important` or `critical`
finding rated 5 asks for changes. One rated 4 is listed under "Should fix (not
blocking)", and one that quotes only code the pull request did not change
under "Pre-existing code", outside the verdict (`--block-pre-existing` turns
that off). The rule came from reviewing pull requests that later had to be
fixed in production or staging, traced back with the SZZ method, next to pull
requests that never broke anything. With severity alone, reviews asked for
changes on 13 of 14 broken and 11 of 14 clean pull requests; with the worth
gate, on about 7 and 3. About half of the broken ones then get no REQUEST
CHANGES, with their defect still in the report. [What blocks a pull
request](docs/blocking.md) has the method, the numbers, what else was tried and
the limits.

## What it costs

Measured on 57 recorded reviews, with the refutation panel on: a PR of 1 to 7 files had a median cost of US$0.85 and took about 2.5 minutes, one of 8 to 25 files US$1.52 and 3 minutes. Size in files is a loose guide; the most expensive of those runs, US$7.25, touched 7 files or fewer. Those reviews ran without scenario questions. With the defaults of 115.4.0 (questions on, panel off), 28 reviews of pull requests up to about 1,500 changed lines had a median cost of US$1.02 and took a median of 6 minutes (90th percentile US$1.49 and 7.5 minutes); the largest pull requests cost more, US$5.65 for one of about 8,800 lines. The [full numbers](docs/cost.md) say where the money goes.

## What it records, and why that matters

Every run appends one row to `~/.claude/tribunal-data/metrics.jsonl` on your machine: findings, votes, verdict, cost and a hash of tribunal's code. It never travels with the plugin. [Details](docs/records.md). To measure tribunal on your own code you need a labelled corpus; [Building a corpus](docs/corpus/README.md) says how to start one from your repository's history.

## When to use it

Reach for it when a PR touches money, auth, Prisma schema or migrations; when it
is large enough that reading it end to end is real work; or when you want to be
able to say *this was checked* rather than *this looked fine*.

Every review runs the same way, whatever its size; the lens count scales with
the files and churn. Until v101, PRs under 10 files ran instead through an
in-context path that the orchestrating session drove step by step. Measured on
2026-10-21 with that session's own cost counted, it cost about twice the full
review on a small PR, so it was removed.

**Do not use it for:**

| Case | Use instead |
|---|---|
| Your own uncommitted working diff | Dispatch the `tribunal:code-review-expert` agent (backend), `tribunal:fe-code-review-expert` (frontend), `tribunal:py-code-review-expert` (Python) or `tribunal:e2e-code-review-expert` (end-to-end tests) |
| Deployment PRs (base in the profile's `deployBranches`, such as `staging`/`uat`/`production`) | Nothing. Tribunal refuses these |

Tribunal needs an open PR to review: it reads the diff through `gh`, and the
refutation panel adjudicates findings against a base branch. Uncommitted work has
neither, which is why it belongs to the agent rather than to tribunal.

## Limitations

The ones that actually bite. The full list is in [`RELEASES.md`](RELEASES.md) under
**Known open**. The specs, the labelled corpus and the recorded runs come from
one client's PRs, so they are not part of this repository: they live in a
separate private data directory, which `TRIBUNAL_HARNESS_DATA` points at, and
installing the plugin never copies them. Without that variable `release.sh`
runs only with `--portable`, which skips the client-name scan.

- **A truncated run is not a clean run.** Panels are capped (default 40). If
  `panelSkippedForBudget` is non-empty, findings went unadjudicated: raise the
  cap or read the report as partial.
- **A refutation can cite the wrong decision.** When a refuter kills a finding as
  already-decided, the citation is checked for *presence*, not for whether it
  applies to that finding. A genuine decision about a different file passes this
  gate.
- **Gemini fails at scale** and is off by default. It works on small PRs; on a
  23-panel run, 0 of 42 dispatched slots produced a successful vote.
- **Blocking is noisy.** On the 8 backend pull requests above, normal reviews
  marked 68 findings blocking. 19 were real defects, and the labels would have
  blocked 3; most of the rest were real but minor. Read Blocking as "look at
  these first", not as a merge gate.
- **It reads the diff, not your intent.** It can't know a suspicious-looking
  change was deliberate unless you say so with `--context`.

## Install details

The commands are in [Quick start](#quick-start). **Developing this plugin, not
just using it?** Don't hand-edit the installed cache: see
[Developing it](#developing-it) for the `--plugin-dir` workflow.

The `codex` CLI is optional: `--codex` adds it as a second-opinion refuter and
runs the refutation panel, which is off by default.

The Codex head runs on the `model` in `~/.codex/review.config.toml`, the file
`codex --profile review` reads, and falls back to the `model` in
`~/.codex/config.toml`. The Codex app rewrites that second file whenever you
pick a model in its selector, so pin the review model in the first one:

```bash
echo 'model = "gpt-6.1-sol"' > ~/.codex/review.config.toml
```

`homosapiens` is needed only to post: tribunal runs its report through it
before anything reaches GitHub, and without it refuses to post and tells you
so. Reviewing and `--no-post` work without it.

If your project already carries the marketplace pointer in `.claude/settings.json`,
a `git pull` prompts you to install it: accept, then run `/reload-plugins`.

Turn auto-update on once, because third-party marketplaces have it off by default: `/plugin`, then **Marketplaces**, select `xmartlabs`, then **Enable auto-update**. To update by hand, run `/plugin marketplace update xmartlabs`, then `/reload-plugins`. A plugin moves only when its version in `plugin.json` does, and the footer of each posted review names the version that ran, for example `tribunal v110`.

**The engine needs nothing else installed.** The first review
downloads the binary for your machine from the release pinned
in [`rust/release.json`](rust/release.json), with your `gh` login, and refuses
it unless its sha256 matches the pin. Later runs reuse it from
`~/.claude/tribunal-data/bin/`. Builds exist for macOS (Apple silicon and
Intel), Linux x64 and Windows x64. On Windows, Claude Code from the native
installer or from npm both work: npm's `claude.cmd` is read for the
`claude.exe` it starts, which the binary then runs directly. With no build for
your machine, or when the download fails, the review says why and stops.

## Use

```
/tribunal:review-pr 1935              # review PR 1935, ask before posting
/tribunal:review-pr 1935 --no-post    # show the report, never post
/tribunal:review-pr 1935 --preflight  # dry run: what it WOULD do (~3 min, no review)
```

| Flag | Effect |
|---|---|
| `--repo <owner/name>` | The repo to review (default: see *Which repo it reviews*) |
| `--post` / `--no-post` | Post without asking, or never post |
| `--context "<text>"` | Decisions reviewers must not re-litigate |
| `--full` | Re-review everything, ignoring the incremental baseline |
| `--no-split` | Review a PR above 1,000 changed lines in one lens pass instead of 2 to 4 parts by module |
| `--since <sha>` | Take this commit as the incremental baseline |
| `--refuters` / `--no-refuters` | Run the refutation panel, which is off by default; `--codex`, `--gemini` and `--runtime-confirm` also run it, and `--no-refuters` keeps it off even with them (then no outside head, sweep or runtime case runs) |
| `--block-min-worth <n>` / `--no-block-min-worth` | On by default with 5: a finding blocks only when the ranking gave it at least worth `n` (1 to 5). Below it, it stays in the report without blocking, under "Should fix" when rated 4 and under the nits otherwise. On a small pilot it left blockers on about 3 of 14 pull requests that never broke anything, against 11 of 14 with severity alone, and on about 7 of 14 that later broke, against 13 |
| `--block-pre-existing` | Off by default. Without it, a finding that quotes only code the pull request did not change does not block and is listed under "Pre-existing code", for a separate ticket. Decided by lines, without a model |
| `--max-panels <n>` | When the panel runs, raise its adjudication ceiling for a PR that deserves it (default 40) |
| `--lens-mode auto\|plain\|methodology\|units` | `auto` by default: a PR of 400 changed lines or fewer gets the plain lens, a larger one the methodology lenses. `plain` forces one reviewer per pass (per module part on a large PR) with a short plain prompt, the PR's title and description, and the repo's conventions appended to Claude Code's default system prompt. `methodology` forces the focus lenses with the full review methodology. On 10 labelled PRs in Python, TypeScript and end-to-end tests the plain lens saw as many defects or more, with about the same share of false findings, and its runs cost 13 to 22% less outside Python, about the same on Python. `units`, only for a profile whose `reviewer` is `e2e` (any other profile stops before dispatching), replaces the lenses with one reviewer per unit of the diff: each changed Playwright test, setup or hook, an unchanged test that calls a changed helper or fixture, a changed helper no picked test reaches, a test file's changed setup lines outside its tests, and each changed config file. Each test and hook goes out in its own dispatch, the helper files in one and the config files in one, sharing one cached system text (the read-only rule, the profile's focus sentences, the PR and its diff path, the checklist, the changed files and the files they import at the head commit with line numbers), while each request names its unit and the files of the convention rules scoped to it, written to the run's private directory. Scenario questions are off by default in units mode (`--scenario-questions <n>` turns them on). Every unit gets the same checklist: what the test claims, whether its wait and assertion would still pass with that behaviour broken, what it writes to a shared environment, what reaches the traces and logs CI uploads, and what a retry reuses. `auto` never picks it. A prototype of this procedure outside the engine, on 7 labelled pull requests of one e2e suite (22 labels), found 16 labels against 15 for the engine's best stored run of each, found the labels of 3 of them on both of two runs, and with the application checkouts found 3 of 4 labels on a pull request whose defects need backend behaviour. Measured on 2026-12-02 on 3 labelled pull requests of that suite (7 labels), one run each and a second run on one of them: units mode found 7 of 7 on every run, as a methodology run of each did, at 0.80 times the methodology cost. |
| `--max-units <n>` | With `--lens-mode units`, the most units dispatched (default 25). Tests whose own lines changed go first; the units left out are listed in the report, and a run that left any out cannot approve |
| `--unit-samples <n>` | With `--lens-mode units`, each test, hook and setup-lines unit is reviewed `n` times (1 to 3, default 2) and the dedup merges what the samples share; the helper and config groups go once |
| `--lens-samples <n>` | Run each lens `n` times, 1 to 4, and merge what they share. With 2, more real defects come out as blocking at about 1.3 to 1.5 times the cost of a run; worth it on a large or high-risk PR |
| `--codex` / `--no-codex` | Run the panel with the second-opinion head, or keep that head off |
| `--gemini` | Run the panel with Google's head (off by default) |
| `--scenario-questions <n>` / `--no-scenario-questions` | The scenario-question step (off by default with `--lens-mode units`) is on by default with one generator dispatch. `--no-scenario-questions` (or 0) turns it off, for about half the cost and a quarter of the wall clock; more than 1 is for experiments. See *Scenario questions* |
| `--question-model <id>` | The model that answers the scenario questions (default Haiku) |
| `--bot-comments` | Also vet existing bot comments on the PR |
| `--runtime-confirm` | Run the reviewers' claims about what a function returns as vitest cases before the panel, which it turns on because only a refuter reads them. Runs PR code; see *Security* |
| `--profile <path>` / `--rules <path>` | Try a profile before committing it |
| `--head-sha <sha>` / `--thread-before <iso>` | Pin the tree and the thread, to compare a re-run with an earlier one |
| `--model <id>` / `--effort <level>` | Model and reasoning effort for the agents |

The skill's [quick reference](skills/review-pr/SKILL.md#commands-and-flags-quick-reference)
has every flag, including the cost ceilings (`--max-agents`,
`--max-output-tokens`) and the experiment knobs (`--lenses`,
`--batch-panels`, `--concurrency`), and the read-only commands: `--metrics`,
`--audit`, `--cost`, `--selfcheck` and `--queue`.

`--preflight` is the habit worth forming: it prints the plan (mode, baseline,
files in scope, lens count) for a small fraction of a run.

### Which repo it reviews

A review runs against one repo, and that repo needs a profile, `.claude/review-profile.json`, committed to its base branch. Without it the review stops; it never borrows another repo's. Start from [`templates/`](templates/README.md); [every field is described here](docs/project-profile.md).

## Which stacks it works on

| Your repo | What to expect |
|---|---|
| **Node and TypeScript backend** with Express and Prisma | **Tested.** The reviewers' default text was written for this stack. |
| **React and TypeScript frontend** | **Tested.** Same. |
| **Playwright and TypeScript end-to-end test suite** (`reviewer: "e2e"`) | **Tested on one suite.** Its reviewer checks the tests themselves: whether a test can fail for the bug it names, waits and locators, route mocks, secrets in traces, writes to real environments and retries. `--lens-mode units` reviews the suite one test at a time with a fixed checklist instead of the focus lenses; with the conventions token and `crossRepoAnchors`, each test also reads the application it runs against, taken at the pinned commit's date on a pinned run. A prototype of this procedure outside the engine, on 7 labelled pull requests of one e2e suite (22 labels), found 16 labels against 15 for the engine's best stored run of each, found the labels of 3 of them on both of two runs, and with the application checkouts found 3 of 4 labels on a pull request whose defects need backend behaviour. Measured on 2026-12-02 on 3 labelled pull requests of that suite (7 labels), one run each and a second run on one of them: units mode found 7 of 7 on every run, as a methodology run of each did, at 0.80 times the methodology cost. |
| Another JavaScript or TypeScript stack (Nest, Fastify, Next.js, plain JavaScript, a different ORM) | Should work, **not measured**. Every step runs. The default text still talks about Prisma, Zod and BullMQ, or React, so put your stack's own traps in `review-rules.md`. |
| **Python** (`reviewer: "python"`; Django, FastAPI, Flask, SQLAlchemy, scripts and workers) | **Measured on five public repositories** (prowler, SurfSense, bunkerweb, MONAI, narwhals): 21 merged PRs with 109 defects their authors fixed after a review comment, two runs each on 115.10.0. A run raised 59 to 62% of them somewhere (questions included) and put 29 to 32% in its report; of the 26 important ones, 62 to 77% raised and 46 to 54% in the report. On nine PRs with no known defect it blocked none, and 4 of its 68 findings were wrong. Detection drops above 1,000 changed lines, so since 115.11.0 such a PR is reviewed in parts. Defects that depend on how an SDK behaves were seen 2 of 8 times without its source and 10 of 16 with [`dependencySources`](docs/project-profile.md). Its reviewer knows the usual Python traps (mutable defaults, naive datetimes, blocking calls in async code, unsafe deserialization, ORM N+1, migrations) but nothing about your codebase, so put that in `review-rules.md`. Three steps do nothing (below). |
| Java, Go, mobile, anything else | Runs if you register the repo as `backend`, `frontend` or `e2e`, but **no run was tried** on such a repo, three steps do nothing (below), and no reviewer is written for your language. Replace the intro and traps in your rules file. |

Three steps read the code itself rather than the diff, and they only
understand JavaScript and TypeScript (`.js`, `.jsx`, `.mjs`, `.cjs`, `.ts`,
`.tsx`):

| Step | What it gives the review | Outside JS/TS |
|---|---|---|
| Callers list | The unchanged code that calls what the PR changed, so lenses check the callers too | Empty |
| Syntax facts | Patterns worth a look, such as a `catch` that returns a value callers read as an answer | Empty |
| Type check | `tsc` confirms or refutes a compile-level claim without spending a panel | Skipped, except for Python: the repo's own mypy (or pyright, when that is its checker) confirms a compile-level claim but never refutes one, and is skipped when none is configured or installed. Also skipped in a JavaScript repo with no `tsconfig` |

The lenses, the refutation panel and the report work on any language. What you
lose elsewhere is the context those three steps add, so expect more findings
that misread how the changed code is used.

Plain JavaScript gets the callers list and the syntax facts but no type check.
The engine parses JS and TS by itself.

What "tested" covers: the review quality was measured only on the first two
rows. On any other stack you get a working review and unknown quality. To find
out how good the reviews are there, label 3 to 5 of your own PRs with known bugs
and compare.

## Developing it

Do not edit `~/.claude/plugins/cache/xmartlabs/tribunal/<version>/`. That
directory is a copy Claude Code makes on install, and an update can overwrite
it without warning. Load the plugin from a clone instead:

```bash
git clone https://github.com/xmartlabs/agent-skills
claude --plugin-dir ./agent-skills/plugins/tribunal
```

Edit the files, run `/reload-plugins`, and the change is live. The tests, the
version hash and the release steps are in
[docs/maintaining.md](docs/maintaining.md), and the Rust engine has its own
[README](rust/README.md).

| You want to | You need |
|---|---|
| Install and review PRs | Nothing beyond this repo |
| Review a new project | The files in [`templates/`](templates/README.md) |
| Check a code change without extra data | `cargo test` in [`rust/`](rust/README.md) |
| Run every test, or publish a version | A test-data folder, set with `TRIBUNAL_HARNESS_DATA` |

**The test-data folder is not in this repo.** It holds real past reviews, PRs
with known bugs and the release log's evidence, all taken from private pull
requests. Only people who change the plugin's code need it: it is how they know
a change broke nothing. To measure quality on your own stack, keep 3 to 5 of
your own PRs with known bugs in your own data folder.

