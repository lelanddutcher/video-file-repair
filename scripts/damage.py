"""Damages a healthy video file in fixed ways. The quality gate (quality-gate.py) and the seeds of
the fuzz targets (crates/footagefix-core/fuzz/seeds.py) use it."""
import os
import random
import struct
import subprocess
import sys

FFMPEG = os.environ.get("FOOTAGEFIX_FFMPEG") or "ffmpeg"
FFPROBE = os.environ.get("FOOTAGEFIX_FFPROBE") or "ffprobe"
# The ffmpeg options of a fragmented MP4: a small index in front of each stretch of media.
FRAG = "-movflags frag_keyframe+empty_moov+default_base_moof"

DAMAGE = {
    "cut": "the file ends at 60 %",
    "no-index": "the index (moov) is gone; for a fragmented file its first index",
    "zero-start": "the first 64 KiB are zeros",
    "zero-middle": "a tenth of the media, in the middle, is zeros",
    "zero-middle-no-index": "zeros in the middle and no index",
    "no-header": "only the media data is left: no file header, no index",
    "cut-index": "the file ends inside the index",
    "flip-media": "24 single bits flipped in the media",
    "flip-index": "6 single bits flipped in the index",
}


def run(cmd, timeout=600, ok=False):
    r = subprocess.run(cmd, stdin=subprocess.DEVNULL, capture_output=True, timeout=timeout)
    if ok and r.returncode != 0:
        sys.exit("failed: %s\n%s" % (" ".join(map(str, cmd)), r.stderr.decode(errors="replace")[-3000:]))
    return r


def boxes(data):
    """Top-level boxes of an MP4: (type, start, header length, end)."""
    out, at = [], 0
    while at + 8 <= len(data):
        size, kind = struct.unpack(">I4s", data[at:at + 8])
        head = 8
        if size == 1:
            size, head = struct.unpack(">Q", data[at + 8:at + 16])[0], 16
        elif size == 0:
            size = len(data) - at
        if size < head:
            break
        out.append((kind.decode("latin1"), at, head, at + size))
        at += size
    return out


def damages_for(name):
    """The damage types that mean something for this container."""
    if not name.endswith((".mp4", ".mov")):
        return ["cut", "zero-start", "zero-middle", "flip-media"]
    if "frag" in name:
        return ["cut", "no-index", "zero-start", "zero-middle", "flip-media"]
    if "faststart" in name:
        return ["cut", "zero-start", "zero-middle", "flip-index"]
    return list(DAMAGE)


def damage(data, kind, name):
    """Returns (damaged bytes, kept source ranges, damaged source ranges)."""
    data = bytearray(data)
    n = len(data)
    media, moov = (0, n), None
    if name.endswith((".mp4", ".mov")):
        bx = boxes(data)
        moov = next((b[1], b[3]) for b in bx if b[0] == "moov")
        md = [b for b in bx if b[0] == "mdat"]
        media = (md[0][1] + md[0][2], md[-1][3])
    span = media[1] - media[0]
    keep, bad = [(0, n)], []
    rng = random.Random(name + kind)
    if kind == "cut":
        keep = [(0, int(n * 0.6) | 1)]
    if kind in ("zero-middle", "zero-middle-no-index"):
        bad = [(media[0] + int(span * 0.45), media[0] + int(span * 0.55))]
    if kind == "zero-start":
        bad = [(0, 65536)]
    if kind in ("no-index", "zero-middle-no-index"):
        keep = [(0, moov[0]), (moov[1], n)]
    if kind == "no-header":
        keep = [media]
    if kind == "cut-index":
        keep = [(0, (moov[0] + moov[1]) // 2)]
    flips = []
    if kind == "flip-media":
        flips = [rng.randrange(*media) for _ in range(24)]
    if kind == "flip-index":
        flips = [rng.randrange(moov[0] + 8, moov[1]) for _ in range(6)]
    for a, b in bad:
        data[a:b] = bytes(b - a)
    for at in flips:
        data[at] ^= 1 << rng.randrange(8)
        bad.append((at, at + 1))
    return b"".join(data[a:b] for a, b in keep if b > a), keep, bad
