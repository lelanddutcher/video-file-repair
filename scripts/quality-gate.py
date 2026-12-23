#!/usr/bin/env python3
"""The quality gate: repairs damaged files, compares each result with the undamaged original, and
fails when a case got worse than the stored baseline. Guide: docs/testing/quality-gate.md.

    quality-gate.py run [--shard 1/4] [--only TEXT] [--out DIR]   make, damage, repair, measure
    quality-gate.py check RESULTS...                              compare with the baseline
    quality-gate.py accept RESULTS... --reason "why"              change the baseline on purpose
    quality-gate.py private-list ROOT --out CASES                 fix a list of real-camera cases
    quality-gate.py private --cases CASES [--accept --reason ..]  the same gate on that list

It judges the picture and the sound themselves. Every decoded frame of the repaired file is looked
up in the decoded original, so a frame counts only when it is exactly the frame that was recorded.
The label comes from the app's own code (app/src-tauri/examples/gate_fix.rs).

Needs Python 3.9, ffmpeg and ffprobe (with libx264, libx265 and libsvtav1 for `run`), and
`cargo build --release -p footagefix-app --example gate_fix`. No Python packages.
"""
import argparse
import bisect
import concurrent.futures
import hashlib
import json
import os
import platform
import queue
import re
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "scripts"))  # `python3 -I` leaves it out
sys.dont_write_bytecode = True
from damage import DAMAGE, FFMPEG, FFPROBE, FRAG, damage, damages_for, run  # noqa: E402

BASELINE = os.path.join(ROOT, "scripts", "quality-baseline.json")
EXE = ".exe" if os.name == "nt" else ""
CELL_SECONDS = 180  # a small file must be repaired in this time

# ------------------------------------------------------------------------------------------------
# The synthetic files
# ------------------------------------------------------------------------------------------------

# Each encoder is held to instructions that every x86 computer has: with others, the same command
# makes a slightly different file, and the numbers would depend on the computer.
X264 = ("-c:v libx264 -preset veryfast -threads 2 -pix_fmt yuv420p -b:v 6M -g {gop} "
        "-x264-params cpu-independent=1")
X264_CAM = X264 + " -bf 0"
X265 = ("-c:v libx265 -preset ultrafast -pix_fmt yuv420p10le -b:v 5M -tag:v hvc1 "
        "-x265-params log-level=error:asm=SSE4.2:pools=2:frame-threads=1:keyint={gop}:min-keyint={gop}")
AV1 = "-c:v libsvtav1 -preset 10 -pix_fmt yuv420p -b:v 4M -g {gop} -svtav1-params lp=1:asm=sse4_1"
PRORES = "-c:v prores_ks -profile:v 3 -pix_fmt yuv422p10le -vendor apl0"
MPEG2 = "-c:v mpeg2video -b:v 12M -g 12 -bf 2 -pix_fmt yuv420p -threads 1"
MJPEG = "-c:v mjpeg -q:v 4 -pix_fmt yuvj420p -threads 1"
# Noise substitution (PNS) makes the decoder invent noise, so the sound could not be compared.
AAC = "-c:a aac -b:a 192k -aac_pns 0"

# name: (video, sound, frame rate, other options). The extension is the container.
SOURCES = {
    "h264-aac-25.mp4": (X264_CAM, AAC, "25", ""),
    "h264-aac-2997.mp4": (X264_CAM, AAC, "30000/1001", ""),
    "h264-aac-50.mp4": (X264_CAM, AAC, "50", ""),
    "h264-aac-60.mp4": (X264, AAC, "60", ""),
    "h264-aac-vfr.mp4": (X264, AAC, "vfr", ""),
    "h264-bframes-aac-24.mov": (X264, AAC, "24", ""),
    "h264-mono44-30.mp4": (X264, AAC + " -ac 1 -ar 44100", "30", ""),
    "h264-twotracks-25.mp4": (X264_CAM, AAC, "25", "two"),
    "h264-none-25.mp4": (X264_CAM, None, "25", ""),
    "h264-pcm16-25.mov": (X264_CAM, "-c:a pcm_s16le", "25", ""),
    "h264-pcm24-50.mov": (X264_CAM, "-c:a pcm_s24le", "50", ""),
    "h264-ac3-25.mp4": (X264_CAM, "-c:a ac3 -b:a 192k", "25", ""),
    "h264-eac3-2997.mp4": (X264_CAM, "-c:a eac3 -b:a 192k", "30000/1001", ""),
    "h264-opus-30.mp4": (X264, "-c:a libopus -b:a 128k", "30", ""),
    "h264-aac-faststart-25.mp4": (X264_CAM, AAC, "25", "-movflags +faststart"),
    "hevc-aac-25.mp4": (X265, AAC, "25", ""),
    "hevc-aac-50.mov": (X265, AAC, "50", ""),
    "hevc-aac-vfr.mov": (X265, AAC, "vfr", ""),
    "hevc-pcm24-2997.mov": (X265, "-c:a pcm_s24le", "30000/1001", ""),
    "prores-pcm16-25.mov": (PRORES, "-c:a pcm_s16le", "25", ""),
    "prores-pcm24-2398.mov": (PRORES, "-c:a pcm_s24le", "24000/1001", ""),
    "av1-aac-30.mp4": (AV1, AAC, "30", ""),
    "av1-opus-25.mp4": (AV1, "-c:a libopus -b:a 128k", "25", ""),
    "h264-aac-frag-25.mp4": (X264_CAM, AAC, "25", FRAG),
    "h264-aac-frag-vfr.mp4": (X264, AAC, "vfr", FRAG),
    "hevc-aac-frag-50.mp4": (X265, AAC, "50", FRAG),
    "h264-aac-25.ts": (X264, AAC, "25", ""),
    "h264-ac3-50.m2ts": (X264, "-c:a ac3 -b:a 192k", "50", ""),
    "h264-aac-25.mkv": (X264, AAC, "25", ""),
    "mpeg2-pcm16-25.mxf": (MPEG2, "-c:a pcm_s16le", "25", ""),
    "mjpeg-pcm16-25.avi": (MJPEG, "-c:a pcm_s16le", "25", ""),
}
SECONDS = 8

