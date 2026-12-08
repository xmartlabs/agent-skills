# CLAUDE.md (tribunal)

Before changing tribunal, read `docs/maintaining.md` (tests, the gate and the
release steps). The Rust engine has its own
`rust/README.md`. The offline gate's `replay-frontier` fails on a new mention of
a client.

## The Rust engine is the product

The Rust binary runs every review. The Workflow and the JavaScript and bash it
ran were removed in v115; the `diff_*.rs` tests keep what they printed as
goldens.

- **A new feature or rule goes only in Rust.** No new `.mjs` script, no
  replay and no fake `gh` written in node.
- **New Rust code is not a port.** It does not reproduce JavaScript behavior
  (UTF-16 ordering, `js::trim`, `JSON.stringify` key order, V8 regex quirks)
  unless it writes a format that something else already reads.
- **Test new code in Rust only:** fixtures, generated cases checked against
  properties, and the compiled `tribunal-test-gh` with answers the test
  writes. No test of new code runs `node`. The `diff_*.rs` tests and their
  goldens exist for code ported from the scripts, and a test that compares
  against a script stops meaning anything once the script is deleted.
- **Nothing a user or another repo depends on names a `.mjs` or needs node:**
  not the docs, not the templates, not a check another repo runs in its CI. A
  check for users is a `tribunal` subcommand or a language-neutral file such
  as a JSON Schema.
- **A Rust change reaches users only with a new binary:** a
  `tribunal-rust-v<version>` tag, its pin in `rust/release.json` and a
  `tribunal/v<version>` freeze of the same version (`docs/maintaining.md`,
  "Versions"). Merged Rust changes wait for the next binary release, which ships
  them together; cut one right after a merge only when users are blocked
  without it. A change to other plugin files (docs, templates, agent
  definitions) needs only a patch freeze. While a merged Rust change waits, the
  release gate refuses every freeze (`docs/maintaining.md`, "What the gate
  checks"), so a change that must ship before then needs that binary release
  first.
- **A fix that changes what ported code prints** is declared in the
  `diff_*.rs` test that compares it with its golden, with a witness input.
  The golden itself is final: its script is gone. `rust/README.md`, "How to
  declare one", has the steps.

These rules are about the language tribunal is written in, not the languages
it reviews. Supporting a new kind of repo (Python, Go, anything) is welcome:

- The review prompt is the same for every language. What the engine knows
  about a language (the parser behind the pre-existing label, generated
  files to leave out) is listed in the README's "Languages" section.
- Analysis of its code goes in Rust, with a parser crate, or by running the
  reviewed repo's own tools from the binary.
- A helper the binary cannot do without, in whatever language, lives under
  `rust/` and ships inside the binary, as `typescript_driver.mjs` does.
- Test fixtures in that language live under `rust/` with the tests that read
  them, and a test may run the language's own tools.

`.github/workflows/tribunal-guard.yml` checks the line on every pull request
that touches this plugin. It fails when a pull request adds a script
(`.js`, `.mjs`, `.cjs`, `.ts`, `.sh`, `.bash`, `.py`, or a file starting with
`#!`) under `plugins/tribunal/` outside `rust/`. Deleting always passes. When
an exception is the right call, a maintainer adds the
`tribunal-script-exception` label, and the pull request says why.

## Tests and goldens of the ported code

- The `diff_*.rs` tests compare a port with what its script printed, recorded
  in the crate's `tests/goldens/`, and run on every platform. The scripts are
  gone, so every golden is final: a test's generators can change only in ways
  that keep the inputs its golden recorded. `rust/README.md` describes the
  details.
