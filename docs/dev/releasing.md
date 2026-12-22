# Building and releasing

This note is for maintainers. It explains how the pull-request checks run and how FootageFix
release files are built.

## Background

- **GitHub Actions** is GitHub's service that runs jobs on GitHub's own computers ("hosted
  runners"). The jobs are described by files called workflows, in `.github/workflows/`:
  - `ci` runs the checks on every pull request and on `main`.
  - `release` builds the release files for a version tag, the Mac app without a signature. It
    publishes nothing.
  - `ffmpeg` builds the bundled ffmpeg. `release` calls it, and it runs when its recipe changes.
- From 2026-11-30 to 2026-12-22 all builds ran on local machines, because the repository was
  private and hosted minutes cost money. The repository is now public, so the maintainer
  reversed that decision.
- Three things stay on the maintainer's Mac: Mac signing and notarization, the update signature,
  and tests that need private media. No certificate, signing key or recording goes to GitHub.
- The workflows have read-only permissions and use no secrets. Every action is pinned to a
  commit. Keep it that way: pull requests from strangers run this code.

## The machines

| Machine | Builds | How it is reached |
|---|---|---|
| The maintainer's Mac | Signs, notarizes and packs the macOS app (`.dmg`). It can also build every macOS file and the ffmpeg sidecars itself | The scripts run here |
| GitHub (the `release` workflow) | The Windows setup `.exe`, `.msi` and CLI zip, with an install test; the unsigned macOS app; the macOS CLI archives | A pushed `v*` tag, or `gh workflow run release.yml` |
| Optional: a Windows build host (Windows 10 or 11, x64) | The same Windows files, without GitHub | ssh from the Mac |

The optional Windows host is named by environment variables. Nothing in the repository names a host.

| Variable | Meaning |
|---|---|
| `FOOTAGEFIX_WIN_HOST` | The ssh destination of the Windows host, for example an alias from your ssh config. |
| `FOOTAGEFIX_WIN_SSH_OPTS` | Extra ssh and scp options, split on spaces, for example `-F $HOME/.ssh/build/config`. Write `$HOME`, not `~`. |
| `FOOTAGEFIX_WIN_WORK` | The work folder on the Windows host, relative to the ssh user's home. Default: `footagefix-build`. |
| `FOOTAGEFIX_GATE_CMD` | Optional. A command that exits 0 while heavy work may run on the Mac and non-zero while the Mac is needed for something else, such as a CI gate on a shared machine. |
| `FOOTAGEFIX_FFMPEG_CACHE` | Where built ffmpeg sidecars are kept. Default: `~/Library/Caches/footagefix/ffmpeg`. |

### Sharing the Mac

The build Mac may also be a CI machine for other projects. The scripts are polite:

- Each script restarts itself under `taskpolicy -b` (macOS background priority). Every process
  it starts inherits that priority.
- When `FOOTAGEFIX_GATE_CMD` is set, the script waits before each heavy step until the command
  exits 0. A watcher also checks the command every 60 seconds (`FOOTAGEFIX_GATE_POLL`). While
  it fails, the watcher pauses the build's local processes with `SIGSTOP` and resumes them with
  `SIGCONT` afterwards. It does not pause `ssh`, `scp` or `hdiutil`. The Windows build continues
  on its own host.

### Setting up the Windows host

The host needs these programs. Install them once, unattended, from an administrator shell:

```powershell
winget install -e --id Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --add Microsoft.VisualStudio.Component.VC.Tools.x86.x64 --add Microsoft.VisualStudio.Component.Windows11SDK.26100"
winget install -e --id Rustlang.Rustup      # then: rustup default stable-msvc
winget install -e --id OpenJS.NodeJS.LTS
winget install -e --id 7zip.7zip
```

- The OpenSSH server must be on, and your key must log in without a password.
- Tauri downloads NSIS and WiX itself on the first bundle build. You do not install them.
- A build over ssh runs in session 0, which has no desktop. The build does not need one.
- Disk: the work folder grows to a few GB (compiled code is kept between runs).

## Pull-request checks

The `ci` workflow runs on every pull request and on every push to `main`:

| Job | Where | What |
|---|---|---|
| `interface` | Linux | `cargo fmt` for both workspaces; clippy (WebAssembly) and tests of `app/ui`; `trunk build --release` |
| `rust` | macOS, Windows, Linux | `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`, with ffmpeg installed |

Two more workflows run when a pull request changes the engine: `quality` compares repairs with a stored
baseline (`docs/testing/quality-gate.md`), and `fuzz` throws damaged input at the parsers
(`docs/testing/fuzzing.md`).

- Many tests make their own small clips with ffmpeg, and skip themselves when there is none. The
  `rust` job installs ffmpeg and **fails** if such a test was skipped. Its summary lists the tests
  that were skipped for another reason, such as a missing private recording.
- A pull request that changes only documents (`docs/`, `*.md`) starts no job, so it has no checks to
  wait for.
- The macOS job starts after `interface`, because macOS runners are few. When merges reach `main`
  close together, only the newest waiting one is tested. For a commit in between, run
  `gh workflow run ci.yml --ref <branch or tag>`.
- The Rust and Trunk versions are pinned at the top of the workflow. Raise them in their own pull
  request.

### The same checks on one machine: `scripts/check-local.sh`

Use it when you want an answer before you push:

```sh
scripts/check-local.sh             # this Mac only
scripts/check-local.sh --windows   # also cargo test on the Windows host
```

On the Mac it runs, in order:

1. The Rust interface (`app/ui`, its own Cargo workspace): `cargo fmt --check`, `cargo clippy
   --target wasm32-unknown-unknown -- -D warnings` and `cargo test` (its pure logic runs
   natively).
2. `trunk build --release` in `app/ui`, which writes the page to `app/dist`.
3. `cargo fmt --all --check`.
4. `cargo clippy --workspace --all-targets -- -D warnings`.
5. `cargo test --workspace`.

The Mac needs Trunk (`trunk --version`; a release binary from the trunk-rs GitHub releases in
`~/.cargo/bin`) and `rustup target add wasm32-unknown-unknown`. Trunk downloads the matching
`wasm-bindgen` and `wasm-opt` on first use.

With `--windows`, it first builds the page, then copies a `git archive` of `HEAD` plus the built
`app/dist` to the Windows host (the Windows host needs no Trunk) and runs
`cargo test --workspace` there, at the same time as the Mac checks. Commit first: uncommitted
changes are not in the archive.

Tests that need real recordings stay skipped unless their environment variables are set
(`AGENTS.md`, "Test media"). The script prints a time for each step at the end.

## A release: `scripts/release-local.sh`

### What it builds

The files go to `dist/<version>/` (ignored by git):

| File | What it is |
|---|---|
| `FootageFix_<v>_macos_universal.dmg` | The desktop app for Apple silicon and Intel Macs |
| `FootageFix_<v>_windows_x64-setup.exe` | The Windows installer (NSIS) |
| `FootageFix_<v>_windows_x64_en-US.msi` | The Windows installer (MSI), for managed installs |
| `footagefix-cli-<v>-aarch64-apple-darwin.tar.gz` | The CLI for Apple silicon, with `README.md` and `LICENSE` |
| `footagefix-cli-<v>-x86_64-apple-darwin.tar.gz` | The CLI for Intel Macs |
| `footagefix-cli-<v>-x86_64-pc-windows-msvc.zip` | The CLI for Windows |
| `ffmpeg-<f>.tar.xz`, `dav1d-<d>.tar.xz`, `build-ffmpeg.sh` | The source of the bundled ffmpeg (the LGPL source duty, `docs/dev/ffmpeg-bundling.md`) |
| `SHA256SUMS.txt` | A SHA-256 checksum of every file above |

Logs, timings and the release notes go to `dist/<version>.logs/`.

### What it does

1. **Preflight.** The working tree must be clean. The versions in `Cargo.toml`
   (`[workspace.package]`, used by the `footagefix`, `footagefix-core` and `footagefix-app`
   crates) and `app/package.json` must agree. With `--version <v>`, they must also equal `<v>`.
   The Windows host must answer over ssh, or with `--from-github` the `release` workflow
   must have a run for this commit.
2. **ffmpeg sidecars.** The app ships `ffmpeg` and `ffprobe` as Tauri sidecars. The script
   builds them with `scripts/build-ffmpeg.sh`: the macOS universal pair natively, the Windows
   pair by cross-compiling with mingw-w64 on the Mac. It caches them by the SHA-256 of
   `build-ffmpeg.sh` in `~/Library/Caches/footagefix/ffmpeg/<hash>/<target>/`. A change to the
   script means a new hash and a new build; otherwise the cached copies are reused. It runs the
   checks the old `ffmpeg` workflow ran: both macOS files hold arm64 and x86_64, ffmpeg has
   dav1d and no GPL or non-free part, and the Windows `.exe` files need no mingw DLL.
3. **Windows, in the background.** It copies a `git archive` of the commit, the Windows
   sidecars and `scripts/windows-build.ps1` to the Windows host. There, `windows-build.ps1`
   unpacks the source (with `app/dist`, built once on the Mac by Trunk before this step), runs
   `npx tauri build --target x86_64-pc-windows-msvc` with `tauri.ffmpeg.conf.json` and
   `tauri.prebuilt.conf.json` (which skips the page build), and checks the installers: a 7-Zip listing of the setup `.exe`
   and an administrative unpack (`msiexec /a`) of the `.msi` must each contain `ffmpeg.exe`,
   `ffprobe.exe` and `THIRD_PARTY_NOTICES.md`. It then builds the CLI and zips it. The Mac
   copies the three files back.
4. **macOS, at the same time.** `npm ci` (only the Tauri command-line tool), then `CI=true npx
   tauri build --target universal-apple-darwin --config src-tauri/tauri.ffmpeg.conf.json
   --config src-tauri/tauri.prebuilt.conf.json`. `CI=true` skips the
   Finder layout script of the `.dmg` step, which needs an automation permission; the `.dmg`
   is plain but valid. The bundle step is retried up to three times. Then the CLI for both Mac
   architectures.
5. **Contents checks.** It mounts the `.dmg` read-only and checks that `ffmpeg`, `ffprobe` and
   the app binary are universal and that `THIRD_PARTY_NOTICES.md` is in the app's resources.
   It checks the file list of each CLI archive.
6. **ffmpeg source.** `scripts/build-ffmpeg.sh sources` copies the checked source tarballs and
   the script into the release folder.
7. **Release notes and `SHA256SUMS.txt`.** The notes are `.github/workflows/release-notes.md`
   with the text of `docs/release-notes/<v>.md`. Every expected file must exist and be non-empty
   before the checksums are written and verified.
8. **Optional draft release** (`--draft-release`). `gh release create v<v> --draft
   --verify-tag` uploads the files. This uses the GitHub API only, no runners.

At the end it prints a time for each part.

### Options

| Option | Effect |
|---|---|
| `--dev` | A dry run. The files are named `0.0.0-dev+<short sha>`. The binaries keep the `Cargo.toml` version (WiX refuses a non-numeric pre-release in an MSI version). |
| `--version <v>` | Fail unless the app and crates are at `<v>`. |
| `--from-github` | The usual way. Take the Windows files, the unsigned Mac app and the Mac CLI from the `release` workflow run for this commit. The script waits for the run and stops unless every job passed, the install test included. It then signs, notarizes and packs the Mac app here. Nothing is compiled on the Mac. Needs `--sign`. |
| `--skip-windows` | Build only the macOS files. No `SHA256SUMS.txt` is written, because the set is incomplete. |
| `--sign` | Sign and notarize the macOS app with `scripts/release-macos.sh`. It needs `APPLE_SIGNING_IDENTITY`, `FOOTAGEFIX_NOTARY_PROFILE` and the maintainer's login keychain, so run it from a GUI-session shell. |
| `--draft-release` | Create a draft GitHub Release and upload the files. The tag `v<v>` must exist on GitHub and point at `HEAD`. |
| `--out <dir>` | Output root instead of `dist`. |

### To cut a release

1. Write `docs/release-notes/<v>.md`: what changed and the known problems, for people who do not
   program. Set `version` in `[workspace.package]` (`Cargo.toml`) and in `app/package.json`. Run
   `cargo build` so `Cargo.lock` follows. Merge to `main`.
2. Check that commit. All four must be done before the tag:
   - The `ci` workflow passed on it.
   - The **synthetic quality gate** passed on it (the `quality` workflow). Compare
     `scripts/quality-baseline.json` with the last release: `git diff v<last> -- scripts/quality-baseline.json`.
     Every line that got worse has a reason you agree with.
   - The **private quality gate** passes on the machine that has the real camera files:
     `scripts/quality-gate.py private` (`docs/testing/quality-gate.md`). A failed gate stops the release.
   - You read the open issues of both repositories, `gh issue list -R lelanddutcher/video-file-repair`
     and `gh issue list -R lelanddutcher/dat-file-repair`. A report of a lost or changed original, a crash, or a
     repair that got worse stops the release. List the other known faults in the release notes.
3. Tag and push the tag: `git tag v<v> && git push origin v<v>`. The tag starts the `release`
   workflow, which builds the files and tests the Windows installers.
4. Build, sign and publish a draft:

   ```sh
   export APPLE_SIGNING_IDENTITY="Developer ID Application: …" FOOTAGEFIX_NOTARY_PROFILE=<profile>
   scripts/release-local.sh --version <v> --from-github --sign --draft-release
   ```

5. Check the files (next section). Read the draft release on GitHub, then publish it.
6. Commit `docs/appcast.xml` and `docs/appcast-windows.xml` (written in step 4) to `main`, so
   installed copies see the new version ("Updates", below).

A dry run is `scripts/release-local.sh --dev`. The first run (2026-11-30) took about 10
minutes: the Windows ffmpeg cross-build 4.7 minutes, then the Windows build (5.4 minutes,
including a cold Rust build on the host) at the same time as the macOS app (1.7 minutes, with
warm Rust and macOS ffmpeg caches). A cold macOS ffmpeg build adds about 3 minutes.

### Checking a build by hand

The script checks file contents. Before you publish, also check that the app runs:

- macOS: open the `.dmg`, start the app, and repair a small sample. The steps for a repair
  with only the bundled ffmpeg are in `docs/dev/ffmpeg-bundling.md`, "Verifying".
- Windows: `scripts/windows-smoke.ps1` does this in the `release` workflow. It installs the setup
  `.exe` and the `.msi` on a clean machine, starts the app, repairs a test clip with only the
  bundled ffmpeg, checks the result and uninstalls. By hand: install the setup `.exe` silently on the Windows host, run the bundled ffmpeg, and
  repair a small sample with the CLI, using only the bundled ffmpeg:

  ```powershell
  Start-Process -Wait .\FootageFix_<v>_windows_x64-setup.exe -ArgumentList '/S'
  $dir = "$env:LOCALAPPDATA\FootageFix"            # NSIS installMode is currentUser
  & "$dir\ffmpeg.exe" -hide_banner -version
  $env:FOOTAGEFIX_FFMPEG = "$dir\ffmpeg.exe"; $env:FOOTAGEFIX_FFPROBE = "$dir\ffprobe.exe"
  $env:Path = 'C:\Windows\System32'                # no other ffmpeg on PATH
  .\footagefix.exe fix <copy of a small sample> --out-dir <scratch folder>
  Start-Process -Wait "$dir\uninstall.exe" -ArgumentList '/S'
  ```

  Then run the checks in `AGENTS.md`, "Verifying a repair", on the output.

## Updates

### What the updater is

- The installed app checks for new versions with an **updater**: a small program from another
  project that ships inside the app.
  - macOS: **Sparkle 2** (`Sparkle.framework`, in the app's `Contents/Frameworks`).
  - Windows: **WinSparkle** (`WinSparkle.dll`, next to `FootageFix.exe`).
- `app/src-tauri/src/updater.rs` starts it when the app starts. A development build
  (`npx tauri dev`, `cargo test`) has no updater; Settings then says "Updates work in the
  installed app".
- Both read an **appcast**: an RSS file that lists each version, the download link of its
  installer, its size and its signature. There is one appcast per system, in `docs/` and served
  by GitHub Pages:
  - macOS: `https://lelanddutcher.github.io/video-file-repair/appcast.xml`
  - Windows: `https://lelanddutcher.github.io/video-file-repair/appcast-windows.xml`
- The download links point at the GitHub Release assets: the `.dmg` on macOS, the NSIS setup
  `.exe` on Windows. WinSparkle runs the setup with `/P /R /UPDATE` (passive install, restart
  the app afterwards).
- The appcast request is the app's only network request. The app sends no data about the user
  or the files. Sparkle's system profile is off (`SUEnableSystemProfiling` is false).

### When it runs

- Automatically once a day, while the setting **Check for updates once a day** is on (the
  default). Sparkle and WinSparkle keep the time of the last check.
- By hand: **Check for Updates…** in the macOS app menu, or **Check for updates…** in
  Settings (both systems).
- The user always chooses to install. Sparkle and WinSparkle show the version and its notes.

### Signatures

- Every installer in an appcast carries an **ed25519 signature** (`sparkle:edSignature`). The
  updater refuses a file whose signature does not match the public key built into the app
  (`SUPublicEDKey` in `app/src-tauri/Info.plist`, `PUBLIC_KEY` in `updater.rs`; the two must
  agree).
- The private key is in the maintainer's login keychain (Sparkle's `generate_keys`, account
  `footagefix.sparkle`). It never enters the repository. Where it is kept and how it is backed
  up is in the maintainer's private notes. If the key is lost, installed copies cannot verify
  another update, and users must download a new version by hand.

### How a release uses it

- `scripts/fetch-updater.sh` downloads Sparkle 2.10.1 and WinSparkle 0.9.4, checks their
  SHA-256 and caches them in `~/Library/Caches/footagefix/updater`. It also stages them for a
  build: `mac <dir> [identity]` copies `Sparkle.framework` into `app/src-tauri/vendor/` (ignored
  by git) and, with a signing identity, re-signs Sparkle's helpers (`Autoupdate`,
  `Updater.app`, the two XPC services) with the Developer ID and the hardened runtime.
  Notarization fails without that.
