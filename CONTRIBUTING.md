# Contributing to FootageFix

Thank you for helping. Two kinds of help matter most.

## 1. Send a broken sample

A format leaves "Needs community samples" in the README only after FootageFix repairs a real
broken file of that kind and the result passes every check. One sample can change that.

1. Open a [broken video sample](https://github.com/lelanddutcher/video-file-repair/issues/new?template=broken-sample.yml)
   issue (for a Canon `.DAT`, the [camera report](https://github.com/lelanddutcher/video-file-repair/issues/new?template=camera-report.yml)).
2. Give the device, the file type and the recording settings.
3. Paste the output of `footagefix diagnose --json <file>`.
4. Say whether you can share the broken file and one healthy clip from the same camera and
   settings. A short clip is enough. We will agree a private way to send it.

We use samples only to test FootageFix. We never commit media to the repository.

**No broken file, or nothing you want to share?** Send your camera's settings instead. It takes a minute
and needs no video: [Share your camera's settings](docs/user/camera-profiles.md).

## 2. Contribute code

### Layout

- `crates/footagefix-core`: the repair engine (Rust library). The Canon `.DAT` engine and the MP4
  code inside it come from the crate `canon-dat`, shared with DATfix. Change them in
  [dat-file-repair](https://github.com/lelanddutcher/dat-file-repair); see `docs/design/pipeline.md`, section 2.
- `crates/footagefix`: the `footagefix` command-line tool.
- `app/`: the desktop app (Tauri). `app/src-tauri` is the Rust back-end, `app/ui` the Rust
  interface (Leptos, compiled to WebAssembly by Trunk), `app/protocol` the types both share.
- `docs/design/`: the repair pipeline and the frame scanner. `docs/format/`: the Canon `.DAT`
  format and card scanning. Read these before you change the engine.
- `tools/`: research scripts.

### Build and test

You need stable Rust, the `wasm32-unknown-unknown` target, Trunk and Node.js (Node only runs
the Tauri command-line tool).

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release -p footagefix
cd app/ui && trunk build --release       # the interface, into app/dist
cd app && npm ci && npx tauri build
```

GitHub runs these checks on every pull request, on macOS, Windows and Linux. A pull request merges
only when they pass. `scripts/check-local.sh` runs the same checks on your own machine.

Tests on real recordings are skipped unless their environment variable is set. See the comment at
the top of each file in `crates/footagefix-core/tests/`. The Canon corpus test is in the shared
engine's repository (`crates/canon-dat/tests/corpus.rs`, `DATFIX_CORPUS`).

### Accessibility

Every control works from the keyboard, has a name, and shows its state without relying on colour.
`npm run check:accessibility` checks that in `app/`; the rules and what a person must still test are in
`docs/testing/accessibility.md`.

### Translations

The app speaks English, Spanish, German and Japanese. **The Spanish, German and Japanese texts are
machine translations.** No native speaker has checked them all, so corrections are very welcome,
also for a single word.

- The texts are in `app/protocol/locales/es.po`, `de.po` and `ja.po`. Open a file in a text editor
  or in [Poedit](https://poedit.net), change the `msgstr` line under the English `msgid`, and open
  a pull request. If you do not use Git, open an issue with the English text and your version.
- Keep every `{name}` place as it is. A value goes there. You may move it inside the sentence.
- Buttons and column names have little room. Prefer the shorter word.
- In code, wrap every text in `t!`, `tf!` or `tn!` (`app/protocol/src/i18n.rs` explains them) and
  add it to all three files. A machine translation is fine for a start; say so in the pull request.
- Sentences the repair engine writes stay English in the code; the app finds their translation by
  the English words, with `{name}` for each value. When you add or change one that people see, add
  it to the three files. Technical detail may stay English: list it in
  `app/src-tauri/tests/texts_in_english.txt`. `cargo test -p footagefix-app --test texts` tells you
  which sentence is missing.
- `cargo test --manifest-path app/ui/Cargo.toml --workspace` fails when a text has no translation.
  `cd app && npm ci && npm run check:languages` draws every screen in every language and fails
  when a text is cut off (build the page first; it needs a Playwright browser:
  `npx playwright-core install chromium`).

### Rules

- **Never write to the input.** The engine opens the input and the reference read-only, and the
  output is always a new file. Keep it that way.
- **No media in git.** No `.DAT`, `.MP4`, `.MOV`, `.RSV`, `.CRM`, `.hevc` or extracted frames.
- **No guessing without saying so.** If FootageFix cannot be sure, it refuses with a clear message.
- **Two texts per error.** A plain message for people (`Error::user_message`) and a technical one
  (`Display`). The app and the CLI show the same words.
- If you change behaviour that `docs/format/` describes, update the doc in the same pull request.

### Commits and pull requests

- Name the branch by intent: `feat/…`, `fix/…`, `docs/…`, `chore/…`.
- Commit subject says what changed. The first line of the body says why.
- Keep a pull request to one change. Describe how you tested it.

By contributing, you agree that your contribution is licensed under the [MIT license](LICENSE).
