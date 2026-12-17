# Templates

Tribunal reviews any repository without setup.

| File | Copy it to |
|---|---|
| [`review-profile.json`](review-profile.json) | `.claude/review-profile.json`, to list `riskPaths`, the paths where a person should look at every pull request that touches them, and, when needed, `reviewPaths`, hand-written files in folders that look generated ([the project profile](../docs/project-profile.md)) |
| [`corpus-entry.schema.json`](corpus-entry.schema.json) | Nothing: the JSON Schema of a corpus entry, compiled into the binary ([Building a corpus](../docs/corpus/README.md)) |

Replace each `<PLACEHOLDER>` and commit the profile to the base branch:
tribunal reads it there, so a pull request cannot change it.