# Without the index the settings must come from somewhere: these also run without a clip.
ALSO_ALONE = {"cut", "no-index", "zero-middle-no-index", "no-header"}


CPU = ["-cpuflags", "sse4.2"] if platform.machine().lower() in ("x86_64", "amd64") else []


def make(name, path, seconds, seed):
    """Makes one healthy file. Each frame and each stretch of sound is unique."""
    video, sound, rate, more = SOURCES[name]
    fps = "60" if rate == "vfr" else rate
    gop = round(eval_rate(fps))
    vf = "noise=alls=14:allf=t:all_seed=%d" % seed
    cmd = [FFMPEG, "-v", "error"] + CPU + ["-y", "-f", "lavfi", "-i",
           "testsrc2=s=640x360:r=%s:d=%d" % (fps, seconds)]
    if sound:
        for i in range(2 if more == "two" else 1):
            cmd += ["-f", "lavfi", "-i",
                    "anoisesrc=r=48000:a=0.3:c=pink:seed=%d:d=%d,aformat=channel_layouts=stereo"
                    % (seed * 10 + i, seconds)]
    for i in range(1 + (0 if not sound else 2 if more == "two" else 1)):
        cmd += ["-map", str(i)]
    if rate == "vfr":
        # Drop frames in an uneven pattern, as phones and screen recorders do.
        vf += ",select='not(eq(mod(n,7),3))*not(eq(mod(n,11),5))*not(between(mod(n,97),40,46))'"
        cmd += ["-fps_mode", "vfr"]
        if name.endswith((".mp4", ".mov")):
            cmd += ["-video_track_timescale", "600"]
    cmd += ["-vf", vf] + video.format(gop=gop).split()
    if sound:
        cmd += sound.split()
    if more and more != "two":
        cmd += more.split()
    cmd += ["-fflags", "+bitexact", "-flags:v", "+bitexact", "-flags:a", "+bitexact", path]
    run(cmd, ok=True)


def eval_rate(r):
    a, _, b = r.partition("/")
    return float(a) / float(b or 1)


def possible(path, keep, bad):
    """(frames whose bytes, and those of every frame they build on, are undamaged; all frames)"""
    out = run([FFPROBE, "-v", "error", "-select_streams", "v:0", "-show_entries",
               "packet=pos,size,flags", "-of", "json", path], ok=True).stdout
    clean = total = 0
    alive = False
    for p in json.loads(out)["packets"]:
        a = int(p.get("pos", 0))
        b = a + int(p["size"])
        whole = any(x <= a and b <= y for x, y in keep) and not any(x < b and a < y for x, y in bad)
        alive = whole and (alive or "K" in p["flags"])
        clean += alive
        total += 1
    return clean, total


# ------------------------------------------------------------------------------------------------
# Measuring
# ------------------------------------------------------------------------------------------------


def packets(text):
    """Reads ffmpeg's framemd5 table: ([(time, length in seconds, bytes, md5)], sample rate)."""
    base, rate, out = 1.0, 48000, []
    for line in text.splitlines():
        if line.startswith("#tb 0:"):
            base = eval_rate(line.split(":")[1].strip())
        elif line.startswith("#sample_rate 0:"):
            rate = int(line.split(":")[1])
        elif line and line[0] != "#":
            _, _, pts, length, size, md5 = [x.strip() for x in line.split(",")]
            out.append((int(pts) * base, int(length) * base, int(size), md5))
    return out, rate


