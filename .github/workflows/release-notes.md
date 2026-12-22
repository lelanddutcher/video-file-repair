FootageFix repairs broken camera video on your own computer: files that will not open because the
battery died, the card was pulled or a copy stopped early. It is free and open source. Nothing is
uploaded.

{{CHANGES}}

## Download

| You have | Download |
|---|---|
| Mac (Apple silicon or Intel, macOS 11 or later) | `FootageFix_{{VERSION}}_macos_universal.dmg` |
| Windows 10 or 11 (64-bit) | `FootageFix_{{VERSION}}_windows_x64-setup.exe` |

The Mac app is signed and checked by Apple, so it opens normally. New to FootageFix? Read the
[user guide](https://github.com/lelanddutcher/video-file-repair/blob/{{TAG}}/docs/user/guide.md) or see
[which cameras and formats work](https://github.com/lelanddutcher/video-file-repair/blob/{{TAG}}/README.md#supported-formats).

<details>
<summary>Other downloads, checksums and licenses</summary>

- Windows, for managed installs: `FootageFix_{{VERSION}}_windows_x64_en-US.msi`
- Command line: `footagefix-cli-{{VERSION}}-aarch64-apple-darwin.tar.gz` (Mac, Apple silicon),
  `footagefix-cli-{{VERSION}}-x86_64-apple-darwin.tar.gz` (Mac, Intel),
  `footagefix-cli-{{VERSION}}-x86_64-pc-windows-msvc.zip` (Windows)
- `SHA256SUMS.txt` lists a checksum for each file. Check a download with
  `shasum -a 256 -c SHA256SUMS.txt --ignore-missing` (Mac) or `Get-FileHash <file> -Algorithm SHA256`
  (Windows).
- The Windows files are built from this tag by the public
  [release workflow](https://github.com/lelanddutcher/video-file-repair/actions/workflows/release.yml).
  See the [code signing policy](https://github.com/lelanddutcher/video-file-repair/blob/{{TAG}}/docs/code-signing-policy.md).
- The apps include FFmpeg (LGPL 2.1) to check repairs. Its source and build script are attached
  (`ffmpeg-*.tar.xz`, `dav1d-*.tar.xz`, `build-ffmpeg.sh`).
- The apps check for a new version once a day and install it only when you agree. You can turn this
  off in Settings. It is their only network request.

</details>
