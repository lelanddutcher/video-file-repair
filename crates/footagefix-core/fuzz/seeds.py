#!/usr/bin/env python3
"""Makes the start inputs for the fuzz targets: tiny synthetic clips in every container and codec
that ffmpeg can write, whole and damaged. No real media.

    seeds.py <corpus folder>       writes <corpus folder>/<target>/<name>
"""
import json
import os
import shutil
import struct
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(os.path.dirname(HERE)))
sys.path.insert(0, os.path.join(ROOT, "scripts"))
sys.dont_write_bytecode = True
import damage  # noqa: E402

# name: (video, sound, more). Six pictures; big enough for the scanner's checks, small enough to
# try thousands of times a second.
CLIPS = {
    "h264-aac.mp4": ("libx264 -preset veryfast -bf 0 -g 3 -crf 30", "aac", ""),
    "h264-b-pcm24.mov": ("libx264 -preset veryfast -bf 2 -g 6 -crf 30", "pcm_s24le", ""),
    "h264-ac3.mp4": ("libx264 -preset veryfast -bf 0 -crf 34", "ac3", ""),
    "h264-eac3.mp4": ("libx264 -preset veryfast -bf 0 -crf 34", "eac3", ""),
    "h264-opus.mp4": ("libx264 -preset veryfast -bf 0 -crf 34", "libopus", ""),
    "hevc-aac.mp4": ("libx265 -preset ultrafast -tag:v hvc1 -x265-params log-level=error:keyint=3 -crf 32", "aac", ""),
    "hevc-pcm16.mov": ("libx265 -preset ultrafast -tag:v hvc1 -x265-params log-level=error -crf 32", "pcm_s16le", ""),
    "prores-pcm16.mov": ("prores_ks -profile:v 0 -pix_fmt yuv422p10le -frames:v 3", "pcm_s16le", ""),
    "av1-aac.mp4": ("libsvtav1 -preset 12 -crf 50", "aac", ""),
    "frag-h264-aac.mp4": ("libx264 -preset veryfast -bf 0 -g 3 -crf 32", "aac", damage.FRAG),
    "h264-aac.ts": ("libx264 -preset veryfast -crf 34", "aac", ""),
    "h264-ac3.m2ts": ("libx264 -preset veryfast -crf 34", "ac3", ""),
    "hevc-aac.ts": ("libx265 -preset ultrafast -x265-params log-level=error -crf 36", "aac", ""),
    "h264-aac.mkv": ("libx264 -preset veryfast -crf 34", "aac", ""),
    "vp9-opus.webm": ("libvpx-vp9 -deadline realtime -cpu-used 8 -crf 50 -b:v 0", "libopus", ""),
    "hevc-ac3.mkv": ("libx265 -preset ultrafast -x265-params log-level=error -crf 36", "ac3", ""),
    "h264-mp3.avi": ("libx264 -preset veryfast -bf 0 -crf 34", "libmp3lame", ""),
    "mpeg2-mp2.ts": ("mpeg2video -q:v 20 -r 25", "mp2", ""),
    "prores-pcm16.mxf": ("prores_ks -profile:v 0 -pix_fmt yuv422p10le -frames:v 3", "pcm_s16le", ""),
    "mpeg2-pcm16.mxf": ("mpeg2video -q:v 20 -r 25", "pcm_s16le", ""),
    "mjpeg-pcm16.avi": ("mjpeg -q:v 20 -pix_fmt yuvj420p", "pcm_s16le", ""),
}


# A camera profile of a test picture, as `footagefix profiles export` writes it.
POSTED = json.loads(
    r"""
{
 "footagefix_camera_profile": 1,
 "make": "Example",
 "model": "Camera One",
 "summary": "H.264 1920x1080 25 fps, mp4a 2ch 48000",
 "file_type": [
  "isom",
  "isom",
  "iso2",
  "avc1",
  "mp41"
 ],
 "clock": 48000,
 "bytes_per_frame": 1500,
 "tracks": [
  {
   "kind": "vide",
   "codec": "avc1",
   "picture": "1920x1080",
   "settings": {
    "avcC": "01640028ffe1001b67640028acd940780227e5c044000003000400000300c83c60c65801000668ebe3cb22c0fdf8f800",
    "pasp": "0000000100000001"
   },
   "clock": 12800,
   "sample_ticks": "2x512",
   "starts_at": 1024,
   "reordered": true,
   "keyframes_marked": true,
   "sample_range": {
    "smallest": 430,
    "average": 1500,
    "largest": 12000
   }
  },
  {
   "kind": "soun",
   "codec": "mp4a",
   "sound": {
    "channels": 2,
    "bits": 16,
    "rate": 48000
   },
   "settings": {
    "esds": "0000000003808080250000000480808017401500000000000000000000000580808005119056e500068080800102"
   },
   "clock": 48000,
   "sample_ticks": "2x1024",
   "starts_at": 1024,
   "group": 1,
   "sample_range": {
    "smallest": 300,
    "average": 340,
    "largest": 400
   }
  }
 ],
 "layout": [
  "1:2 2:1 1:1 2:2 1:1 2:2 1:1 2:2 1:1 2:2 1:1 2:2",
  "1:1 2:2 1:1 2:2 1:1 2:1 1:1 2:2 1:1 2:2 1:1 2:2",
  "1:1 2:2 1:1"
 ]
}
"""
)

