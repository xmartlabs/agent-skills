# tribunal action

Runs the [tribunal](../../plugins/tribunal) review on a pull request and posts it as a comment
review by default. The engine splits the diff into parts and gives each part its own reviewer.
Findings are critical, important or nits: only a critical finding blocks, an important one is
listed under "Should fix (not blocking)", and nits are folded. A later review of the same pull
request re-checks what the earlier one found and says which findings are fixed and which are
still open (see [Re-reviews](#re-reviews)). Optionally, the action also leaves a commit status with
the count of findings still open (see [Findings check](#findings-check)).

## Setup

Five steps, about ten minutes. You need admin access to the repository (or the organization, for
an organization secret).

### 1. Get a Claude credential

Pick one:

- **Claude subscription (Pro or Max):** run `claude setup-token` on your machine and copy the token
  it prints. Reviews run on that account's subscription.
- **Anthropic API key:** create one in the [Anthropic Console](https://platform.claude.com/settings/keys).
  Billed per use, not tied to a person. If you pin an old action tag, check that tag's own
  README for the credentials it accepts: updating the plugin does not update a pinned action.

### 2. Store it as a secret

In the repository: **Settings → Secrets and variables → Actions → New repository secret**. Name it
`CLAUDE_CODE_OAUTH_TOKEN` (or `ANTHROPIC_API_KEY` for a key). To share it across repositories,
create it once as an organization secret under the organization's **Settings → Secrets and
variables → Actions** and give those repositories access.

### 3. Create the `tribunal` label

GitHub only lets you add a label that exists. In **Issues → Labels → New label**, or:

```bash
gh label create tribunal --description "Run the tribunal review on this pull request" --color 5319E7
```

### 4. Add the workflow

```yaml
# .github/workflows/tribunal.yml
name: Tribunal
on:
  pull_request:
    # Drop opened and ready_for_review to review only when someone adds the label.
    types: [opened, ready_for_review, labeled]
jobs:
  review:
    # Other labels would start a runner for nothing and cancel a running review.
    if: github.event.action != 'labeled' || github.event.label.name == 'tribunal'
    runs-on: ubuntu-latest
    timeout-minutes: 120
    permissions:
      contents: read
      pull-requests: write
    concurrency:
      group: tribunal-${{ github.event.pull_request.number }}
      cancel-in-progress: true
    steps:
      - uses: xmartlabs/agent-skills/actions/tribunal@tribunal-action-v1
        with:
          claude-token: ${{ secrets.CLAUDE_CODE_OAUTH_TOKEN }}
          # anthropic-api-key: ${{ secrets.ANTHROPIC_API_KEY }}
          # paths: |            # review only pull requests that touch these files
          #   src/*
```

The action is the only step: it decides by itself whether to review (see
[When it runs](#when-it-runs)) and has nothing to set up before that, so it needs no separate
gate.

`@tribunal-action-v1` follows every compatible release. To freeze a version, use a full
`@tribunal-action-v1.<minor>.<patch>` tag. [The release notes](RELEASES.md) list each tag, the
Tribunal version it bundles, and the inputs it added. A plugin freeze does not move the action tag.

### 5. Try it

Open a pull request (or add the `tribunal` label to an open one). Within a few minutes the review
appears as a comment review on the pull request, the label is removed if you added it, and the
run's page in the **Actions**
tab shows a summary: posted (with a link) or not posted and why, then the report.

### Optional: give it your project's rules

To give the reviewers your project's rules, add `.claude/review-profile.json` with a `projectRules`
key naming a markdown file in the repository, for example `.claude/review-rules.md` (start from the
plugin's [templates](../../plugins/tribunal/templates)). The engine reads only that rules file; the
rest of the profile is ignored. The profile and the rules are read at the pull request's base
branch, then the default branch, so a pull request cannot change the rules it is reviewed under;
the pull request that adds the profile is reviewed with its own copy. Without a profile, or with
one that names no rules file, the review runs without project rules.

### Self-hosted runners

The action needs a Linux x64 runner. On a pool that mixes operating systems, select Linux:

```yaml
    runs-on: [self-hosted, Linux, X64]
```

Everything a run writes stays in the job's temporary directory, so runners that share a host do
not see each other's files, and Node is set up when the runner has none.

### Skip bot pull requests

Dependabot's runs get no secrets and are skipped on their own. Other bots that open pull requests
in the repository itself (Renovate, for example) do get secrets; to keep them out, extend the
job's condition:

```yaml
    if: >-
      (github.event.action != 'labeled' || github.event.label.name == 'tribunal') &&
      github.event.pull_request.user.type != 'Bot'
```

## When it runs

Your workflow's `on:` decides which events reach the action; the action then applies these rules,
in order:

1. An event that is not a pull request's, a fork pull request, or a run without a Claude
   credential (Dependabot's, for example) is skipped: they get no secrets.
2. A `labeled` event with the action's `label` (`tribunal` by default) forces a review, ignoring
   `drafts`, `paths` and `once`. The action removes the label when it ends, so adding it again
   starts a new review.
3. A `labeled` event with another label is skipped.
4. Any other event (for example `opened` or `ready_for_review`) reviews, unless the pull request
   is a draft and `drafts` is `false`; `paths` is set and no changed file matches it; or `once` is
   `true` and the action already reviewed the pull request. `paths` needs at least one include
   pattern: a list of only `!` exclusions matches nothing.

"Already reviewed" means a review on the pull request, by one of the action's own identities, that
carries tribunal's footer (`<sub>tribunal …`, from any engine version). The action's identities
are `github-actions[bot]` and the `github-token` user when that token can read its own user (a PAT
or an App's user token).

- One review per pull request at a time with the `concurrency` block above: a newer request
  cancels a running one. A cancelled run posts nothing, and neither does a job that hits its
  `timeout-minutes`.
- A push during a review makes its post refuse (the head moved): add the label again.
- Each run writes a job summary on its Actions page: whether the review was posted (with a link)
  or not and why, followed by the report itself.
- A review that does not post leaves a "Tribunal pending" comment on the pull request with the
  reason, a link to the run and how to retry.
- When a reviewer of one part fails, the report is incomplete: nothing is posted, the job fails
  and the summary says how many parts failed. Add the label again to retry.
- By default the review is a comment and the report's suggestion is in the body. Opt into
  change requests with `verdict: suggested` or `verdict: no-approve` (see [Verdicts](#verdicts)).
  Each run posts a new review and never replaces an earlier one. A comment does not clear a
  previous change request; only `no-approve` dismisses the action's own.

### Decide in a separate job

The review job's `concurrency` block cancels a running review whenever a newer event reaches the
job, even one the action then skips. That only matters when the workflow listens to frequent
events such as `synchronize`. In that case decide in a cheap job first with the `gate` action,
which takes the action's own inputs, reads the pull request through the API and checks out
nothing. The review job, and its `concurrency` block, then only start when there is something to
review:

```yaml
env:
  REVIEW_PATHS: |
    src/*
jobs:
  gate:
    runs-on: ubuntu-latest
    permissions: { contents: read, pull-requests: read }
    outputs:
      run: ${{ steps.gate.outputs.run }}
    steps:
      - id: gate
        uses: xmartlabs/agent-skills/actions/tribunal/gate@tribunal-action-v1
        with:
          claude-token: ${{ secrets.CLAUDE_CODE_OAUTH_TOKEN }}
          paths: ${{ env.REVIEW_PATHS }}
  review:
    needs: gate
    if: needs.gate.outputs.run == 'true'
    # ... the job above, with the same `with:`:
    steps:
      - uses: xmartlabs/agent-skills/actions/tribunal@tribunal-action-v1
        with:
          claude-token: ${{ secrets.CLAUDE_CODE_OAUTH_TOKEN }}
          paths: ${{ env.REVIEW_PATHS }}
```

Pass the secret in each `with:` rather than in workflow `env:`, so only the steps that use it can
read it. The review job's action checks again with the same rules, so both agree. On
GitHub-hosted runners in a private repository the gate job bills its own minute on every event.

## Findings check

To see on the pull request's checks whether anything the review found is still open, set
`findings-check` and give the job `statuses: write`:

```yaml
permissions:
  contents: read
  pull-requests: write
  statuses: write
steps:
  - uses: xmartlabs/agent-skills/actions/tribunal@tribunal-action-v1
    with:
      claude-token: ${{ secrets.CLAUDE_CODE_OAUTH_TOKEN }}
      findings-check: inform # or enforce
```

After a review posts, the action sets a "Tribunal findings" commit status on the reviewed commit.
It counts the critical findings as blocking and the important ones as should fix; nits do not
count. An earlier review's finding that this review re-checked and found still open counts too,
with its own severity. The status's description gives the counts, and its link opens the run,
whose job summary lists each open finding and whether it comes from this review or an earlier one.

| | No finding open | Only should-fix findings open | Blocking findings open | Findings could not be counted |
| --- | --- | --- | --- | --- |
| `inform` | success | success, "… open (not enforced)" | success, "… open (not enforced)" | error |
| `enforce` | success | success, "… (should fix does not block)" | failure | error |

A branch rule can require the status once you trust it, with `enforce`. It is never green without
a count. The `blocking` and `should-fix` outputs carry the same counts for later steps.

It is a commit status rather than a check run because GitHub files a check run created with the
job's token under whichever workflow it picks, so it shows on the pull request inside another
workflow's group. A status shows under its own name.

- The status is on the commit the review read. A push makes a new head with no status until the
  next review.
- Without `statuses: write` the review still posts, and the job summary names the missing
  permission. The job does not fail.
- With `findings-check: off`, the default, the action sets no status and makes no extra calls.

## Select a Tribunal version

The action version and Tribunal version are separate. By default `tribunal-version: bundled`
uses the plugin snapshot tested with that action ref. To select another supported snapshot:

```yaml
with:
  claude-token: ${{ secrets.CLAUDE_CODE_OAUTH_TOKEN }}
  tribunal-version: latest # or an exact x.y.z version; bundled is the default
```

[The release notes](RELEASES.md) say which Tribunal version each action tag bundles.

An exact version selects `tribunal/v<version>`. `latest` finds the highest supported stable
Tribunal freeze, not the repository's global latest release, and excludes prereleases and other
tools. The action resolves it once to a commit, loads Tribunal from that same snapshot, and
verifies the binary against that snapshot's checksum. The summary identifies the
plugin version, source commit, and binary tag. A missing or incompatible selection fails rather
than silently using another version.

Use `bundled` or an exact version for reproducibility. `latest` can change model behavior and
cost without a workflow edit. `model`, `effort` and `concurrency` are optional: empty values
inherit the selected engine's defaults. Invalid settings fail before model dispatch; no input is evaluated
as a shell fragment.

## Verdicts

```yaml
with:
  claude-token: ${{ secrets.CLAUDE_CODE_OAUTH_TOKEN }}
  verdict: suggested
  # model: <Claude model available to your account>
  # concurrency: '4'
```

The engine's verdict is a change request when a critical finding is open, and a comment
otherwise. It never approves.

- `comment` (the default) always posts a comment, so the action never changes the review state.
- `suggested` posts the engine's verdict, so a critical finding holds the merge where your
  branch rules require reviews to pass.
- `no-approve` posts the engine's verdict too, and when a later review no longer asks for
  changes, the action dismisses its own earlier change requests, so a fixed pull request is not
  left blocked. A dismissal that fails is logged and the job goes on. A person's reviews are never
  touched.

## Re-reviews

Every review looks for the newest earlier review the action posted on the pull request (one that
carries the engine's hidden marker, so reviews from before the plain reviewer do not count). When
it finds one, the new review re-checks the critical and important findings from it (up to 20; any beyond that
are listed as not checked) against the new head and reports which are fixed and which are still open, next to the new findings. The action
tells the engine which login posted that review: the `github-token` user when the token can read
it, else `github-actions[bot]`.

For automatic re-reviews, add `synchronize` to your workflow events and set `once: 'false'`. For
workflows listening to `synchronize`, use [the separate gate job](#decide-in-a-separate-job) to
avoid cancelling a running review for an event that would be skipped, and give both actions the
same gate inputs. Keep `once: 'true'` if you prefer one automatic review per pull request and
label-triggered re-reviews instead.

The action checks the event's head before the review and the head the engine read afterwards. If
someone pushes in between, the action refuses to post for the wrong commit.

## Needs a person

When the repository's `.claude/review-profile.json` (read at the base branch) lists `riskPaths`,
each review also says whether a person should look at the pull request. It does when a changed
file matches one of those patterns, or when a re-review could not verify an earlier critical or
important finding. The reasons appear in the review under the verdict and in the job summary;
the verdict does not change. `needs-human-label` keeps a label in step with it, and the
`needs-human` output carries it to later steps. Without `riskPaths` nothing is said and the label
is left alone.

```json
{
  "riskPaths": [
    {"focus": "security", "pattern": "auth|session|permission"},
    {"focus": "billing", "pattern": "(^|/)billing/"}
  ]
}
```

Patterns are regular expressions matched against the file path, ignoring case.

## Troubleshooting

| What you see | Why | What to do |
| --- | --- | --- |
| Nothing happens when you add the label | The workflow is not on the pull request's branch yet, or the pull request has merge conflicts (GitHub does not run `pull_request` workflows then) | Merge the workflow first; resolve the conflicts; add the label again |
| The summary says "not posted: NOT POSTED: …" | The post was refused, for example because someone pushed during the review (the head moved) | Add the label again |
| The summary says "part(s) failed" | A reviewer of one part returned nothing, so the report is incomplete | Add the label again |
| The summary says "the action's setup failed before the review started" | Downloading the binary or installing the tools failed | Open the run log |
| No review at all, the run shows as cancelled | A newer label request replaced it, or the job hit `timeout-minutes` | Check the newer run, or raise the timeout for very large pull requests |
| The run is skipped | A fork pull request, or no Claude credential reached the job | Use a branch of the repository; check the secret's name and access |

The run record (which holds the report) and the logs are attached to each run as the
`tribunal-pr-<number>-<attempt>` artifact (`upload-transcripts: true` uploads every model call's
transcript as a second artifact, `tribunal-pr-<number>-<attempt>-transcripts`). A public repository gets none of these, and its job log has no review output (see
Security).

## Inputs

| Input | Default | Meaning |
| --- | --- | --- |
| `claude-token` | empty | Claude Code OAuth token (subscription). This or `anthropic-api-key` is required. |
| `anthropic-api-key` | empty | Anthropic API key (billed per use). Wins over `claude-token` when both are set. |
| `github-token` | `github.token` | Reads the pull request and posts the review (`pull-requests: write`). |
| `label` | `tribunal` | Adding this label forces a review (ignores `drafts`, `paths` and `once`); another label skips. It is removed at the end. |
| `paths` | empty | Review only when a changed file matches one of these globs, one per line (`*` also crosses `/`, `!` excludes). Empty reviews any change. |
| `once` | `true` | Skip a pull request the action already reviewed (a review of its own with tribunal's footer). |
| `drafts` | `false` | Also review draft pull requests. |
| `needs-human-label` | empty | Label to add while the review says a person should look at the pull request, and to remove when it does not. It only acts when the profile lists `riskPaths` (see [Needs a person](#needs-a-person)). Must differ from `label`. |
| `tribunal-version` | `bundled` | Use the action's tested snapshot, `latest`, or a stable exact version starting at `115.2.0`. |
| `verdict` | `comment` | `comment`, `suggested` (the engine's verdict: request changes when a critical finding is open, else comment) or `no-approve` (the same, and dismisses the action's earlier change requests once a review no longer asks for changes). See [Verdicts](#verdicts). |
| `model` | empty | Override the Claude model; empty inherits the engine's default. |
| `effort` | empty | `low`, `medium`, `high`, or `max`; empty inherits the engine's default. |
| `concurrency` | empty | Positive integer: maximum reviewers running at once. |
| `findings-check` | `off` | `off`, `inform` or `enforce`: set a "Tribunal findings" commit status with the count of open blocking (critical) and should-fix (important) findings; `enforce` fails it only on a blocking one. Needs `statuses: write`. See [Findings check](#findings-check). |
| `upload-run` | `true` | Upload the run record and the logs as an artifact (14 days). Never on a public repository (see Security). |
| `upload-transcripts` | `false` | Also upload every model dispatch's transcript. Never on a public repository (see Security). |

## Outputs

| Output | Meaning |
| --- | --- |
| `posted` | `true` when the review was posted. |
| `blocking` | Open blocking (critical) findings after the review, earlier ones still open included. Empty when `findings-check` is `off` or they could not be counted. |
| `should-fix` | Open should-fix (important) findings after the review. Empty in the same cases. |
| `needs-human` | `true` when the review says a person should look at the pull request, `false` when it does not, empty when no review ran or the profile lists no `riskPaths`. |

## Runner requirements

Linux x64 with `bash`, `git`, `curl`, `tar`, `sha256sum` and Python 3.9 or newer
(`python3`), which GitHub-hosted Ubuntu runners have. When the runner has no `npm` (some self-hosted ones), the action sets up
Node 24 with `actions/setup-node` first. The action downloads the Tribunal binary pinned by the
selected plugin snapshot and checks its SHA-256, and installs the Claude CLI (and `gh` when missing)
into the job's temporary directory; a `gh` already on the runner is used when it is 2.60 or newer.
The Claude CLI version is pinned by the action, not by the selected Tribunal version, so a `latest`
or exact `tribunal-version` runs with the CLI this action release was tested with.
Everything the run writes stays in that directory, so
self-hosted runners that share a host do not see each other's files.

## Cost

Every model call is billed to the credential you give it. A small pull request takes a few
minutes; a large one can take over an hour. The post's footer shows how many reviewers ran and
what the run cost.

## Security

The review's model calls run shell commands in a checkout of the pull request with `github-token`
and the Claude credential in their environment, and they read the pull request's text. Run it on
same-repository pull requests whose code you would run with those tokens. Transcripts keep that
tool output verbatim and workflow artifacts are not masked, which is why `upload-transcripts` is
off by default.

On a public repository, or when the event does not say the repository is private, the action
publishes nothing the review produced beyond the review it posts. It uploads no artifacts (run
record, report, logs or transcripts, whatever `upload-run` and `upload-transcripts` say), leaves
the report and the findings table out of the job summary, and keeps the engine's output out of
the job log. Anyone signed in can read a public repository's artifacts, summaries and logs, and
the run record and report quote code.

When neither the base nor the default branch has a profile, the pull request's own copy is used,
so the pull request that adds it is reviewed under its own rules. Merge the profile first if that
matters to you.

## Maintaining this action

The [CI-parity SDD documents](docs/ci-parity/proposal.md) record how the action was first
designed, for the retired lens engine. Only the version resolution, trust boundaries and head
checks still apply; their inputs table, baselines, Codex, panels and generic profiles do not. [Release notes](RELEASES.md) track preparation separately from publication.
