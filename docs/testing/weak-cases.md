# Weak cases

What the quality gate (`quality-gate.md`) found on its first run, 2026-12-22, as facts for whoever works on
the engine. The baseline holds the number of every case. When you fix one, accept the better numbers
and delete its entry here.

"Without a clip" is left out where the file cannot tell: ffmpeg's encoder settings are in no built-in
profile, so H.264, HEVC and AV1 give no right picture there. The label stays `partly` or the repair
fails, which is honest. The one exception is entry 5.

## The label promises more than the file holds

1. **Uneven frame lengths are rebuilt even, and the label says "Fully recovered".**
   `*-vfr.*` with `no-index`, `no-header`, `cut-index` and `cut`: sound and picture are up to 2.2 s apart after 8 s. With the index
   gone the lengths are gone too, but `cut-index` still has part of them. The note says that frame times are
   estimated; the label does not.
2. **A cut index loses frames and whole tracks, and the label says "Fully recovered".**
   `cut-index`: `prores-pcm16-25.mov` 152 of 200 frames, `prores-pcm24-2398.mov` 106 of 192, `h264-pcm24-50.mov` 75 of 400,
   `h264-pcm16-25.mov` 133 of 200, `h264-aac-50.mp4` 287 of 400, `h264-eac3-2997.mp4` 117 of 240. `remux` expects
   only the samples that the cut table still lists, scores 1000 and stops, so `generic_scan` never runs. The report
   says "no audio track" and "nothing more can be recovered". The size of the media data shows that there is
   more.
3. **Damaged data in files that are not checked is called healthy.** `zero-middle` for fragmented MP4 (all three)
   and `av1-opus-25.mp4`; `flip-media` for 19 of 30 files. A person is told that nothing is wrong, and half of
   the pictures or more are broken or missing. The first-second and last-seconds decode does not see the middle.
4. **`h264-pcm16-25.mov` without an index loses 55 of 200 frames** (`no-index`, `no-header`, `cut`), and the label says that
   the recording "ends early". The same picture with 24-bit sound or AAC gets every frame, so the scanner probably places
   video as 16-bit PCM.
5. **ProRes without a clip plays at the wrong speed** and is "Fully recovered": 1.3 s off after 8 s at 25 frames per second,
   1.6 s at 23.98. The frame header of these files has no frame rate, and the rate is then a guess.
6. **`h264-pcm16-25.mov/cut/alone` is "Recovered"** with 9 broken pictures and no right one.

## Sound and picture apart

7. **Damage in the middle and no index:** `zero-middle-no-index` is 0.8 to 2.3 s out of step for `h264-aac-50.mp4`, `h264-pcm16-25.mov`,
   `h264-pcm24-50.mov`, `hevc-aac-50.mov` and `hevc-pcm24-2997.mov`. The lost pictures are left out and the sound beside them stays. The same
   damage at 25 frames per second (`h264-aac-25.mp4`) is only 51 ms off.
8. **Fragmented files with a zeroed start** are 0.3 to 1.0 s out of step.

## No repair

9. **Single flipped bits in the media are never repaired.** Only 24 bits are wrong and half of the pictures are
   untouched. When the first picture is damaged, "no repair method applies"; when it is not, the file is
   called healthy (entry 3).
10. **"Its first frame does not decode" depends on the computer.** `ffmpeg::first_frame` lets ffmpeg use every CPU.
    ffmpeg then decodes the next pictures at the same time, and their errors count against the first one.
    `h264-aac-50.mp4/flip-media` is `failed` with many CPUs and `healthy` with one. `-threads 1` before `-i` makes it the same
    everywhere. The gate runs each repair on one CPU for this reason.
11. **ProRes and AV1 with no header or a zeroed start** are "not a video file FootageFix recognizes", also with a clip.
    The index at the end of a `zero-start` file is whole.
12. **A fragmented file without its first index** fails, also with a clip.
13. **Six flipped bits in the index** stop the repair of 6 of 23 files. `h264-pcm16-25.mov` gets 181 broken pictures.
14. **MKV and AVI with a zeroed start** fail, also with a clip.

## Since the first run

- MPEG transport streams (#91) and MXF (#105) are repaired: every possible picture for `cut`, `zero-start` and
  `zero-middle`, or all but two. `flip-media` shows 5 to 35 broken pictures.
- MKV and AVI (#108) are repaired: every possible picture for `cut` and `zero-middle`. `flip-media` shows 12 and 18
  broken pictures.
- A transport stream, MKV or AVI file cut at 60 % says "Recovered (ends 0.0 s early: not in this file)". Nothing in the file tells how long the
  recording was, so the label cannot know the 3 s that are missing, but "0.0 s" reads as if it did.

## Found beside the matrix

15. **A cut QuickTime file with more than 23 minutes of 48 kHz PCM sound cannot be repaired from its own index.** The engine refuses
    more than 67 million samples for one track (`MAX_EXPANDED_SAMPLES` in canon-dat), and PCM lists each frame of sound as
    a sample. To repeat: 1,600 s of `testsrc2` with `pcm_s16le` and `+faststart`, cut at 80 %. The message is "stsz describes
    implausibly many samples".
16. **A cut fragment that loses exactly one sample** can be refused: "the rebuilt fragment header leaves too little
    room for padding" (`plan_trim`). A run that lists only sizes gets 4 bytes shorter, and a padding box needs 8.
