# Tribunal: the project profile

Back to the [Tribunal README](../README.md).

A repository can give tribunal's reviewers its own review rules. The profile,
`.claude/review-profile.json` in the reviewed repository, says where they are:

```json
{
  "projectRules": ".claude/review-rules.md"
}
```

`projectRules` is the only field the engine reads. Any other field is accepted
and ignored, so a profile written for an earlier version still works.

## How the rules are read

- Both files are read at the pull request's base branch, through `gh`, so a
  pull request cannot change the rules it is reviewed under. A branch that has
  no profile, or a profile that names no rules file, means a review with no
  rules.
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
