# Tribunal: the project profile

Back to the [Tribunal README](../README.md).

A repository can give tribunal's reviewers its own review rules in
`.claude/review-rules.md`. The profile, `.claude/review-profile.json`, is
optional: it can put the rules in another file,

```json
{
  "projectRules": ".claude/review-rules.md"
}
```

and it can list `riskPaths` (see [Needs a person](#needs-a-person)). The
engine reads those two fields. Any other field is accepted and
ignored, so a profile written for an earlier version still works.

## How the rules are read

- Both files are read at the pull request's base branch, through `gh`, so a
  pull request cannot change the rules it is reviewed under. Without a profile,
  or with one that names no rules file, the engine reads
  `.claude/review-rules.md`; when that is missing too, the review has no rules.
- `projectRules` must be a path inside the repository: not empty, no leading
  `/`, no `\`, and no empty or `..` segment. Any other value is ignored.
- A missing or unreadable rules file means no rules, not a failed review.
- Every case above leaves one line in the run's log (`logs` in the run's JSON),
  naming the file read and the branch, or why none was.

## What reviewers do with them

The file's text, trimmed and cut at 40,000 characters, is added to every
reviewer's prompt, after a sentence saying the repository's maintainers wrote
these rules, that a change should be held to the ones that apply, and that a
finding should name the rule it rests on. The text is used as it is: there is
no slot or block syntax, and comments in it reach the reviewers too.

## Trying rules before they land

`tribunal review --rules <file>` (or `/tribunal:review-pr <n> --rules <file>`)
reads the rules from a local file instead of the base branch, and skips the
profile. Use it with `--no-post` to see what a draft of the rules changes.

The templates to start from are in [`templates/`](../templates/README.md).

## Needs a person

`riskPaths` lists the paths where a person should look at every pull request
that touches them:

```json
{
  "projectRules": ".claude/review-rules.md",
  "riskPaths": [
    {"focus": "security", "pattern": "auth|session|permission"},
    "^prisma/migrations/"
  ]
}
```

Each entry is a regular expression, alone or as `pattern` with an optional
`focus` that names the area in the report. It is matched against each changed
file's path, ignoring case. A pattern that does not compile is skipped with a
line in the run's log.

With `riskPaths` set, the run carries `needsHuman`: `raised`, and the reasons.
It is raised when a changed file matches, or when a re-review could not
verify an earlier critical or important finding (the verifier could not tell,
or the finding was past the 20 a run verifies). The reasons are listed in the
report under the verdict, which they never change. The Action can keep a label
in step with it (`needs-human-label`). Without `riskPaths`, `needsHuman` is
`null` and the report says nothing.