- `tauri.sparkle.conf.json` adds the framework to the macOS bundle; `tauri.winsparkle.conf.json`
  adds the DLL to both Windows installers. `release-local.sh`, `release-macos.sh` and
  `windows-build.ps1` pass them, and check that the `.dmg`, the setup `.exe` and the `.msi`
  carry the updater.
- After the build (not with `--dev`), `release-local.sh` signs the `.dmg` and the setup `.exe`
  with Sparkle's `sign_update` and adds the version to `docs/appcast.xml` and
  `docs/appcast-windows.xml` (`scripts/appcast.py`; a re-run replaces the entry). macOS may ask
  once to let `sign_update` read the key.
- **Commit the two appcast files only after the release is published.** Before that, their
  download links return 404.

### Testing an update

Build an older and a newer version, serve an appcast on this Mac, and let the older app update
itself. A Tauri config file such as `{"version": "0.0.9"}`, passed with one more `--config`,
sets the version of a test build.

1. macOS: build both with `APPLE_SIGNING_IDENTITY=… CI=true npx tauri build --target
   aarch64-apple-darwin --bundles app,dmg --config src-tauri/tauri.prebuilt.conf.json --config
   src-tauri/tauri.sparkle.conf.json --config <version file>` after
   `scripts/fetch-updater.sh mac app/src-tauri/vendor "$APPLE_SIGNING_IDENTITY"`.
