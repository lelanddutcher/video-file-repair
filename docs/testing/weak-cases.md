# Weak cases

What the quality gate (`quality-gate.md`) found on its first run, 2026-12-22, as facts for whoever works on
the engine. The baseline holds the number of every case. When you fix one, accept the better numbers
and delete its entry here.

"Without a clip" is left out where the file cannot tell: ffmpeg's encoder settings are in no built-in
profile, so H.264, HEVC and AV1 give no right picture there. The label stays `partly` or the repair
fails, which is honest.

## The label promises more than the file holds

None of the 337 cases since #110 (50 on the first run).

## No repair

2. **Single flipped bits in the media are never repaired.** Only 24 bits are wrong and half of the pictures are
   untouched. The damage is found and named, and nothing is written; HEVC decoders do not report every
   broken picture, so there the label is "not proven healthy".
3. **"Its first frame does not decode" depends on the computer.** `ffmpeg::first_frame` lets ffmpeg use every CPU.
    ffmpeg then decodes the next pictures at the same time, and their errors count against the first one.
    `h264-aac-50.mp4/flip-media` is `failed` with many CPUs and `healthy` with one. `-threads 1` before `-i` makes it the same
    everywhere. The gate runs each repair on one CPU for this reason.
5. **AV1 with Opus sound and no index** fails without a clip. With a clip and no header the sound is left out.
6. **Six flipped bits in the index** stop the repair of 6 of 23 files. `h264-pcm16-25.mov` gets 181 broken pictures.

## Since the first run

- #110 (with #97, #99, #103, #104 and #107): a cut index no longer hides the rest of the recording;
  damage in the middle is found in every container; 16-bit sound no longer swallows pictures; uneven
  picture times come from the sound beside them (36 ms off instead of 2183); ProRes without a clip
  plays at the right speed; sound stays in step behind a hole. One case is left apart there:
  `h264-aac-vfr.mp4/zero-middle-no-index`, 0.5 s, because the times inside a hole are gone.
- MPEG transport streams (#91) and MXF (#105) are repaired: every possible picture for `cut`, `zero-start` and
  `zero-middle`, or all but two. `flip-media` shows 5 to 35 broken pictures.
- MKV and AVI (#108) are repaired: every possible picture for `cut` and `zero-middle`. `flip-media` shows 12 and 18
  broken pictures.
- A transport stream, MKV or AVI file cut at 60 % says "Recovered (ends 0.0 s early: not in this file)". Nothing in the file tells how long the
  recording was, so the label cannot know the 3 s that are missing, but "0.0 s" reads as if it did.

- #117: a cut QuickTime file with more than 23 minutes of 48 kHz PCM sound is repaired from its own index. It failed
  in release 0.1.1. The gate's clips are 8 s long, so the matrix cannot see such faults: #115 fixed another one, the
  refusal of every repaired file with more than 22 s of PCM sound (never released).

- #153: a zeroed or overwritten start is repaired in every container, with a healthy clip where the settings were only at
  the start (H.264 and HEVC in most MKV files and some AVI files, and fragmented files). ProRes, AV1, MKV and AVI failed, and
  fragmented files were 0.3 to 1.0 s out of step. ProRes and AV1 files without any header are found. All of these are
  copies that we damaged ("Lab").

## Found beside the matrix

8. **A cut fragment that loses exactly one sample** can be refused: "the rebuilt fragment header leaves too little
    room for padding" (`plan_trim`). A run that lists only sizes gets 4 bytes shorter, and a padding box needs 8.
