# Giving a project its rules

Tribunal reviews any repository without setup. To give its reviewers the
project's own rules, add two files to the repository being reviewed:

| File in the reviewed repo | What it holds |
|---|---|
| `.claude/review-profile.json` | `projectRules`: the path of the rules file |
| `.claude/review-rules.md` | The rules, in plain Markdown |

## Files here

| File | Copy it to |
|---|---|
| [`review-profile.json`](review-profile.json) | `.claude/review-profile.json` |
| [`review-rules.md`](review-rules.md) | `.claude/review-rules.md` |
| [`corpus-entry.schema.json`](corpus-entry.schema.json) | Nothing: the JSON Schema of a corpus entry, compiled into the binary ([Building a corpus](../docs/corpus/README.md)) |

## Steps

1. **Copy both files.** Keep `projectRules` pointing at the rules file, a path
   inside the repository (no leading `/`, no `..`).
2. **Write the rules.** Replace every `<PLACEHOLDER>` in `review-rules.md`. The
   whole file is added to every reviewer's prompt, up to 40,000 characters, so
   keep it to what a reviewer of this repository needs.
3. **Try them before committing.** From a checkout of the repository:

   ```
   /tribunal:review-pr 1234 --repo acme/web-app --rules .claude/review-rules.md --no-post
   ```

   `--rules` reads the file from disk instead of the base branch.
4. **Commit both files to the base branch.** Tribunal reads them at the pull
   request's base branch, so a pull request cannot change the rules it is
   reviewed under, and a pull request into a branch that lacks them is
   reviewed with no rules. The run's log says which rules file it read, or why
   it read none.

Other fields in a profile are ignored, so a profile written for an earlier
version of tribunal still works as long as it has `projectRules`.
