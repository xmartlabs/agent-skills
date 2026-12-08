<!--
Review rules for this repo, read by the tribunal review plugin.
Copy this file to `.claude/review-rules.md` in the repo being reviewed, and name
that path in `projectRules` of its `.claude/review-profile.json`.

The whole file, this comment included, is added to every reviewer's prompt,
up to 40,000 characters. Reviewers are asked to hold a change to the rules
that apply to it and to name the rule in the finding. Tribunal reads this file
at the pull request's base branch, so a pull request cannot change the rules it
is reviewed under.

Write what a new reviewer of this repo would not know: the stack, the
mistakes the team keeps making, the conventions a change must keep. Start
short, run a few reviews, and add a rule when a review misses something this
repo's own incidents taught you. Replace every <PLACEHOLDER>.
-->

# Review rules for <PROJECT>

<PROJECT> is <WHAT IT IS> written in <STACK>.

## Traps

- **<Trap name>:** <what the code must do, and what to flag when it does not>.
- **<Trap name>:** <...>.

## Conventions

- <A convention a change must keep, and where it applies>.
