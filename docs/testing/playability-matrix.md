# Playability matrix: measured

Which players play each synthetic test file, as FootageFix's player checks measured it on a
real computer (`docs/design/playability.md`). The files are the fixtures the tests make with
ffmpeg at test time (`crates/footagefix-core/tests/common/fixtures.rs`); no media is in git.

How to read a cell:

- `yes`: the player's own engine opened the file here and decoded its first and last seconds.
- `yes, <issue>`: it plays, with that issue.
- `no: <reason>`: it does not play. `damage` is about the file. `codec not supported`,
  `container not supported` and `label not accepted` are about the player: the file is fine.
- `unknown`: the check could not tell.
- _Italic_: from the rule table (documentation and reports), not measured.

Each system's section is written by `scripts/playability-matrix.py` after a test run on that
system. The macOS section measures QuickTime Player and Final Cut Pro (AVFoundation); the
Windows section measures Windows Media Player (Media Foundation). Both measure VLC with ffmpeg.

<!-- macOS start -->
## macOS 27.2.0

Measured 2026-12-03 on arm64. Italic cells come from the rule table, not from a measurement.

| File | QuickTime Player | Final Cut Pro | Windows Media Player | VLC | Decision |
|---|---|---|---|---|---|
| complete.mp4.part | yes, needs rename | yes, needs rename | _expected yes_ | yes | healthy limited |
| cut_faststart_60pct.mp4 | yes, stops early | yes, stops early | _expected yes_ | no: damage | needs repair |
| cut_faststart_60pct.mp4.part | yes, stops early, needs rename | yes, stops early, needs rename | _expected yes_ | no: damage | needs repair |
| cut_faststart_last600B.mp4 | yes | yes | _expected yes_ | yes, glitches | minor fault |
| damaged_zeroed_middle.mp4 | no: damage | no: damage | _expected yes_ | no: damage | needs repair |
| dnxhr_hq_pcm.mov | no: codec not supported | yes | _expected no: codec not supported_ | yes | healthy limited |
| h264_aac.mkv | no: container not supported | no: container not supported | _expected unknown_ | yes | healthy limited |
| h264_aac_faststart.mp4 | yes | yes | _expected yes_ | yes | healthy |
| hevc_hev1.mp4 | no: label not accepted | no: label not accepted | _expected unknown_ | yes | healthy limited |
| mpeg2_pcm.mxf | no: container not supported | yes | _expected no: container not supported_ | yes | healthy limited |
| unreadable_sound_track.mp4 | yes | yes | _expected yes_ | unknown | healthy limited |
| vp9_aac.mp4 | no: codec not supported | yes | _expected yes, needs extension_ | yes | healthy limited |
| wmv2_wma.wmv | no: container not supported | no: container not supported | _expected unknown_ | yes | healthy limited |
<!-- macOS end -->
