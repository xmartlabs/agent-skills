# tribunal in Rust

The `tribunal` binary is the only engine. Judgement stays with the model, as
`claude -p` children on the operator's own login (no `--bare`); everything
else is Rust code in the same process. Much of the code was ported from the
Workflow and scripts that ran tribunal until v115; its differential tests keep
what those scripts printed as goldens.

## Subcommands

| Command | What it does |
|---|---|
| `tribunal review` (alias `review-plain`) | Reviews one pull request: fetch, split, one reviewer per part, the pre-existing label, the re-review, the report, the metrics row. `--post` posts it |
| `tribunal post --from <run.json>` | Posts a finished run on the commit it reviewed |
| `tribunal compare --a <file> --b <file>` | Compares two arms of an A/B ([docs/compare.md](../docs/compare.md)) |
| `tribunal corpus collect\|read` | Builds corpus candidates from a repository's review history ([docs/corpus](../docs/corpus/README.md)) |
| `tribunal --version` | The crate version and the engine id |

Subcommands of the earlier engine (`metrics`, `audit`, `cost`, `selfcheck` and
the rest) are refused as unknown.

## Crates

| Crate | What it holds |
|---|---|
| `tribunal-cli` | The binary: argument parsing, the progress lines on stderr, writing the run, the report and the metrics row, and posting (`src/main.rs`) |
| `tribunal-pipeline` | The review. `plain_parts.rs` fetches the PR, splits the diff into parts, leaves out light files (`is_light`), builds the reviewer prompt with the thread, reads `riskPaths` from the profile at the base branch (`repo_profile`, `needs_human.rs`) and runs the reviewers. `pre_existing.rs` labels findings on unchanged code. `plain_rereview.rs` reads the hidden marker of an earlier review and re-checks its findings with `finding-verifier` (prompt in `src/prompts/verify-prior.txt`, schema in `rust/schemas/prior-verification.schema.json`). `plain_report.rs` renders the report, the verdict, the footer and the metrics row. Also `corpus_read.rs` (`tribunal corpus read`) and `agent_def.rs`, which reads an agent definition under `agents/` |
| `tribunal-agent` | One model dispatch: `claude -p` as a managed child (own process group, a timeout that kills the group, the operator's login by default, the disk-walk rules on `Bash`) and a scripted `FakeAgent` for tests. `launch.rs` finds the `claude.exe` behind an npm `claude.cmd` on Windows |
| `tribunal-context` | Everything that touches the outside: every `gh`, `git` and child process goes through `exec::Tools`. `fetch_pr_context.rs` (the PR, its diff and thread), `head_worktree.rs` (the pinned clone), `post_review.rs` and `post_footer.rs` (posting), `ast_bindings.rs`, `blast_radius.rs`, `attention_facts.rs` and `import_adjacency.rs` (what a changed line refers to, which the pre-existing label reads), `js_engine.rs` and `typescript_fallback.rs` (an embedded QuickJS running TypeScript's parser where oxc cannot parse a file), `compare.rs`, `corpus/`, and the test stand-in for `gh`, `src/bin/tribunal-test-gh.rs` |
| `tribunal-core` | Pure functions with no I/O: `lang/` (what the engine knows about each language of the reviewed code), `js.rs` and the `js_ext` modules (JavaScript semantics the ported code keeps), and the remaining ported regions under `evidence/`, `lens/`, `profile/` and `report/` |

## Languages of the reviewed code

What the engine knows about a language without parsing it lives in
`crates/tribunal-core/src/lang/`: one `Language` value per language, listed in
`LANGUAGES`, with its source, test and declaration shapes and how a line
imports a module. TypeScript (with JavaScript) and Python are there. No other
code spells a source extension: `tribunal-core/tests/lang_extension_ratchet.rs`
fails when one appears outside `lang/`.

To add a language, add `crates/tribunal-core/src/lang/<name>.rs` with its
`Language` and unit tests, list it in `LANGUAGES`, and add its extensions to the
ratchet's `EXTENSIONS`.

## Tests

| Test | What it covers |
|---|---|
| Unit tests in each crate's `src/` | Most behaviour, the review's included: partition, light files, prompt, rules path, thread text, report, verdict, marker, re-review states |
| `tribunal-pipeline/tests/plain_profile_e2e.rs` | The profile and its `riskPaths` read at the base branch, through the compiled stand-in `gh` |
| `tribunal-pipeline/tests/corpus_read.rs` | `tribunal corpus read` with a scripted agent |
| `tribunal-cli/tests/subcommands.rs` | `post`, `compare` and `corpus` end to end through the binary, and the retired subcommands refused |
| `tribunal-agent/tests/claude_child.rs` | `ClaudeAgent` against a stand-in `claude`; `live_haiku_round_trip` calls the real CLI with `TRIBUNAL_LIVE=1` |
| `tribunal-context/tests/corpus_collect.rs` | `tribunal corpus collect` on git repositories built by the test |
| `tribunal-context/tests/shim.rs` | The stand-in `gh`, `tribunal-test-gh` |
| `tribunal-context/tests/parser_panic.rs`, `js_engine.rs`, `conventions_token_env.rs` | A parser panic costs one file; the embedded engine's `node:path`; `TRIBUNAL_CONVENTIONS_TOKEN` taken out of the environment before any child starts |
| `tribunal-core/tests/lang_extension_ratchet.rs` | No source extension outside `lang/` |
| `diff_*.rs`, `differential.rs`, `js_builtins.rs` | Ported code against what its script printed (below) |

### Goldens of the ported code

Each `diff_*.rs` test compares a port with what its JavaScript or bash printed
on the same inputs, generated cases and fixtures. The scripts are gone, so the
answers are read from the crate's `tests/goldens/`, and every golden is final:
a test's generators can change only in ways that keep the inputs its golden
recorded. A golden keeps the text or SHA-256 of every script and region it was
recorded from and each case's input, so an edited generator fails the test.
`tribunal-core`'s `common::oracle` only replays: a binary's
`tests/goldens/oracle/<name>.json` answers its calls, and a call it does not
hold fails the test. Node's own answers (`js_builtins.json`, `node-path.json`)
are goldens too, so no test runs `node`.

`oracle/region-oracle.mjs` and `oracle/span-oracle.mjs` recorded those goldens;
`TRIBUNAL_REGEN_GOLDENS=1 cargo test -p <crate> --test <name>` re-recorded one
while its script existed.

### How to declare one

When a change to ported code makes it print something its golden did not
record:

1. Find every `diff_*.rs` test that compares that code with its golden, run
   them, and read which comparisons fail. Search the tests for the function and
   its callers, and run the whole suite before you call the declaration done.
2. Leave the golden alone. Map the port's output back to what the script
   printed, then compare that: remove a field the script never wrote and
   assert its value, put changed text back, or rebuild the old decision from
   the new output (`diff_post_footer.rs` does the first two for the footer's
   version and lens-samples segments).
3. Check the declaration fires: assert that the new behaviour shows up in the
   generated cases. A mapping that never runs would hide a regression.
4. Add a witness: a named test with a fixed input that shows the new output
   and, through the same mapping, the old one
   (`engine_label_prints_a_semver_version_whole` in `diff_post_footer.rs`).
5. Keep the generators. A generator that produces other inputs than the
   golden recorded fails on replay.
6. Write `Declared difference:` in a comment where you make it, and name the
   witness. `git grep 'Declared difference'` lists them all.

New code outside the ports needs none of this: it is tested in Rust alone
(`../CLAUDE.md`).

## Running the tests

```bash
cd plugins/tribunal/rust
cargo test                       # no node needed
TRIBUNAL_TS_FROM=<repo> cargo test -- --include-ignored   # <repo>/node_modules has typescript
```

The `linux` job of `.github/workflows/tribunal-rust.yml` runs `cargo fmt`,
`clippy` and the whole suite. Its runner needs bash, git, a C linker and the
`en_US.UTF-8` locale, which the job checks for, and must not run as root. The
`macos` job runs the suite through `scripts/test-macos.sh`, with the
repository's whole history; `scripts/mac-setup.sh` installs the Rust toolchain
and node when the runner lacks them, each checked against its published sha256.

## Building and releasing

The binary runs on macOS (arm64 and x64), Linux x64 and Windows x64. Code that
only Unix has (process groups, symlinks, file modes) lives behind `cfg(unix)`
in `tribunal-context/src/proc.rs` and its callers, and the prompt reaches
`claude -p` on stdin, because Windows caps a command line at 32,767
characters.

The `windows` job, on every pull request that touches this directory, runs on
GitHub's `windows-2025` runner: clippy, the unit tests,
`tribunal-cli/tests/subcommands.rs`, `tribunal-pipeline/tests/plain_profile_e2e.rs`,
a Claude Code installed with npm that `launch.rs` has to start, the release
build, and the launcher downloading the pinned release. The
`linux-release-build` job runs `scripts/build-linux.sh` on GitHub's
`ubuntu-24.04`, the Linux release build exactly as a tag runs it. A pull
request from a fork always runs on GitHub's runners; only a branch of this
repository, a manual run or a release tag reaches the self-hosted ones that
the `RUNNER` and `MAC_RUNNER` variables name.

A release:

1. Set `version` in `crates/tribunal-cli/Cargo.toml` to the version of the
   freeze that will ship the binary (`docs/maintaining.md`, "Versions"),
   merge, and push the tag `tribunal-rust-v<version>`. The workflow refuses a
   tag that names another version or a commit not on `main`, builds the four
   archives on GitHub's runners (`scripts/build-linux.sh`,
   `scripts/build-darwin.sh`, and Windows on `windows-2025`) and attaches each
   with its `.sha256`.
2. Check that this repository's workflow built each archive:
   `gh release download tribunal-rust-v<version> --repo
   xmartlabs/agent-skills --dir /tmp/tr`, then `gh attestation verify
   /tmp/tr/<archive> --repo xmartlabs/agent-skills` for each one.
3. `node scripts/pin-release.mjs tribunal-rust-v<version> --write` rewrites
   `release.json` from those `.sha256` files.
4. Freeze `tribunal/v<version>`, the same version, with `release.sh`: it
   commits `release.json` and refuses a new pin whose version is not the
   freeze's.

`/tribunal:review-pr` reads `release.json` through `bin/tribunal-engine`, which
downloads the archive for the machine once with `gh release download`, refuses
it unless its sha256 matches, and caches it under `<tribunal-data>/bin/`.
`TRIBUNAL_BIN` points it at a local build instead. It is a bash script, so a
review needs no node: Claude Code puts the plugin's `bin/` on the Bash tool's
PATH, and on Windows that tool runs Git Bash, whose `tar` cannot open the
Windows `.zip`, so the launcher unpacks it with `System32\tar.exe`. On a
machine with no build (Linux arm64, for one) it names the machine and the
builds the release has. `scripts/replay-rust-engine.mjs` covers it offline.