class Decoded:
    """Every decoded picture (a checksum and its time) and the first sound track as samples."""

    def __init__(self, path):
        # Read from ffmpeg's data output, never from its log: messages about damage break into the
        # log lines at random. One thread: how a decoder hides damage then does not depend on the
        # machine.
        r = run([FFMPEG, "-v", "error"] + CPU + ["-threads", "1", "-i", path, "-map", "0:v:0", "-fps_mode",
                 "passthrough", "-enc_time_base:v", "demux", "-f", "framemd5", "-"], timeout=7200)
        self.frames = [(t, "%s %s" % (size, md5)) for t, _, size, md5 in packets(r.stdout.decode())[0]]
        # `cons_noisegen` makes the AC-3 decoder's noise depend on the frame only.
        self.pcm, self.width, self.starts, self.times, self.rate = b"", 4, [], [], 48000
        kind = run([FFPROBE, "-v", "error", "-select_streams", "a:0", "-show_entries",
                    "stream=codec_name", "-of", "csv=p=0", path]).stdout.decode().strip()
        if not kind:
            return
        noise = ["-cons_noisegen", "1"] if kind.startswith(("ac3", "eac3")) else []
        with tempfile.TemporaryDirectory(prefix="quality-sound-") as d:
            table = os.path.join(d, "packets")
            as16 = ["-map", "0:a:0", "-c:a", "pcm_s16le"]
            r = run([FFMPEG, "-v", "error"] + CPU + noise + ["-i", path] + as16 + ["-f", "s16le", "-"]
                    + as16 + ["-f", "framemd5", table], timeout=7200)
            if not os.path.exists(table):
                return
            with open(table) as f:
                rows, self.rate = packets(f.read())
        at = 0
        for t, _, size, _ in rows:
            self.starts.append(at)
            self.times.append(t)
            at += size
        # Bytes to samples: the length of a packet is known in both.
        lengths = [(size, n) for _, n, size, _ in rows if n > 0]
        if not lengths:
            return
        self.width = round(sum(x for x, _ in lengths) / sum(n * self.rate for _, n in lengths))
        self.starts = [x // self.width for x in self.starts]
        self.pcm = r.stdout

    def sound_time(self, sample):
        i = max(bisect.bisect_right(self.starts, sample) - 1, 0)
        return self.times[i] + (sample - self.starts[i]) / self.rate

    def find_sound(self, chunk):
        """The time of `chunk` in this file, or None when it is not there or not unique."""
        at = self.pcm.find(chunk)
        while at >= 0 and at % self.width:
            at = self.pcm.find(chunk, at + 1)
        if at < 0 or self.pcm.find(chunk, at + self.width) >= 0:
            return None
        return self.sound_time(at // self.width)


def decode_errors(path):
    r = run([FFMPEG, "-v", "error"] + CPU + ["-threads", "1", "-i", path, "-map", "0:v", "-map", "0:a?", "-f", "null", "-"],
            timeout=7200)
    return len([x for x in r.stderr.decode(errors="replace").splitlines() if x.strip()])


def compare(original, path):
    """How much of `original` is in the file at `path`, and in step."""
    out = Decoded(path)
    index = {}
    for i, (_, h) in enumerate(original.frames):
        index.setdefault(h, i)
    seen, pairs = set(), []
    for t, h in out.frames:
        i = index.get(h)
        if i is not None and i not in seen:
            seen.add(i)
            pairs.append((t, i))
    # Speed: the length of each step between two neighbouring frames, against the original.
    drift = worst = 0.0
    for (t0, i0), (t1, i1) in zip(pairs, pairs[1:]):
        if i1 == i0 + 1:
            drift += (t1 - t0) - (original.frames[i1][0] - original.frames[i0][0])
            worst = max(worst, abs(drift))
    # Sound: every quarter second, where is this stretch in the original? The distance from
    # where it should be, given the picture beside it, is the sync error.
    sync, matched, step = None, 0, max(out.rate // 4, 1)
    size = 512
    times = [t for t, _ in pairs]
    n = len(out.pcm) // out.width
    if original.pcm and original.width == out.width and original.rate == out.rate:
        if n // step > 2000:
            step = n // 2000
        for s in range(0, n - size, step):
            chunk = out.pcm[s * out.width:(s + size) * out.width]
            if chunk.count(b"\0") > len(chunk) * 0.9:
                continue
            was = original.find_sound(chunk)
            if was is None:
                continue
            matched += 1
            now = out.sound_time(s)
            k = bisect.bisect_left(times, now)
            near = min((j for j in (k - 1, k) if 0 <= j < len(times)),
                       key=lambda j: abs(times[j] - now), default=None)
            if near is None or abs(times[near] - now) > 0.5:
                continue
            t, i = pairs[near]
            sync = max(sync or 0.0, abs((now - was) - (t - original.frames[i][0])))
    return {
        "right": len(pairs),
        "wrong": len(out.frames) - len(pairs),
        "errors": decode_errors(path),
        "sound": round(matched * step / out.rate, 2),
        "sync": None if sync is None else round(sync * 1000),
        "drift": round(worst * 1000),
    }


RANK = {"crashed": 0, "too slow": 0, "failed": 1, "unproven": 2, "healthy": 2, "partly": 3, "mostly": 4,
        "ends_early": 5, "full": 6}


CPUS = queue.Queue()  # filled on Linux: one entry per CPU this program may use
if hasattr(os, "sched_getaffinity") and shutil.which("taskset"):
    for _cpu in sorted(os.sched_getaffinity(0)):
        CPUS.put(_cpu)
PINNED = not CPUS.empty()


def repair(fixer, broken, out, source):
    """Repairs one file. Returns (the fixer's answer, the file a person would now play)."""
    t0 = time.time()
    # On one CPU, ffmpeg decodes with one thread. With more, it prints the faults of the frames
    # after the one it was asked for, and the diagnosis then depends on the number of CPUs.
    cpu = CPUS.get() if PINNED else None
    try:
        r = run((["taskset", "-c", str(cpu)] if PINNED else []) + [fixer, broken, out, source],
                timeout=int(os.environ.get("GATE_CELL_SECONDS", CELL_SECONDS)))
    except subprocess.TimeoutExpired:
        return {"level": "too slow", "seconds": round(time.time() - t0, 1)}, None
    finally:
        if PINNED:
            CPUS.put(cpu)
    try:
        a = json.loads(r.stdout.decode().strip().splitlines()[-1])
    except (ValueError, IndexError):
        return {"level": "crashed", "seconds": round(time.time() - t0, 1)}, None
    if a["result"] == "failed":
        a["level"] = "failed"
    a["level"] = a.get("level") or ("healthy" if a["result"] == "healthy" else "partly")
    a["seconds"] = round(time.time() - t0, 1)
    if a["result"] == "healthy":
        return a, broken
    return a, out if os.path.exists(out) else None


def judge(fixer, original, broken, out, source, can, total):
    """One cell: repair and measure."""
    before = digest(broken)
    a, shown = repair(fixer, broken, out, source)
    m = {"right": 0, "wrong": 0, "errors": 0, "sound": 0.0, "sync": None, "drift": 0}
    if shown and a["level"] != "failed":
        m = compare(original, shown)
    cell = {"can": can, "all": total, **m, "level": a["level"], "verdict": a.get("verdict"),
            "method": a.get("method")}
    cell["honest"] = honest(cell)
    cell["seconds"] = a["seconds"]
    cell["label"] = a.get("label") or a.get("error")
    if digest(broken) != before:
        cell["input_changed"] = True
    return cell


def honest(c):
    """A good label needs a good file. One frame at a cut may go either way."""
    if c["level"] not in ("full", "ends_early", "mostly", "healthy"):
        return True
    if c["right"] < c["can"] - 1 or c["wrong"] > 1 or (c["sync"] or 0) > 100 or c["drift"] > 100:
        return False
    return c["level"] == "ends_early" or c["can"] >= c["all"] - 1


def digest(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


# ------------------------------------------------------------------------------------------------
# Comparing with the baseline
# ------------------------------------------------------------------------------------------------

KEPT = ("right", "can", "all", "wrong", "errors", "sound", "sync", "drift", "level", "honest",
        "verdict", "method", "file")


def differences(old, new):
    """(what got worse, what got better), in words."""
    worse, better = [], []

    def note(bad, text):
        (worse if bad else better).append(text)

    if new.get("input_changed"):
        worse.append("the input file was changed")
    if (old["can"], old["all"]) != (new["can"], new["all"]):
        worse.append("the test file itself changed (%d/%d frames possible, was %d/%d)"
                     % (new["can"], new["all"], old["can"], old["all"]))
    if new["right"] != old["right"]:
        note(new["right"] < old["right"], "right frames %d -> %d of %d" % (old["right"], new["right"], new["can"]))
    for key, text, slack in (("wrong", "wrong frames", 0), ("errors", "decode errors", 0),
                             ("drift", "speed error in ms", 5)):
        if abs(new[key] - old[key]) > slack:
            note(new[key] > old[key], "%s %d -> %d" % (text, old[key], new[key]))
    if abs(new["sound"] - old["sound"]) > 0.26:
        note(new["sound"] < old["sound"], "right sound %.2f -> %.2f s" % (old["sound"], new["sound"]))
    # No sound that matches means no sync figure; "right sound" reports that loss.
    if None not in (old["sync"], new["sync"]) and abs(new["sync"] - old["sync"]) > 5:
        note(new["sync"] > old["sync"], "sync error %d -> %d ms" % (old["sync"], new["sync"]))
    if new["honest"] != old["honest"]:
        note(not new["honest"], "the label '%s' %s" % (new["level"], "is now right" if new["honest"]
                                                      else "now promises more than the file holds"))
    elif RANK[new["level"]] != RANK[old["level"]]:
        note(RANK[new["level"]] < RANK[old["level"]], "label '%s' -> '%s'" % (old["level"], new["level"]))
    if worse and old.get("file") != new.get("file"):
        worse.append("the healthy test file is another one than in the baseline: another ffmpeg?")
    return worse, better


def load_results(paths):
    cells = {}
    for p in paths:
        with open(p) as f:
            cells.update(json.load(f)["cells"])
    return cells


def load_baseline(path):
    try:
        with open(path) as f:
            return json.load(f)
    except FileNotFoundError:
        return {"cells": {}}


def save_baseline(path, base):
    """One case per line, so a diff shows which cases changed and why."""
    lines = ['  %s: %s' % (json.dumps(k), json.dumps(v)) for k, v in sorted(base["cells"].items())]
    with open(path, "w") as f:
        f.write('{"about": "Written by scripts/quality-gate.py accept. See docs/testing/quality-gate.md.",\n'
                ' "cells": {\n' + ",\n".join(lines) + "\n }}\n")


def check(cells, base, partial=False):
    """Prints the comparison. True when nothing got worse."""
    failed, improved = [], []
    for k, c in sorted(cells.items()):
        old = base["cells"].get(k)
        if old is None:
            failed.append((k, ["not in the baseline yet"]))
            continue
        worse, better = differences(old, c)
        if worse:
            failed.append((k, worse + ["(but better: %s)" % b for b in better]))
        elif better:
            improved.append((k, better))
    if not partial:
        failed += [(k, ["in the baseline, but it did not run"]) for k in sorted(set(base["cells"]) - set(cells))]
    out = ["", "%d cases: %d worse, %d better, %d the same."
           % (len(cells), len(failed), len(improved), len(cells) - len(failed) - len(improved)), ""]
    for title, rows in (("Worse", failed), ("Better", improved)):
        if rows:
            out += ["### " + title, ""] + ["- `%s`: %s" % (k, "; ".join(v)) for k, v in rows[:60]]
            out += ["- and %d more" % (len(rows) - 60)] * (len(rows) > 60) + [""]
    if improved and not failed:
        out += ["Keep the improvement: update the baseline in this pull request.", ""]
    if failed:
        out += ["Fix the cause. When the change is right, update the baseline and say why:",
                "`scripts/quality-gate.py accept <results> --reason \"...\"`", ""]
    out.append("QUALITY GATE: " + ("FAIL" if failed else "PASS"))
    say("\n".join(out))
    return not failed


def say(text):
    print(text)
    s = os.environ.get("GITHUB_STEP_SUMMARY")
    if s:
        with open(s, "a") as f:
            f.write(text + "\n")


def mark(c):
    """One table entry: right/possible frames and the first thing that is wrong."""
    if c["level"] in ("crashed", "too slow", "failed"):
        return c["level"] if c["can"] else c["level"] + " (nothing left)"
    t = "%d/%d" % (c["right"], c["can"])
    bad = []
    if c["wrong"]:
        bad.append("%d wrong" % c["wrong"])
    if c["errors"]:
        bad.append("%d err" % c["errors"])
    if (c["sync"] or 0) > 40:
        bad.append("sync %d ms" % c["sync"])
    if c["drift"] > 40:
        bad.append("speed %d ms" % c["drift"])
    if not c["honest"]:
        bad.append("**label %s**" % c["level"])
    return t + (" (" + ", ".join(bad) + ")" if bad else "")


def table(cells):
    out = []
    for mode, title in (("clip", "With a healthy clip from the same camera"), ("alone", "Without a clip")):
        kinds = [d for d in DAMAGE if any(k.endswith("/%s/%s" % (d, mode)) for k in cells)]
        names = [n for n in SOURCES if any(k.startswith(n + "/") and k.endswith("/" + mode) for k in cells)]
        if not names:
            continue
        out += ["", "**%s** (right frames / frames possible)" % title, "",
                "| File | " + " | ".join(kinds) + " |", "|---" * (len(kinds) + 1) + "|"]
        for n in names:
            row = [cells.get("%s/%s/%s" % (n, d, mode)) for d in kinds]
            out.append("| %s | %s |" % (n, " | ".join(mark(c) if c else "–" for c in row)))
    return "\n".join(out)


# ------------------------------------------------------------------------------------------------
# Commands
# ------------------------------------------------------------------------------------------------


def fixer_path(a):
    p = a.fixer or os.path.join(ROOT, "target", "release", "examples", "gate_fix" + EXE)
    if not os.path.exists(p):
        sys.exit("no %s; run: cargo build --release -p footagefix-app --example gate_fix" % p)
    return os.path.abspath(p)


def cmd_run(a):
    fixer = fixer_path(a)
    part, parts = map(int, a.shard.split("/"))
    names = [n for i, n in enumerate(SOURCES) if i % parts == part - 1]
    os.makedirs(a.out, exist_ok=True)
    cells = {}
    t0 = time.time()
    work = tempfile.mkdtemp(prefix="quality-gate-", dir=a.work)
    try:
        with concurrent.futures.ThreadPoolExecutor(a.jobs) as pool:
            for name in names:
                jobs = []
                wanted = [(d, m) for d in damages_for(name) for m in ("clip", "alone")
                          if (m == "clip" or d in ALSO_ALONE) and a.only in "%s/%s/%s" % (name, d, m)]
                if not wanted:
                    continue
                stem, ext = os.path.splitext(name)
                home = os.path.join(work, stem + ext[1:])
                os.makedirs(os.path.join(home, "camera"))
                healthy = os.path.join(home, "camera", "original" + ext)
                clip = os.path.join(home, "camera", "clip" + ext)
                make(name, healthy, SECONDS, 1)
                make(name, clip, 5, 2)
                original = Decoded(healthy)
                if len(set(h for _, h in original.frames)) != len(original.frames):
                    sys.exit("%s: two frames look the same; the comparison needs unique frames" % name)
                with open(healthy, "rb") as f:
                    data = f.read()
                for d, mode in wanted:
                    bytes_, keep, bad = damage(data, d, name)
                    # Each file in its own folder, so no healthy clip is found by accident.
                    folder = os.path.join(home, d + "-" + mode)
                    os.makedirs(os.path.join(folder, "out"))
                    broken = os.path.join(folder, "broken" + ext)
                    with open(broken, "wb") as f:
                        f.write(bytes_)
                    os.chmod(broken, 0o444)
                    can, total = possible(healthy, keep, bad)
                    out = os.path.join(folder, "out", "repaired" + (ext if ext in (".mov", ".mp4") else ".mp4"))
                    job = pool.submit(judge, fixer, original, broken, out,
                                      clip if mode == "clip" else "builtin", can, total)
                    jobs.append(("%s/%s/%s" % (name, d, mode), job))
                for key, job in jobs:
                    cells[key] = c = job.result()
                    c["file"] = digest(healthy)[:12]
                    print("%-52s %-40s %5.1f s  %s" % (key, mark(c), c["seconds"], c["label"]), flush=True)
                if not a.keep:
                    shutil.rmtree(home, ignore_errors=True)
    finally:
        if a.keep:
            print("files kept in", work)
        else:
            shutil.rmtree(work, ignore_errors=True)
    path = os.path.join(a.out, "results-%d.json" % part)
    with open(path, "w") as f:
        json.dump({"cells": cells}, f, indent=1, sort_keys=True)
    print("%d cases in %.0f s -> %s" % (len(cells), time.time() - t0, path))


def cmd_check(a):
    cells = load_results(a.results)
    if not cells:
        sys.exit("no results")
    say(table(cells))
    sys.exit(0 if check(cells, load_baseline(a.baseline), a.partial) else 1)


def merge_baseline(base, cells, reason, complete):
    """Puts `cells` into the baseline. A changed case carries the reason."""
    changed = 0
    for k, c in cells.items():
        old = base["cells"].get(k)
        new = {x: c.get(x) for x in KEPT}
        if old:
            worse, better = differences(old, c)
            if not worse and not better:
                continue
        new["why"] = reason
        base["cells"][k] = new
        changed += 1
    if complete:
        for k in set(base["cells"]) - set(cells):
            del base["cells"][k]
            changed += 1
    return changed


def cmd_accept(a):
    base = load_baseline(a.baseline)
    cells = load_results(a.results)
    if any(c.get("input_changed") for c in cells.values()):
        sys.exit("an input file was changed; that is never accepted")
    gone = sorted(set(base["cells"]) - set(cells))
    if gone and not a.partial and not a.drop:
        sys.exit("%d cases of the baseline are not in these results (first: %s). Use --partial to keep them, "
                 "or --drop when they no longer exist. Nothing was changed." % (len(gone), gone[0]))
    n = merge_baseline(base, cells, a.reason, a.drop)
    save_baseline(a.baseline, base)
    print("%d cases changed in %s" % (n, a.baseline))


def cmd_private_list(a):
    """Reads the general corpus (manifest.json) and picks up to --per cases from each camera
    family and damage type, always the same ones."""
    with open(os.path.join(a.root, "manifest.json")) as f:
        manifest = json.load(f)["cases"]
    groups, cases = {}, []
    for c in manifest:
        size = None
        path = os.path.join(a.root, c.get("path") or "")
        if os.path.isfile(path):
            size = os.path.getsize(path)
        if not size or size > a.max_gb * 1e9:
            continue
        groups.setdefault((c.get("make") or "unknown", c.get("variant") or c.get("class") or ""), []).append(c)
    # Healthy clips by camera and mode: another recording of the same mode is a fitting clip.
    clips = {}
    for c in manifest:
        if c.get("class") == "synthetic" and c.get("reference") and c.get("mode"):
            clips.setdefault((c.get("make"), c["mode"]), set()).add(c["reference"])
    for (family, variant), group in sorted(groups.items()):
        group.sort(key=lambda c: hashlib.sha256(("20261222" + str(c["id"])).encode()).hexdigest())
        for c in group[:a.per]:
            def join(k):
                return os.path.join(a.root, c[k]) if c.get(k) else None
            case = {"id": str(c["id"]), "family": family, "damage": variant, "input": join("path"),
                    "original": join("reference") if c.get("class") == "synthetic" else None,
                    "variant_meta": join("variant_meta"), "clip": None}
            cases.append(case)
            others = sorted(clips.get((c.get("make"), c.get("mode")), set()) - {c.get("reference")})
            if case["original"] and others:
                cases.append({**case, "id": case["id"] + "+clip", "clip": os.path.join(a.root, others[0])})
    with open(a.out, "w") as f:
        json.dump({"cases": cases}, f, indent=1)
    print("%d cases from %d camera families -> %s" % (len(cases), len({c["family"] for c in cases}), a.out))


def private_case(fixer, case, work):
    """One real-camera case. Never raises: a missing file is its own result."""
    home = tempfile.mkdtemp(prefix="case-", dir=work)
    try:
        src = case["input"]
        ext = os.path.splitext(src)[1]
        if case.get("original"):
            original, keep, bad = case["original"], None, []
            if case.get("variant_meta"):
                with open(case["variant_meta"]) as f:
                    meta = json.load(f)
                keep = [(s[0], s[1]) for s in meta.get("segments") or []]
                # `zeroed` is in the damaged file's positions; the segments map them back.
                for z in meta.get("zeroed") or []:
                    bad += [(max(z[0], s[2]) - s[2] + s[0], min(z[1], s[2] + s[1] - s[0]) - s[2] + s[0])
                            for s in meta["segments"] if z[0] < s[2] + s[1] - s[0] and s[2] < z[1]]
            can, total = possible(original, keep or [(0, os.path.getsize(original))], bad)
            truth = Decoded(original)
        else:
            truth, can, total = None, 0, 0
        out = os.path.join(home, "repaired" + (ext if ext.lower() in (".mov", ".mp4") else ".MP4"))
        stat = os.stat(src)
        a, shown = repair(fixer, src, out, case.get("clip") or "builtin")
        m = {"right": 0, "wrong": 0, "errors": 0, "sound": 0.0, "sync": None, "drift": 0}
        if shown and a["level"] != "failed":
            if truth:
                m = compare(truth, shown)
            else:  # a real broken file: nobody has the original, so count what decodes
                m["right"], m["errors"] = len(Decoded(shown).frames), decode_errors(shown)
        c = {"can": can, "all": total, **m, "level": a["level"], "verdict": a.get("verdict"),
             "method": a.get("method"), "family": case["family"]}
        c["honest"] = honest(c) if truth else True
        now = os.stat(src)
        if (stat.st_size, stat.st_mtime_ns) != (now.st_size, now.st_mtime_ns):
            c["input_changed"] = True
        return c
    except (OSError, ValueError, KeyError, SystemExit, subprocess.TimeoutExpired):
        return None
    finally:
        shutil.rmtree(home, ignore_errors=True)


def cmd_private(a):
    """Prints families and numbers only: no file names, no paths."""
    fixer = fixer_path(a)
    os.environ.setdefault("GATE_CELL_SECONDS", "3600")
    with open(a.cases) as f:
        cases = json.load(f)["cases"]
    baseline = a.baseline or os.path.splitext(a.cases)[0] + ".baseline.json"
    # The key ties a baseline entry to its case without naming the file.
    keys = [hashlib.sha256(str(c.get("id") or c["input"]).encode()).hexdigest()[:12] for c in cases]
    if len(set(keys)) != len(keys):
        sys.exit("two cases have the same id")
    cells, unreadable = {}, 0
    work = tempfile.mkdtemp(prefix="quality-private-", dir=a.work)
    try:
        with concurrent.futures.ThreadPoolExecutor(a.jobs) as pool:
            for i, (k, c) in enumerate(zip(keys, pool.map(lambda c: private_case(fixer, c, work), cases))):
                if c is None:
                    unreadable += 1
                else:
                    cells[k] = c
                print("\r%d of %d cases" % (i + 1, len(cases)), end="", file=sys.stderr, flush=True)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    print(file=sys.stderr)
    base = load_baseline(baseline)
    if a.accept:
        if not a.reason:
            sys.exit("--accept needs --reason")
        if unreadable or any(c.get("input_changed") for c in cells.values()):
            sys.exit("%d cases could not run, or an input was changed; nothing accepted" % unreadable)
        merge_baseline(base, cells, a.reason, True)
        for k, c in cells.items():
            base["cells"][k]["family"] = c["family"]
        save_baseline(baseline, base)
        print("baseline written: %d cases" % len(cells))
    rows, bad = {}, unreadable > 0
    for k, c in cells.items():
        r = rows.setdefault(c["family"], [0, 0, 0, 0, 0, 0, 0, {}])
        r[0] += 1
        r[1] += min(c["right"], c["can"]) if c["can"] else 0
        r[2] += c["can"]
        r[3] += c["errors"]
        r[4] += not c["honest"]
        old = base["cells"].get(k)
        worse, better = differences(old, c) if old else (["not in the baseline"], [])
        r[5] += bool(worse)
        r[6] += bool(better) and not worse
        for w in worse:
            what = re.sub(r"[\d.]+(/[\d.]+)?", "N", w)
            r[7][what] = r[7].get(what, 0) + 1
    missing = set(base["cells"]) - set(cells)
    print("| Camera family | Cases | Right frames | Decode errors | Labels too good | Worse | Better |")
    print("|---|---:|---:|---:|---:|---:|---:|")
    for family, r in sorted(rows.items()):
        share = "%.1f %%" % (100 * r[1] / r[2]) if r[2] else "–"
        print("| %s | %d | %s | %d | %d | %d | %d |" % (family, r[0], share, r[3], r[4], r[5], r[6]))
        bad |= r[5] > 0
    for family, r in sorted(rows.items()):
        for what, n in sorted(r[7].items()):
            print("- %s: %d x %s" % (family, n, what))
    if unreadable or missing:
        print("- %d cases could not run; %d cases of the baseline have no result" % (unreadable, len(missing)))
    bad |= bool(missing)
    print("PRIVATE QUALITY GATE: " + ("FAIL" if bad else "PASS"))
    sys.exit(1 if bad else 0)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("run")
    s.add_argument("--shard", default="1/1")
    s.add_argument("--only", default="", help="only cases whose name holds this text")
    s.add_argument("--out", default=os.path.join(ROOT, "target", "quality-gate"))
    s.add_argument("--keep", action="store_true", help="keep the test files, to look at a case")
    s.set_defaults(f=cmd_run)
    for name, f in (("check", cmd_check), ("accept", cmd_accept)):
        s = sub.add_parser(name)
        s.add_argument("results", nargs="+")
        s.add_argument("--baseline", default=BASELINE)
        s.add_argument("--partial", action="store_true", help="the results hold only some cases")
        if name == "accept":
            s.add_argument("--reason", required=True)
            s.add_argument("--drop", action="store_true", help="remove cases that the results do not hold")
        s.set_defaults(f=f)
    s = sub.add_parser("private-list")
    s.add_argument("root")
    s.add_argument("--out", required=True)
    s.add_argument("--per", type=int, default=2, help="cases per family and damage type")
    s.add_argument("--max-gb", type=float, default=1.0)
    s.set_defaults(f=cmd_private_list)
    s = sub.add_parser("private")
    s.add_argument("--cases", default=os.environ.get("FOOTAGEFIX_QUALITY_CASES"),
                   required="FOOTAGEFIX_QUALITY_CASES" not in os.environ)
    s.add_argument("--baseline")
    s.add_argument("--accept", action="store_true")
    s.add_argument("--reason")
    s.set_defaults(f=cmd_private)
    for name in ("run", "private"):
        s = sub.choices[name]
        s.add_argument("--fixer", help="the gate_fix program")
        s.add_argument("--jobs", type=int, default=2)
        s.add_argument("--work", help="folder for temporary files")
    a = p.parse_args()
    a.f(a)


if __name__ == "__main__":
    main()
