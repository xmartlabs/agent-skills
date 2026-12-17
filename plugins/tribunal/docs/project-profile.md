# Tribunal: the project profile

Back to the [Tribunal README](../README.md).

A repository needs no setup to be reviewed. The profile,
`.claude/review-profile.json` in the reviewed repository, is optional and has
two fields the engine reads:

- `riskPaths`: the paths where a person should look at every pull request that
  touches them;
- `reviewPaths`: paths that look generated but are written by hand, so the
  reviewers read them (see [Files the reviewers skip](#files-the-reviewers-skip)).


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

## Files the reviewers skip

The reviewers do not read files that are rarely written by hand. The run lists
them under `leftOut`, and the report lists them at its end:

- binary files, images (`.png`, `.jpg`, `.svg`), lock files (`*.lock`,
  `package-lock.json`, `pnpm-lock.yaml`, `npm-shrinkwrap.json`, `go.sum`),
  snapshots (`.snap`), source maps, minified files and protobuf output
  (`.pb.go`, `_pb2.py`);
- files named `*.generated.*`;
- every file under a folder named `dist`, `generated`, `__generated__` or
  `node_modules`, at any depth.

The folder rule goes by the name alone. Some repositories keep files written
by hand in a folder called `generated`: a Terraform repository whose resources
were imported once with terraformer into `infra/stacks/<stack>/generated/`,
and edited by hand since, is one. List those paths under `reviewPaths`:

```json
{
  "reviewPaths": ["^infra/stacks/[^/]+/generated/"]
}
```

Each entry is a regular expression, matched against the changed file's path
ignoring case, as in `riskPaths`. A file that matches is reviewed like any
other. Binary files stay out even when they match. An entry that is not a
string, or does not compile, is skipped with a line in the log. Like the rest
of the profile, `reviewPaths` is read at the base branch, so a pull request
cannot change which of its own files are reviewed.

### When nothing is reviewed

When every changed file is left out, no reviewer runs. The verdict then reads
"nothing was reviewed" instead of "nothing blocks", and `needsHuman` is raised
with the `nothing-reviewed` signal, whether the profile lists `riskPaths` or
not. If those files are written by hand, add them to `reviewPaths`.

### Example: a Terraform repository

A profile for an infrastructure repository that keeps imported resources in
`generated` folders, flags changes to production and to access control, and
has the imported files reviewed:

```json
{
  "riskPaths": [
    {"focus": "security", "pattern": "(^|/)iam/|security_group"},
    {"focus": "production", "pattern": "^infra/stacks/prod/"}
  ],
  "reviewPaths": ["^infra/stacks/[^/]+/generated/"]
}
```

Without `reviewPaths`, a pull request that only changes
`infra/stacks/prod/generated/aws/database.tf` gets no reviewer and
the verdict "nothing was reviewed". With it, the file is reviewed, and the
`production` risk path still asks for a person.

## Needs a person

The run carries `needsHuman`, `raised` and the reasons, when the profile lists
`riskPaths` or when nothing was reviewed. It is raised when:

- every changed file was left out, so no reviewer read the pull request
  (`nothing-reviewed`); this one is raised with or without `riskPaths`;
- a changed file matches a `riskPaths` pattern (`risk-path-touched`), or
- a re-review could not verify an earlier critical or important finding: the
  verifier could not tell, or the finding was past the 20 a run verifies
  (`prior-unverified`).

The reasons are listed in the report under the verdict. Without `riskPaths`,
and with something reviewed, `needsHuman` is `null` and the report says
nothing. The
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
accepted and ignored, so older callers keep working.

## Dependency sources are not read

Tribunal 115.13.0 could fetch the pure-Python wheels of the packages a
profile's `dependencySources` named, at the versions its lockfile pinned, for
the reviewers to read. Since 116.0.0 that field is ignored like every field
other than `riskPaths` and `reviewPaths`, and nothing is fetched. For Node projects,
`--node-modules` lends the reviewers an installed `node_modules` (see the
plugin README, "Use").
