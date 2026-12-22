# Code signing policy

A code signature tells you who published a program and that nobody changed it afterwards.

| System | Signature |
|---|---|
| macOS | Signed with the maintainer's Apple Developer ID and notarized by Apple |
| Windows | Not signed yet. We plan to apply for free code signing from the [SignPath Foundation](https://signpath.org/). |
| Updates (both systems) | Each update carries an ed25519 signature. The app refuses an update that does not match its built-in key. |

If SignPath accepts the project, this page will say: *Free code signing provided by
[SignPath.io](https://signpath.io/), certificate by [SignPath Foundation](https://signpath.org/).*
Until then, no FootageFix file is signed by SignPath.

## Who does what

- Committers and reviewers: [lelanddutcher](https://github.com/lelanddutcher)
- Approvers: [lelanddutcher](https://github.com/lelanddutcher)

Every change comes in through a pull request that must pass the `ci` checks. The maintainer reviews
each change from anyone else. The maintainer approves each release by hand.

## How a Windows release is built

- GitHub builds the Windows files from a version tag with the public
  [`release` workflow](../.github/workflows/release.yml). Nobody builds them by hand.
- The workflow uses no secrets. It installs the result on a clean machine and repairs a test clip
  before the files are published.
- `ffmpeg.exe`, `ffprobe.exe` and `WinSparkle.dll` come from other open-source projects
  ([notices](../THIRD_PARTY_NOTICES.md)). They will not be signed as FootageFix files.
- Each release has a `SHA256SUMS.txt` with a checksum for every file.

## Privacy

FootageFix does not transfer any information about you or your files to other systems. The app's only
network request is the check for a new version, once a day. It downloads a list of versions from this
project's GitHub Pages site. You can turn it off in Settings. As with any download, GitHub sees your
IP address ([GitHub's privacy statement](https://docs.github.com/site-policy/privacy-policies/github-privacy-statement)).
The command-line tool makes no network requests.

## Uninstall

- Windows: **Settings → Apps → Installed apps → FootageFix → Uninstall**.
- macOS: quit FootageFix and move it from Applications to the Trash.

## Report a problem

If a signed or downloaded FootageFix file looks wrong, report it as described in
[SECURITY.md](../SECURITY.md).
