# The metrics row

Every `tribunal review` run that gets as far as its findings appends one JSON
line to `metrics.jsonl` in the data directory (`~/.claude/tribunal-data`, or
`TRIBUNAL_DATA_DIR`). The row is built by `metrics_row` in
`rust/crates/tribunal-pipeline/src/plain_report.rs`. The run's own JSON (`--out`)
holds everything the row summarises, finding by finding.

| Field | Type | Meaning |
|---|---|---|
| `at` | string | When the row was written, ISO 8601 in UTC |
| `engine` | string | `"plain-parts"`. Rows without it, or with another value, were written by earlier engines and have another shape |
| `engineVersion` | string | The binary's version and engine id, as `tribunal --version` prints them |
| `repo` | string | `owner/name`. For a local run, the repository directory's name |
| `pr` | string | The pull request number, or `"local"` for a `review --local` run |
| `local` | bool | Present and `true` only on a `review --local` run, which reviewed a working tree and has no pull request. Leave these rows out of per-PR and per-repository counts |
| `headSha` | string | The commit reviewed |
| `model` | string | The reviewers' model |
| `verdict` | string | `REQUEST_CHANGES` or `COMMENT`, the run's own verdict |
| `posted` | bool | Whether `review --post` posted it. A later `tribunal post` does not change the row |
| `parts` | number | How many reviewers the diff was split among |
| `changedLines` | number | Added and removed lines in the whole diff, files left out included |
| `findings` | object | `{critical, important, nit}`: findings of this run by severity |
| `preExisting` | number | Findings labelled as being on code the pull request did not change |
| `newlyCalled` | number | Findings on unchanged lines that were not labelled, because the pull request newly calls that code |
| `rereview` | object or null | With `--prior`: `{priorSha, fixed, stillOpen, moot, verified}`, the earlier review's commit, how many of its findings ended in each state, and how many `finding-verifier` dispatches ran |
| `failedParts` | number | Parts whose reviewer returned no findings. Above 0, the run is incomplete |
| `costUsd` | number | The list price of every model call of the run, reviewers and verifiers |
