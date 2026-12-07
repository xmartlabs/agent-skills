# Tribunal: what it costs

Back to the [Tribunal README](../README.md).

## What it costs

Measured on recorded runs, not estimated, except where a line says so. The
dollar figures are the list price of the tokens a run used. On a subscription
that is what the run takes from your usage limit, not a bill.

### A review on the current release, 115.13.0

113 reviews on 115.13.0, 2026-11-30 to 2026-12-05, of TypeScript backend,
frontend, email template and infrastructure repositories and of this
repository. Scenario questions were on, the refutation panel off, and cache
writes lasted 5 minutes. These runs used the methodology lenses: the
`--lens-mode auto` default that came after 115.13.0, with one plain lens on a
PR of up to 400 changed lines, is not measured here.

The reasoning effort moved the cost more than anything else, so the runs are
split by it. The effort high group is 42 full reviews run from a laptop with
`--effort high`. The no effort group is 45 full reviews by a review bot on a
server that sets no effort (`effort` is empty in its metrics rows). The two
groups also ran on different machines, so the gap between them is an
observation, not a measured effect of the effort alone.

Effort high:

| PR size | Runs | Cost, median | Cost, p90 | Wall clock, median | Wall clock, max |
|---|---|---|---|---|---|
| 1 to 7 files | 13 | US$0.82 | US$1.15 | 4.1 min | 11.6 min |
| 8 to 25 files | 24 | US$1.59 | US$2.68 | 6.6 min | 13.9 min |
| More than 25 files | 5 | US$2.56 | US$3.69 | 13.8 min | 27.8 min |
| All | 42 | US$1.33 | US$2.61 | 5.9 min | 27.8 min |

No effort set:

| PR size | Runs | Cost, median | Cost, p90 | Wall clock, median | Wall clock, max |
|---|---|---|---|---|---|
| 1 to 7 files | 17 | US$0.46 | US$0.78 | 1.3 min | 2.1 min |
| 8 to 25 files | 26 | US$0.60 | US$0.87 | 1.7 min | 3.4 min |
| More than 25 files | 2 | US$2.47 | US$2.57 | 4.9 min | 5.3 min |
| All | 45 | US$0.58 | US$0.90 | 1.6 min | 5.3 min |

At effort high the question generator also asked more questions, a median of
27.5 a run against 17. The most expensive full review cost US$3.96, at
effort high, on 16 files and 488 changed lines.

An incremental re-review, which reviews only what changed since tribunal's
last review, cost a median of US$0.69 (p90 US$0.83) and took 1.7 minutes in
23 runs with no effort set. The 3 at effort high had a median of US$1.44, too few
to read much into.

Where the money of the 87 full reviews went: the lenses 32%, the question
generator 19%, the question answers 17%, the completeness critic 13%, the
cache warm-up 9%, the report 5%, the question ranking 4%, the rest 1%.

Use `--preflight` when you want the plan without the bill. On the Rust engine,
`tribunal cost` shows where the money of past runs went, by agent kind and
lens, for one repo or all of them.

## Earlier measurements

These were taken on older builds. They explain how the cost got to where it is.

### A normal review, before scenario questions

57 reviews on the Rust engine, 2026-10-31 to 2026-11-06, with the refutation
panel on, as it was then:

| PR size | Runs | Cost, median | Cost, p90 | Wall clock, median | Wall clock, max |
|---|---|---|---|---|---|
| Re-review with nothing new | 6 | US$0.27 | US$0.35 | 1.0 min | 1.5 min |
| 1 to 7 files | 42 | US$0.85 | US$3.98 | 2.4 min | 7.5 min |
| 8 to 25 files | 9 | US$1.52 | US$2.19 | 3.1 min | 4.5 min |

Files are a loose guide to size: the most expensive of these runs, US$7.25,
touched 7 files or fewer, and churn matters as much as the file count.

Where a normal run's money goes: the lenses about half, the refutation panel
about a quarter, the completeness critic about a sixth, the report the rest.
By token type, writing the prompt cache was 55 to 64% of the cost.

### What changed after those runs

- The refutation panel is off by default. It was about a quarter of a normal
  run and killed about 3% of what it saw.
- Each model call keeps its prompt cache for 5 minutes instead of 1 hour, which
  costs less to write. On a measured run that was about 19% less, net of the
  cache that expired between stages.

Together they should take roughly 40% off a normal review. That figure is an
estimate from the two parts, measured separately, not from a run with both.

### With scenario questions (the default since 2026-11-09)

With everything as it now ships (one generator dispatch, no panel, 5-minute
cache writes), 4 backend pull requests of 4 to 22 files, one run each way:
with questions a run cost a mean of US$2.87 against US$1.67 without (1.72
times, interval 1.59 to 1.95), from US$1.31 against US$0.79 on the smallest
to US$5.65 against US$3.58 on the largest. It took 9 to 22 minutes against 3
to 6. Most of the extra time is the answers: each is a Haiku dispatch that
reads code for 12 to 25 tool turns, 1 to 3 minutes, and at most 8 ran at once.
One run with `--concurrency 16` answered 22 questions in 201 seconds, where
17 had taken 252 at 8, so the answers now run at twice the concurrency of the
rest (16 by default).

The earlier measurement:

On 8 backend pull requests of 4 to 24 files, with three generator samples and
no panel, a run cost a median of US$3.67 (US$2.53 to US$8.24), about 1.9 times
a normal review of the same pull requests with the panel on. It took a median
of 13 minutes of wall clock, against 3, and up to 23. The three generator
dispatches were about a quarter of the cost and the 37 or so answer dispatches
another quarter. One generator dispatch writing three passes, the recommended
setting now, made the question stage 46% cheaper on four of those pull
requests, finding as many of the labelled defects (10 of 20 each). The 5-minute cache applies on top.
