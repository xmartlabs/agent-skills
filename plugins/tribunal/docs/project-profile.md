# Tribunal: the project profile

Back to the [Tribunal README](../README.md).

A repository needs no setup to be reviewed. The profile,
`.claude/review-profile.json` in the reviewed repository, is optional and has
two fields the engine reads: `riskPaths`, the paths where a person should look
at every pull request that touches them, and `dependencySources`, for Python
repositories whose lockfile or package names the automatic lookup does not
find ([Dependency sources](#dependency-sources)).

```json
{
  "riskPaths": [
    {"focus": "payments", "pattern": "(^|/)(billing|payments?)/"},
    {"focus": "migration", "pattern": "^prisma/migrations/"},
    "auth|session|permission"
  ]
}
```

Any other field is accepted and ignored, so a profile written for an earlier
version still works.

## How it is read

- The profile is read at the pull request's base branch, through `gh`, so a
  pull request cannot change what it is reviewed under.
- Each entry is a regular expression, alone or as `pattern` with an optional
  `focus` that names the area in the report. It is matched against each
  changed file's path, ignoring case.
- A pattern that does not compile is skipped. A missing or unreadable profile
  means no `riskPaths`, not a failed review. Each case leaves one line in the
  run's log (`logs` in the run's JSON).

## Needs a person

With `riskPaths` set, the run carries `needsHuman`: `raised`, and the reasons.
It is raised when:

- a changed file matches a pattern (`risk-path-touched`), or
- a re-review could not verify an earlier critical or important finding: the
  verifier could not tell, or the finding was past the 20 a run verifies
  (`prior-unverified`).

The reasons are listed in the report under the verdict. Without `riskPaths`,
`needsHuman` is `null` and the report says nothing. The
[Action](../../../actions/tribunal/README.md) can keep a label in step with it
(`needs-human-label`) and set a commit status that waits for an approval
(`human-review-check`).

## What it does not do

`riskPaths` does not change what the reviewers look at or find: they never see
it, it costs no model call, and it never changes the verdict. It only says
where a person should look. In the lens pipeline before 116.0.0 the same
patterns forced extra lenses, and that measured no gain in what was found
(measurements LOG, 2026-11-13 and 2026-11-30).

Keep the patterns narrow. With the broad patterns of the profiles it was first
used with (any path mentioning auth, invoice, upload or token), it was raised
on 33 of 49 production runs; a flag on two of every three pull requests tells
a reviewer little. Name the few areas where a mistake is expensive.

## Repository rules are not read

Tribunal 116.0.0 no longer reads a rules file (`projectRules`,
`.claude/review-rules.md`, `--rules`). Measured on 18 pull requests with the
rules each repository had at the time, the rules added real but minor
findings, found no more important defects, and cost 18% more. The flag is
accepted and ignored, so older callers keep working. The reviewer agents a
person dispatches directly (`code-review-expert` and the others) still read a
repository's `CLAUDE.md` and `.claude/review-rules.md` when they exist.

## Dependency sources

With no setup, a review of a Python repository fetches the source of the
packages the pull request imports, from a `uv.lock` or `requirements.txt` at
the root (the plugin README, "Python package source", has the details). Name
them in the profile when the lockfile lives elsewhere, or when a package's
import name differs from its name:

```json
{
  "dependencySources": {
    "lockfile": "backend/uv.lock",
    "packages": ["pyyaml", "huaweicloudsdk*"]
  }
}
```

`lockfile` is a `uv.lock` or a pip requirements file (`.txt`) inside the
repository; `packages` are names or globs. When the field is present, only the
packages it names are fetched, imported or not. Like `riskPaths`, it is read at
the base branch. A malformed field is a warning, and the review runs without
it. For Node projects, `--node-modules` lends the reviewers an installed
`node_modules` (see the plugin README, "Use").