2. Sign the newer `.dmg` with `sign_update --account footagefix.sparkle`, write an appcast with
   `scripts/appcast.py` whose link is `http://127.0.0.1:8765/<dmg>`, and serve the folder with
   `python3 -m http.server 8765 --bind 127.0.0.1`.
3. Copy the older app to a scratch folder and open it with
   `open -n FootageFix.app --args -SUFeedURL http://127.0.0.1:8765/appcast.xml`. The argument
   replaces the feed for that run only. Sparkle offers the update; choose **Install Update**,
   then **Install and Relaunch**.
4. Windows: run the `update-test` workflow. It installs a published version and lets it update
   itself. Before a release, give it the `release` run id and the signature that
   `release-local.sh` printed; after a release, leave them empty to test the live feed:
   `gh workflow run update-test.yml -f from=<old> -f to=<new> [-f run_id=<id> -f signature=<sig>]`.
   By hand on a Windows PC: `windows-build.ps1 -ExtraConfig <version file>` builds a test installer. The
   environment variable `FOOTAGEFIX_UPDATE_FEED` replaces the Windows feed, and
   `FOOTAGEFIX_DEV_UPDATE=install` makes the app check at start and install without asking.
   Start the app from an interactive scheduled task: an ssh session has no desktop.
5. Remove the scratch copies. Sparkle keeps its state in the app's user defaults
   (`io.github.lelanddutcher.footagefix`), WinSparkle in
   `HKCU\Software\FootageFix\FootageFix\WinSparkle`; clear them after a test.

Results of the first test: `docs/testing/updater.md`.

## Gotchas

- The scripts run with macOS's `/bin/bash` 3.2. Keep them free of bash 4 features.
- In bash, `set -e` is ignored inside anything that runs after `if`, `||` or `&&`, even inside
  functions and subshells. `timed` in `scripts/lib-local.sh` runs each step on its own line for
  this reason; do not call it after `||`.
- Windows PowerShell 5.1 does not stop on a failed native command. `windows-build.ps1` checks
  `$LASTEXITCODE` after each one (the `Run` helper).
- An ssh session on Windows may keep the `PATH` it had before a tool was installed.
  `windows-build.ps1` adds the usual install folders itself.
- `check-local.sh --windows` and `release-local.sh` share the work folder on the Windows host.
  Do not run both at once.