def make(path, video, sound, more):
    size = "128x96" if "prores" not in video else "64x64"
    if "svtav1" in video:
        size = "192x128"
    cmd = [damage.FFMPEG, "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=%s:r=25:d=0.24" % size,
           "-f", "lavfi", "-i", "anoisesrc=r=48000:a=0.2:seed=3:d=0.24,aformat=channel_layouts=stereo",
           "-vf", "noise=alls=10:allf=t:all_seed=1"]
    if "pix_fmt" not in video:
        cmd += ["-pix_fmt", "yuv420p"]
    cmd += ["-c:v"] + video.split() + ["-c:a", sound] + more.split() + ["-fflags", "+bitexact", path]
    damage.run(cmd, ok=True)
    with open(path, "rb") as f:
        return f.read()


def main():
    corpus = sys.argv[1]
    work = tempfile.mkdtemp(prefix="fuzz-seeds-")
    count = 0

    def put(target, name, data):
        nonlocal count
        os.makedirs(os.path.join(corpus, target), exist_ok=True)
        with open(os.path.join(corpus, target, "seed-" + name), "wb") as f:
            f.write(data)
        count += 1

    def clip_and(clip, data):
        return b"CLIP" + struct.pack(">I", len(clip)) + clip + data

    try:
        for name, (video, sound, more) in CLIPS.items():
            data = make(os.path.join(work, name), video, sound, more)
            iso = name.endswith((".mp4", ".mov"))
            kinds = ["whole", "cut", "zero-middle", "flip-media"]
            if iso and more != damage.FRAG:
                kinds += ["no-index", "no-header", "cut-index", "flip-index"]
            moov = b""
            if iso:
                bx = damage.boxes(data)
                moov = b"".join(data[b[1]:b[3]] for b in bx if b[0] in ("ftyp", "moov"))
            for kind in kinds:
                bad = data if kind == "whole" else damage.damage(data, kind, name)[0]
                put("diagnose", "%s-%s" % (name, kind), bad)
                put("fix", "%s-%s" % (name, kind), bad)
                if iso:
                    put("mp4_index", "%s-%s" % (name, kind), bad)
                if iso and kind in ("cut", "no-index", "no-header"):
                    put("fix", "%s-%s-clip" % (name, kind), clip_and(data, bad))
            kind = {".ts": 0, ".m2ts": 0, ".mxf": 1, ".mkv": 2, ".webm": 3, ".avi": 4}
            ext = os.path.splitext(name)[1]
            if ext in kind:
                for d in kinds:
                    bad = data if d == "whole" else damage.damage(data, d, name)[0]
                    put("containers", "%s-%s" % (name, d), bytes([kind[ext]]) + bad)
            if iso:
                md = [b for b in damage.boxes(data) if b[0] == "mdat"]
                media = b"".join(data[b[1] + b[2]:b[3]] for b in md)
                put("scan", name, clip_and(moov, media))
                put("scan", name + "-cut", clip_and(moov, media[len(media) // 3:]))
            # Every parser of single units, on the start and on a piece of the media.
            for mode in range(12):
                put("codec_units", "%s-%d" % (name, mode), bytes([mode, 24]) + data[-1500:])
                put("codec_units", "%s-%d-head" % (name, mode), bytes([mode, 40]) + data[:1500])
        with open(os.path.join(ROOT, "crates/footagefix-core/profiles/general.json")) as f:
            bank = json.load(f)
        codecs = {}
        for p in bank["profiles"]:
            codecs.setdefault(p["codec"], []).append(p)
        small = [p for c in sorted(codecs) for p in codecs[c][:1]][:4]
        with open(os.path.join(corpus, "small-bank.json"), "w") as f:
            json.dump({"version": bank["version"], "profiles": small}, f)
        for i, p in enumerate(sorted(bank["profiles"], key=lambda p: len(p["moov"]))[:12]):
            one = json.dumps({"version": bank["version"], "profiles": [p]}).encode()
            put("saved_files", "general-%d" % i, b"\0" + one)
            put("saved_files", "canon-%d" % i, b"\1" + one)
        put("saved_files", "posted", b"\4" + json.dumps(POSTED).encode())
        for t in POSTED["tracks"]:
            for name, body in t["settings"].items():
                put("saved_files", "box-" + name, b"\5" + name.encode() + bytes.fromhex(body))
        put("saved_files", "settings", b"\2{}")
        put("saved_files", "detail", b'\3{"id":1,"log":[]}')
    finally:
        shutil.rmtree(work, ignore_errors=True)
    print("%d seeds in %s" % (count, corpus))


if __name__ == "__main__":
    main()
