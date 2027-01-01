# Weak cases

What the quality gate (`quality-gate.md`) found on its first run, 2026-12-22, as facts for whoever works on
the engine. The baseline holds the number of every case. When you fix one, accept the better numbers
and delete its entry here.

"Without a clip" is left out where the file cannot tell: ffmpeg's encoder settings are in no built-in
profile, so H.264, HEVC and AV1 give no right picture there. The label stays `partly` or the repair
fails, which is honest.

## The label promises more than the file holds

None of the 337 cases since #110 (50 on the first run).

## Sound and picture apart

1. **Fragmented files with a zeroed start** are 0.3 to 1.0 s out of step.

## No repair

2. **ProRes and AV1 with no header or a zeroed start** are "not a video file FootageFix recognizes", also with a clip.
    The index at the end of a `zero-start` file is whole.
3. **A fragmented file without its first index** fails, also with a clip.
4. **MKV and AVI with a zeroed start** fail, also with a clip.

## Broken pictures that stay in

5. **ProRes and AV1 with flipped bits** (`flip-media`) keep 14 to 20 broken pictures. Their decoders say nothing about them, and
   ProRes data has no end mark a stricter reader could test. The label is `partly` and the report says that other pictures may be
   broken too.
6. **Transport streams, MKV and AVI with flipped bits** keep 5 to 35 broken pictures. `codec/strict` reads MP4 and MOV only.
7. **H.264 with mixed frame and field blocks (MBAFF) or 4:4:4** is judged by the decoder alone, which misses about one broken
   picture in three. Such a file can be called healthy. A repaired one says that other pictures may be broken too. The gate has
   no such clip.
8. **Single flipped bits in H.264 with variable-length codes** (CAVLC; many Canon EOS cameras and baseline-profile recorders): a third
   leave data that is valid and wrong, which nothing can tell. Such a file can be called healthy; a repaired one carries
   the same warning. Overwritten stretches are all found. The gate has no such clip.
9. **A flipped bit in the decoder settings after which everything still decodes** is not seen: the pictures can be wrong, and
   nothing in the file says so.
10. **Index values that contradict each other without one clear correction** stay as they are. Of 84 sets of six random flips,
   70 came back complete, 13 were labelled `partly` and 1 failed. None had a label that was too good.
11. **A flipped bit in the header of the first or last fragment** that makes it unreadable: the file is called healthy with the note
   that damage cannot be ruled out, and nothing is written. Any other fragment with such a header is left out. The case
   `hevc-aac-frag-50.mp4/flip-media` stays "unproven" on the gate's computer.

## Since the first run

- Flipped bits in the media of MP4 and MOV (`salvage`) and in the index (`mp4/mend.rs`): every H.264 and HEVC case
  but one (number 11) now gives a file without a broken picture, and all 23 `flip-index` cases come back whole. Before, all
  media cases failed or were "not proven healthy", and 6 index cases failed. HEVC shows up to 9 pictures fewer than the gate counts as
  possible: they stand before a keyframe and build on the damaged group before it, which the gate does not know. The
  gate therefore calls some of these cases worse; the baseline keeps their old numbers until the owner accepts the new ones.
- "Its first frame does not decode" no longer depends on the number of CPUs (`-threads 1` in `ffmpeg::first_frame`).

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

## Found beside the matrix

12. **A cut fragment that loses exactly one sample** can be refused: "the rebuilt fragment header leaves too little
    room for padding" (`plan_trim`). A run that lists only sizes gets 4 bytes shorter, and a padding box needs 8.
