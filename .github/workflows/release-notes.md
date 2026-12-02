FootageFix {{VERSION}} repairs broken camera video: MP4 and MOV files with a missing index, and the
`.DAT` file a Canon camera leaves on the card when a recording is cut off. Free and open source
(MIT). Nothing is uploaded.

## Download

| You have | Download |
|---|---|
| Mac (Apple silicon or Intel) | `FootageFix_{{VERSION}}_macos_universal.dmg` |
| Windows 10 or 11 (64-bit) | `FootageFix_{{VERSION}}_windows_x64-setup.exe` |
| Windows, for managed installs | `FootageFix_{{VERSION}}_windows_x64_en-US.msi` |
| Command line, Mac (Apple silicon) | `footagefix-cli-{{VERSION}}-aarch64-apple-darwin.tar.gz` |
| Command line, Mac (Intel) | `footagefix-cli-{{VERSION}}-x86_64-apple-darwin.tar.gz` |
| Command line, Windows | `footagefix-cli-{{VERSION}}-x86_64-pc-windows-msvc.zip` |

`SHA256SUMS.txt` lists a checksum for each file. Check a download with
`shasum -a 256 -c SHA256SUMS.txt --ignore-missing` (macOS) or
`Get-FileHash <file> -Algorithm SHA256` (Windows).

The desktop apps include FFmpeg (LGPL 2.1) to check repairs. Its source and build script are
attached below (`ffmpeg-*.tar.xz`, `dav1d-*.tar.xz`, `build-ffmpeg.sh`); the app's **About and
licenses** section has the details.

The apps check for a new version once a day (Settings → Updates; you can turn it off) and
install it only when you agree. That check is their only network request.

The Mac app is signed with an Apple Developer ID and notarized by Apple, so it opens normally.
The Windows installers are not code-signed yet: SmartScreen may warn about an unknown publisher.
Choose **More info**, then **Run anyway**.

{{FORMATS}}

See the [README](https://github.com/lelanddutcher/video-file-repair/blob/{{TAG}}/README.md#supported-formats)
for what each status means, and the
[user guide](https://github.com/lelanddutcher/video-file-repair/blob/{{TAG}}/docs/user/guide.md) for
step-by-step use.

## Changes

<!-- Write the notable changes here before publishing this draft. -->
