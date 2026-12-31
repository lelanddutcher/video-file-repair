# AGENTS.md — FootageFix

Rules for anyone, human or coding agent, who changes this repo. `PLAN.md` holds the goal,
milestones and status. `CONTRIBUTING.md` holds the contributor workflow.

FootageFix repairs broken video: MP4 and MOV files whose index is missing or cut short, Canon `.DAT`,
Sony `.RSV`, AVCHD, MXF, MKV, WebM and AVI files, and recordings left on a card image. It began as
DATfix, a Canon `.DAT` repair tool. Both now share its engine, the crate `canon-dat`.

Maintainers: private operational notes live outside the repo.

## Data safety (hard rules)

- Treat the original recordings as read only. Copy a file to a scratch folder before you work
  on it, and keep test copies read only (mode `0444`).
- Media never enters git. No `.DAT`, `.MP4`, `.MOV`, `.RSV`, `.MDT`, `.CRM`, `.BRAW`,
  `.hevc`, `.h264` or extracted `.jpg` frames.
- Repair output is always a new file. The tool must never open its input for writing.
- Never write next to a test corpus. Outputs and reports go to `FOOTAGEFIX_OUT`,
  `FOOTAGEFIX_SCAN_OUT` or a temporary folder.
- Do not write paths, names, GPS data or other metadata from real recordings into docs, tests
  or commits. Use neutral ids (`R5II-01`, `r27`) and environment variables. No absolute paths
  to local disks or network shares.

## Test media

Tests that need real recordings are skipped unless their environment variables are set. See the
comment at the top of each file in `crates/footagefix-core/tests/` and `app/src-tauri/tests/`.

- `FOOTAGEFIX_CORPUS`: a folder of Canon `.DAT` files, each next to healthy clips from the same
  camera.
- `FOOTAGEFIX_SCAN_GENERAL`: the general corpus (healthy originals, damaged copies with a
  `truth.json`, real broken files, a `manifest.json`).
- `FOOTAGEFIX_SCAN_CORPUS`: a folder of `.DAT` files for the scanner's accuracy test.
- `FOOTAGEFIX_OUT`, `FOOTAGEFIX_SCAN_OUT`: where outputs and reports go (default: a temporary
  folder).
- `FOOTAGEFIX_SAMPLES`: a folder with small samples, for example `r5m2_64MB.DAT`.
- `FOOTAGEFIX_DAMAGE_DAT`, `FOOTAGEFIX_REF`, `FOOTAGEFIX_APP_*`: single-file tests; see each
  test's header.

## Verifying a repair

A repair counts only when all of these pass:

1. `ffprobe -count_frames` frame count equals the number of video samples the repair wrote
   (and, for a damaged copy, the truth's intact count).
2. `ffmpeg -v error -i out.mp4 -f null -` prints nothing.
3. Audio duration equals video duration within one frame.
4. A frame from the middle and the last GOP is extracted and looked at.
5. The repaired file plays in the native player check of the system that made it
   (`footagefix diagnose out.mp4` shows `player: Plays in QuickTime Player` on macOS, or
   Windows Media Player on Windows; see `docs/design/playability.md`).

`footagefix fix` runs checks 1–3 itself and scores every candidate out of 1000
(`docs/design/pipeline.md` §5).

## What we may claim

- **Works** needs a real broken file that passed every check above. A copy that we damaged is **Lab**.
- A guessed value (camera, frame rate) never rejects a file, and the app shows it as a guess.
- A label never promises more than was measured. `scripts/quality-gate.py` compares every engine change with
  the last accepted results. Accept a worse case only with a reason you can defend
  (`docs/testing/quality-gate.md`).
- Before a release that changes the engine, compare it with the last public version on real camera files, with
  and without a healthy clip.

## Private agent mode

`footagefix agent` lets an AI agent repair files it must not see. Every answer it gets is made of fixed words, ids
and rounded numbers. Do not add free text, names, paths or error messages to an answer. A change here needs
a security review (`docs/design/agent-privacy.md`).

## Dev loop

GitHub runs the checks below on every pull request and on `main`, on macOS, Windows and Linux
(`.github/workflows/ci.yml`). `scripts/check-local.sh` runs the same checks on one machine. Tests
that need private media, and Mac signing, run only on local machines. See `docs/dev/releasing.md`.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cd app/ui && trunk build --release     # the Rust interface (Leptos/WebAssembly) into app/dist
cd app && npm ci && npx tauri dev      # run the desktop app (Trunk serves app/ui)
```

The app has dev hooks for scripted runs and screenshots (`FOOTAGEFIX_DEV_AUTORUN`,
`FOOTAGEFIX_DEV_THEME`); see `docs/dev/rust-learnings.md`.

## Working style

- One change per branch, named by intent (`feat/rsv-support`, `fix/…`, `docs/…`).
- If you change behaviour that `docs/format/` or `docs/design/` describes, update the doc in
  the same change.
- A format moves out of "Needs community samples" in the README only after a real broken file
  from that format is repaired and passes every check above.
- Stuck 3 times on the same error: stop and report.

## Layout

- `crates/footagefix-core` — the repair engine (Rust library). `pipeline/` diagnoses and runs
  the strategies; `scan/` finds samples in a file with no index. The Canon `.DAT` engine is the crate
  `canon-dat`, a pinned git dependency from the DATfix repository: change it there, then move the pin.
- `crates/footagefix` — the `footagefix` CLI.
- `app/` — the Tauri desktop app: `src-tauri` (Rust back-end, `job/` model), `ui` (Rust
  interface: Leptos compiled to WebAssembly), `protocol` (types both share).
- `tools/` — throwaway research scripts (Python, run with `python3 -I`).
- `scripts/` — release helpers.
- `docs/` — format notes, design, research, test results.
