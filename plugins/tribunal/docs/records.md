# Tribunal: what it records

Back to the [Tribunal README](../README.md).

A review writes these files. `$TMPDIR` is the system's temporary directory, and
the data directory is `~/.claude/tribunal-data` unless `TRIBUNAL_DATA_DIR` names
another.

| File | What it holds |
|---|---|
| `$TMPDIR/tribunal-plain-run-<pr>.json` (or `--out`) | The whole run: the parts, the files left out, every finding, the re-review, the report, the verdict, the log lines, each dispatch's cost, turns and tokens, and the total cost |
| `$TMPDIR/tribunal-plain-report-<pr>.md` | The report as Markdown |
| `$TMPDIR/tribunal-transcripts-<pr>-<time>/` | The event stream of every model call |
| `<data dir>/metrics.jsonl` | One row per run, appended when the run ends |

The run's JSON is what `tribunal post --from` and `tribunal review --prior
<run.json>` read. The row in `metrics.jsonl` is a summary, marked
`"engine": "plain-parts"`: the commit, the model, the verdict, the finding
counts by severity, the re-review's counts, failed parts and cost. Its fields
are listed in
[`skills/review-pr/references/metrics-schema.md`](../skills/review-pr/references/metrics-schema.md).
A run that fails before it has findings writes no row.

The data directory lives outside the plugin on purpose: updates replace the
plugin directory, and the rows cannot be rebuilt.

`tribunal compare` is for the A/B of an edit: it takes two files of observations
you produce and says whether the difference is outside the run-to-run noise
([format and reading](compare.md)).
