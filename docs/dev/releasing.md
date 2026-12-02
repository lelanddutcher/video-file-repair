# Building and releasing on local machines

This note is for maintainers. It explains how FootageFix release files are built and how the
pull-request checks are run. Both run on local machines.

## Background

- **GitHub Actions** is GitHub's service that runs jobs on GitHub's own computers ("hosted
  runners"). FootageFix used three such jobs, called workflows: `rust` (the pull-request
  checks), `ffmpeg` (the bundled ffmpeg) and `release` (the release files). Their files are in
  `.github/workflows/`.
- On 2026-11-30 the maintainer decided that builds run on local machines, not on GitHub's
  computers. The repository is private, and hosted minutes on private repositories cost money.
  macOS minutes cost the most.
- The three workflows are disabled on GitHub. Their only trigger is a manual one
  (`workflow_dispatch`). The files stay as a reference for what a release must contain. Do not
  enable them, and do not add push, pull-request or tag triggers.
- Two scripts replace them. Both run on a Mac and are started by hand:
  - `scripts/check-local.sh` runs the pull-request checks.
  - `scripts/release-local.sh` builds every release file.

## The machines

| Machine | Builds | How it is reached |
|---|---|---|
| A Mac (the maintainer's build Mac) | The macOS app (`.dmg`), the macOS CLI archives, and the ffmpeg sidecars for macOS and Windows | The scripts run here |
| A Windows build host (Windows 10 or 11, x64) | The Windows setup `.exe`, the `.msi` and the Windows CLI zip | ssh from the Mac |

The Windows host is named by environment variables. Nothing in the repository names a host.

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

## Pull-request checks: `scripts/check-local.sh`

Run it before you open or merge a pull request:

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
   The Windows host must answer over ssh.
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
   with the README's "Supported formats" table. Every expected file must exist and be non-empty
   before the checksums are written and verified.
8. **Optional draft release** (`--draft-release`). `gh release create v<v> --draft
   --verify-tag` uploads the files. This uses the GitHub API only, no runners.

At the end it prints a time for each part.

### Options

| Option | Effect |
|---|---|
| `--dev` | A dry run. The files are named `0.0.0-dev+<short sha>`. The binaries keep the `Cargo.toml` version (WiX refuses a non-numeric pre-release in an MSI version). |
| `--version <v>` | Fail unless the app and crates are at `<v>`. |
| `--skip-windows` | Build only the macOS files. No `SHA256SUMS.txt` is written, because the set is incomplete. |
| `--sign` | Sign and notarize the macOS app with `scripts/release-macos.sh`. It needs `APPLE_SIGNING_IDENTITY`, `FOOTAGEFIX_NOTARY_PROFILE` and the maintainer's login keychain, so run it from a GUI-session shell. |
| `--draft-release` | Create a draft GitHub Release and upload the files. The tag `v<v>` must exist on GitHub and point at `HEAD`. |
| `--out <dir>` | Output root instead of `dist`. |

### To cut a release

1. Set `version` in `[workspace.package]` (`Cargo.toml`) and in `app/package.json`. Run
   `cargo build` so `Cargo.lock` follows. Merge to `main`.
2. Run `scripts/check-local.sh --windows` on `main`.
3. Tag and push the tag: `git tag v<v> && git push origin v<v>`.
4. Build, sign and publish a draft:

   ```sh
   export FOOTAGEFIX_WIN_HOST=<ssh alias of the Windows host>
   export APPLE_SIGNING_IDENTITY="Developer ID Application: …" FOOTAGEFIX_NOTARY_PROFILE=<profile>
   scripts/release-local.sh --version <v> --sign --draft-release
   ```

5. Check the files (next section). Open the draft release on GitHub, edit "Changes", publish.

A dry run is `scripts/release-local.sh --dev`. The first run (2026-11-30) took about 10
minutes: the Windows ffmpeg cross-build 4.7 minutes, then the Windows build (5.4 minutes,
including a cold Rust build on the host) at the same time as the macOS app (1.7 minutes, with
warm Rust and macOS ffmpeg caches). A cold macOS ffmpeg build adds about 3 minutes.

### Checking a build by hand

The script checks file contents. Before you publish, also check that the app runs:

- macOS: open the `.dmg`, start the app, and repair a small sample. The steps for a repair
  with only the bundled ffmpeg are in `docs/dev/ffmpeg-bundling.md`, "Verifying".
- Windows: install the setup `.exe` silently on the Windows host, run the bundled ffmpeg, and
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
