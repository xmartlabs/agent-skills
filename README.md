# Agent Skills

A collection of general-purpose skills used at Xmartlabs to support everyday work with AI agents.

## Skills

| Skill | What it does |
| --- | --- |
| [`pr-evidence`](skills/pr-evidence) | Captures visual evidence (screenshot, GIF, rendered email) of a UI change against a local/test instance and posts it on the PR. See its [README](skills/pr-evidence/README.md). |
| [`release-notes`](skills/release-notes) | Aggregates merged PRs in a range into release notes that embed their already-captured evidence. |

## Install

Works with any [Agent Skills](https://agentskills.io) harness (Claude Code, Codex, OpenCode, Cursor, Copilot, …):

```bash
npx skills add xmartlabs/agent-skills --skill pr-evidence --skill release-notes
```

## Use in CI

Two of the tools run as GitHub Actions in any repository, from any organization: one workflow
file, one secret with a Claude credential, and a label. Both follow the same rules: your
workflow's `on:` picks the events, the label forces a run, and `paths`, `once` and `drafts` decide
the rest. Each action's README has the setup, step by step, and what to do when something does
not work.

| Action | What it does |
| --- | --- |
| [`actions/pr-evidence`](actions/pr-evidence) | Runs the `pr-evidence` skill with Claude on pull requests that change UI, once each by default, and posts the evidence on it. See its [README](actions/pr-evidence/README.md). |
| [`actions/tribunal`](actions/tribunal) | Runs the tribunal review on a pull request, once by default, or again when it gets the `tribunal` label, and posts it as a comment review. See its [README](actions/tribunal/README.md). |

Each action runs its tool at its own ref, so `@pr-evidence-v1` pins the skill and the action
together, and `@tribunal-action-v1` the plugin, its binary and the action. Those tags move with
every compatible release; full tags such as `@tribunal-action-v1.0.1` never move.

## Tests

```bash
bash tests/run-all.sh
```

## Claude Code plugins

This repository is also a Claude Code plugin marketplace named `xmartlabs`.

| Plugin | What it does |
| --- | --- |
| [`tribunal`](plugins/tribunal) | PR review. The diff is split into parts, a reviewer reads each one with the PR's description and discussion, and a later review re-checks what the earlier one raised. See its [README](plugins/tribunal/README.md) for setup and security. |
| [`homosapiens`](plugins/homosapiens) | Rewrites text so it does not read as AI-generated, without changing what it says. |

Tribunal requires `gh` (authenticated), `git` and `claude`.

```
/plugin marketplace add xmartlabs/agent-skills
/plugin install tribunal@xmartlabs
/reload-plugins
```

Tribunal needs no other plugin. To install homosapiens as well, run
`/plugin install homosapiens@xmartlabs` before `/reload-plugins`.

On seven pull requests of a private TypeScript codebase, judged blind by Claude
Opus, tribunal found more than twice as many distinct important defects per run as
Claude Code's `/code-review` on Sonnet, at 2.6 times its cost, and on Fable, at
about two thirds of its cost. On three large public Python pull requests,
judged by Claude Sonnet, it found about twice as many as `/code-review` on
Sonnet, at about five times its cost. The numbers and their
limits are in [its README](plugins/tribunal/README.md#how-it-compares-with-code-review).

Tribunal reviews any repository without setup. A repository can give it its own
review rules with two files on its base branch ([details](plugins/tribunal/templates/README.md)).
Its reviewers run shell commands while they read the PR and send the code to
the model provider, so read [its Security section](plugins/tribunal/README.md#security)
before pointing it at a pull request from someone you do not trust.

Third-party marketplaces have auto-update off by default. To turn it on:
`/plugin`, then **Marketplaces**, select `xmartlabs`, then **Enable
auto-update**. To update by hand, run `/plugin marketplace update xmartlabs`,
then `/reload-plugins`.

Each plugin keeps its docs, tests and release tooling in its own directory.
