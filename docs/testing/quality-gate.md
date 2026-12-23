# The quality gate

Every change to the repair engine can make one kind of file better and another kind worse. The
**quality gate** repairs a fixed set of damaged files, compares each result with the undamaged
original, and fails when a case got worse than the last accepted result (the **baseline**).

There are two gates with the same rules:

| Gate | Files | Where |
|---|---|---|
| Synthetic | About 340 cases that ffmpeg makes from a test pattern | GitHub, on every pull request that changes the engine, and on `main` |
| Private | A fixed list of real camera files | One command on the machine that has them. Media never goes to GitHub |

## What a case is

A case is a file, a kind of damage, and what the repair may use:
`h264-aac-25.mp4/cut/clip` is an H.264 file with AAC sound at 25 frames per second, cut off, repaired
with a healthy clip from the same "camera". `alone` means no clip: only the file and the built-in
settings.

- **Files** (`SOURCES` in `scripts/quality-gate.py`): MP4, MOV, fragmented MP4, MPEG-TS, MKV, MXF and
  AVI; H.264, HEVC, ProRes, AV1, MPEG-2 and MJPEG; AAC, PCM, AC-3, E-AC-3, Opus, two tracks and no
  sound; 23.98 to 60 frames per second and uneven frame lengths (`vfr`).
- **Damage** (`scripts/damage.py`): the end cut off; no index; the first 64 KiB zero; a tenth of the media
  zero, with and without the index; no header at all; the index cut in half; single bits flipped in
  the media or in the index.

## What is measured

The gate does not trust the program's own report. It decodes the original and the result and looks up
every picture and every quarter second of sound in the original.

| Number | Meaning |
|---|---|
| `right` | Pictures that are exactly a picture of the original |
| `can` | Pictures that are possible: their bytes, and those of every picture they build on, are undamaged. Some codecs give more |
| `all` | Pictures in the original |
| `wrong` | Pictures in the result that the original does not have: broken or doubled |
| `errors` | Error lines of a full decode by ffmpeg |
| `sound` | Seconds of sound that are exactly the original's |
| `sync` | The largest distance between sound and picture, in milliseconds |
| `drift` | How far the speed of the picture is off at the worst point, in milliseconds |
| `level` | The label the app shows: `full` (Fully recovered), `ends_early`, `mostly`, `partly`; or `healthy` (nothing to repair), `unproven` (no damage found, and the app says that some kinds do not show), `failed`, `crashed`, `too slow` |
| `honest` | False when the label promises more than the file holds |

A case is **worse** when any of these is worse, when the label drops, or when it stops being honest. A
lower label that is now honest counts as better. An input file that changed always fails.

## The baseline

`scripts/quality-baseline.json` has one line for each case. **It records what the engine does today, weak
cases included.** A weak number there is a known fault, not a target. `docs/testing/weak-cases.md` lists
the causes.

When a pull request fails the gate:

1. Read the summary of the `quality` run. It names each case and each number that changed.
2. Look at one case: `scripts/quality-gate.py run --only h264-aac-25.mp4/cut/clip --keep`. The files stay
   in the folder it prints.
3. Fix the cause. When the change is right (for example, one case gives way to ten), accept it:

   ```sh
   gh run download <run id> -n quality-results -D target/quality-results
   scripts/quality-gate.py accept target/quality-results/*.json --reason "Zeroed frames are held, not skipped"
   ```

   Each changed line gets the reason (`why`), so the diff shows what changed and why. Never accept a
   worse case to get a green check.

When a case got **better**, accept the new number in the same pull request. If you do not, a later change
can lose it again and the gate will not see it. Use the numbers from GitHub, not from your own
computer: another ffmpeg makes slightly different files.

A new container or codec needs a line in `SOURCES`. The gate fails until its cases are accepted.
`accept` stops when the results lack a case of the baseline: `--partial` keeps those cases, `--drop` removes them.

## The gate on one machine

```sh
cargo build --release -p footagefix-app --example gate_fix
scripts/quality-gate.py run --jobs 4            # 10 to 20 minutes; or --only h264
scripts/quality-gate.py check target/quality-gate/results-1.json
```

## When a number changes from run to run

The same code must give the same numbers every time and on every x86 computer. When a case changes
and nobody touched the engine, look for the cause; do not accept the number. Run the case several times:

```sh
for i in 1 2 3; do scripts/quality-gate.py run --only <case> --out target/repeat-$i; done
scripts/quality-gate.py check --partial target/repeat-1/*.json     # and 2, and 3
```

`file` in the results is the checksum of the undamaged file. If it differs between two computers, the
encoder made another file; if it is the same, the repair or the measurement differs. Causes met so far:

- **Encoders** choose instructions by processor, and make a slightly different file. Each one is held to
  a common set (`X264`, `X265`, `AV1` and `CPU` in the script).
- **The number of CPUs** changes what ffmpeg reports about a damaged frame, and so the diagnosis. Each
  repair runs on one CPU.
- **ffmpeg's log** is not data. Messages of the decoder broke into the lines of `showinfo`, and a
  frame was lost now and then (17 or 18 broken frames for one identical file). Read `framemd5` output.
- **Weak checksums**: `showinfo` gave a damaged ProRes frame the checksum of the original. MD5 does not.

## The private gate

It needs the general corpus (`manifest.json`, healthy originals, damaged copies). Make the list once and
keep it with the corpus, outside this repository:

```sh
scripts/quality-gate.py private-list "$FOOTAGEFIX_SCAN_GENERAL" --out <private folder>/quality-cases.json
export FOOTAGEFIX_QUALITY_CASES=<private folder>/quality-cases.json
scripts/quality-gate.py private --accept --reason "First baseline, 0.1.1"     # once
scripts/quality-gate.py private                                                # before a release
```

- The list takes up to two cases for each camera family and kind of damage (`--per`), always the same
  ones, up to 1 GB each (`--max-gb`). A damaged copy also runs with a healthy clip when the corpus has another recording
  in the same mode. Real broken files have no original: for them the gate counts the pictures that decode.
- The list may also be written by hand: `{"cases": [{"id", "family", "input", "original", "clip"}]}`.
- The baseline is written next to the list. A case that got worse fails the gate even when its
  family's average got better.
- The output has camera families and numbers, and never a file name, so it can go into a release note
  or an issue.
- The corpus is only read. Repaired files go to a temporary folder (`--work`) and are deleted.
