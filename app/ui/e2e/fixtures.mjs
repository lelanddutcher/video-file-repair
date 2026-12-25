// Invented jobs for the page checks: every status, long and short names, lost time of each kind.

const FRAME =
  "data:image/svg+xml;utf8," +
  encodeURIComponent(
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 160 90"><rect width="160" height="90" fill="#24405f"/><path d="M0 70l40-30 30 20 40-35 50 40v25H0z" fill="#6d8f6a"/><circle cx="125" cy="22" r="9" fill="#f3d27a"/></svg>',
  );

const settings = {
  output: "nextToOriginal",
  folder: null,
  repairsAtOnce: 2,
  keepAwake: true,
  notify: true,
  previewCacheMb: 500,
  checkUpdates: true,
  repairAsFound: true,
  language: "system",
};

const outcome = (o) => ({
  label: "Fully recovered",
  score: 988,
  recoveredSeconds: 24.1,
  expectedSeconds: 24.1,
  videoFrames: 602,
  lost: [],
  leftOut: [],
  endsEarly: null,
  explain: [],
  attempts: [
    { label: "Find every frame and rebuild the file", state: "won", score: 988, note: "Passed the checks of the repaired file" },
    {
      label: "Fix the file's table of contents",
      state: "skipped",
      score: null,
      note: "an earlier, less invasive strategy already recovered everything",
    },
  ],
  summary: [],
  complete: true,
  settings: null,
  unassignedBytes: null,
  clipUsed: null,
  notes: [],
  error: null,
  timing: null,
  ...o,
});

function file(id, name, status, o = {}) {
  const { detail = {}, ...row } = o;
  return {
    row: {
      id,
      name,
      folder: "Harbour film/Card A/DCIM/100MEDIA",
      camera: "GoPro HERO6 Black",
      size: 412_000_000 + id * 31_000_000,
      seconds: 24.1,
      status,
      progress: 0,
      note: null,
      line: "Ready to repair",
      ...row,
    },
    detail: {
      id,
      path: `/Volumes/Work/Harbour film/Card A/DCIM/100MEDIA/${name}`,
      headline: "This recording was cut off before the camera or app finished saving it.",
      explanation: "The video data is still there. FootageFix can rebuild a file that plays.",
      format: "MP4 video",
      tags: ["Cut off before saving"],
      tracks: [
        { kind: "video", text: "HEVC 3840 × 2160, 25 fps", state: "ok" },
        { kind: "audio", text: "AAC 48 kHz", state: "ok" },
      ],
      warnings: [],
      methods: [
        { label: "Find every frame and rebuild the file", state: "ready", why: "the index is missing" },
        { label: "Fix the file's table of contents", state: "no", why: "there is no index to fix" },
      ],
      clip: null,
      output: null,
      outputNotice: null,
      outcome: null,
      log: ["0:00  Repair started", "0:02  Rebuild the index", "0:09  Checked: 988 of 1000"],
      technical: "missing index",
      players: [
        { players: "QuickTime Player", plays: "yes", measured: true, text: "Plays in QuickTime Player (checked here)." },
      ],
      repair: "available",
      ...detail,
    },
    previews: ["recovered", "partly"].includes(status)
      ? [
          { label: "Middle", atSeconds: 12, image: FRAME },
          { label: "Last GOP", atSeconds: 23.4, image: FRAME },
        ]
      : [],
    wave: { peaks: Array.from({ length: 300 }, (_, i) => Math.round(90 + 80 * Math.sin(i / 9) ** 2)), seconds: 24 },
  };
}

const fullRepair = file(1, "GX010021.MP4", "recovered", {
  line: "Recovered",
  detail: { outcome: outcome({}), output: "/Volumes/Work/Harbour film/Card A/DCIM/100MEDIA/GX010021_repaired.mp4" },
});
const partly = file(2, "GX010022.MP4", "partly", {
  line: "Partly recovered",
  seconds: 21.8,
  recording: 24.1,
  spans: [
    { from: 8.2, to: 9.9, kind: "damaged" },
    { from: 17.0, to: 17.6, kind: "damaged" },
  ],
  detail: {
    output: "/Volumes/Work/Harbour film/Card A/DCIM/100MEDIA/GX010022_repaired.mp4",
    outcome: outcome({
      label: "Partly recovered",
      score: 812,
      recoveredSeconds: 21.8,
      complete: false,
      lost: [
        { message: "damaged data", seconds: 1.7, from: 8.2, to: 9.9, held: false, kind: "damaged" },
        { message: "damaged data", seconds: 0.6, from: 17.0, to: 17.6, held: false, kind: "damaged" },
      ],
      attempts: [
        { label: "Fix the file's table of contents", state: "won", score: 812, note: "Passed the checks of the repaired file" },
        { label: "Find every frame and rebuild the file", state: "scored", score: 744, note: "Passed the checks of the repaired file" },
      ],
      timing:
        "Frame timing is estimated: no record of each frame's length survived, so every frame was given the same length (25 fps). Phones and screen recorders vary frame length; if this one did, the sound can drift from the picture.",
      rate: {
        fps: 25,
        chosen: false,
        choices: [[24000, 1001], [24, 1], [25, 1], [30000, 1001], [30, 1], [50, 1], [60000, 1001], [60, 1]].map(([n, d]) => ({ action: `frame_rate:${n}/${d}`, fps: n / d, now: n === 25, why: null })),
      },
    }),
  },
});
// The usual case after damage inside a file: the picture stands still over it, so the file is as long
// as the recording, but less of it is back.
const held = file(11, "CLIP_0046.MP4", "partly", {
  camera: "Unknown · H.264 1920 × 1080 30p",
  line: "Partly recovered (2.0 s of damaged video skipped)",
  seconds: 10,
  recording: 10,
  spans: [{ from: 4, to: 6, kind: "damaged", held: true }],
  detail: {
    output: "/Volumes/Work/Harbour film/Card A/DCIM/100MEDIA/CLIP_0046_repaired.mp4",
    outcome: outcome({
      label: "Partly recovered",
      score: 850,
      recoveredSeconds: 10,
      expectedSeconds: 10,
      complete: false,
      lost: [{ message: "damaged data", seconds: 2, from: 4, to: 6, held: true, kind: "damaged" }],
    }),
  },
});
const failed = file(3, "C0007_interview_with_a_rather_long_file_name.MP4", "failed", {
  camera: "Sony ILCE-7M4",
  line: "FootageFix could not repair this file",
  detail: {
    outcome: outcome({
      label: "Could not repair",
      score: null,
      recoveredSeconds: null,
      complete: null,
      attempts: [
        { label: "Find every frame and rebuild the file", state: "failed", score: null, note: "The scan found no video frames in the file." },
      ],
      error:
        "FootageFix could not repair this file\nEvery repair method FootageFix tried failed. Nothing was saved, and your file was not changed.\nIf you have a healthy clip from the same camera, recorded with the same settings, choose it and try again. Otherwise, you can offer this file as a sample so a later version can repair it.",
    }),
  },
});

const all = [
  fullRepair,
  partly,
  failed,
  file(4, "C0008.MP4", "needsClip", { camera: "Sony ILCE-7M4", line: "Needs a healthy clip" }),
  file(5, "A003C012.MXF", "unsupported", {
    camera: "Unknown camera",
    line: "This is an MXF file, a format used by Sony, Canon and broadcast cameras. FootageFix can't repair MXF files yet.",
    detail: { repair: "notYet" },
  }),
  file(6, "DJI_0092.MP4", "healthy", { camera: "DJI Mini 4 Pro", line: "Nothing to repair: the file is healthy", folder: "Harbour film/Drone" }),
  file(7, "DJI_0093.MP4", "recovered", {
    camera: "DJI Mini 4 Pro",
    folder: "Harbour film/Drone",
    seconds: 95,
    recording: 98.3,
    note: "ends early · last 3.3 s never saved",
    line: "Recovered",
    spans: [{ from: 95, to: 98.3, kind: "cutoff" }],
    detail: { outcome: outcome({ recoveredSeconds: 95, endsEarly: 3.3 }), output: "/Volumes/Work/Harbour film/Drone/DJI_0093_repaired.mp4" },
  }),
  file(8, "DJI_0094.MP4", "unread", { camera: "DJI Mini 4 Pro", folder: "Harbour film/Drone", line: "Not read yet: The drive did not answer", seconds: null }),
  file(9, "DJI_0095.MP4", "ready", { camera: "DJI Mini 4 Pro", folder: "Harbour film/Drone" }),
];

const clone = (v) => JSON.parse(JSON.stringify(v));

function scenario(phase, files, job = {}) {
  const map = {};
  for (const f of files) map[f.row.id] = f;
  return clone({
    job: {
      phase,
      title: files.length ? "Harbour film" : "",
      scan: { found: files.length, folders: 2, read: files.length, walked: true, current: "" },
      repair: { done: 0, total: 0, fraction: 0, etaSeconds: null, elapsedSeconds: 0, paused: false },
      clips: [
        { camera: "Sony ILCE-7M4", clip: null, suggested: null, checked: 3, helps: 1, refused: null },
        {
          camera: "GoPro HERO6 Black",
          clip: null,
          suggested: "/Volumes/Work/Harbour film/Card A/DCIM/100MEDIA/GX010019.MP4",
          foundWhy: "Same camera and mode (3840 × 2160, 25 fps); reads these files",
          checked: 5,
          helps: 1,
        },
      ],
      notice: null,
      settings,
      reveal: null,
      autoRepair: false,
      ...job,
    },
    files: map,
  });
}

/** What the player shows for `partly`: the kept result and one of another method. */
const play = (native = false) => [
  { which: 0, method: "Fix the file's table of contents", status: "partly", note: null, seconds: 21.8, spans: partly.row.spans, path: partly.detail.output, native, turn: 0, sound: true },
  {
    which: 1,
    method: "Find every frame and rebuild the file",
    status: "partly",
    note: null,
    seconds: 19.4,
    spans: [{ from: 8.2, to: 12.9, kind: "damaged" }],
    path: "/Volumes/Work/Harbour film/Card A/DCIM/100MEDIA/.footagefix-compare/2-1.mp4",
    native,
    turn: 0,
    sound: true,
  },
];
const playing = (native) => {
  const s = scenario("done", [partly]);
  s.files[2].detail.others = 1;
  s.play = clone(play(native));
  return s;
};

/** Scenario name -> data, and what to do once it is drawn. */
export const scenarios = {
  empty: { data: () => scenario("empty", [], { clips: [] }) },
  // Five clips of cameras nobody could name, one of them with a picture that stands still.
  held: {
    data: () =>
      scenario(
        "done",
        [
          held,
          ...[12, 13].map((id) => file(id, `CLIP_00${id}.MP4`, "recovered", { camera: "Unknown camera", line: "Recovered", seconds: 10, recording: 10, detail: { outcome: outcome({}) } })),
          ...[14, 15].map((id) => file(id, `CLIP_00${id}.MP4`, "recovered", { camera: "Unknown · H.264 1920 × 1080 30p", line: "Recovered", seconds: 10, recording: 10, detail: { outcome: outcome({}) } })),
        ],
        { clips: [] },
      ),
    open: "row:11",
  },
  settings: { data: () => scenario("empty", [], { clips: [] }), open: "settings" },
  advice: { data: () => scenario("empty", [], { clips: [] }), open: ".advl" },
  // A card, and a file of 0 bytes on it.
  card: {
    data: () =>
      scenario(
        "ready",
        [
          ...all.slice(3),
          file(10, "DJI_0096.MP4", "unsupported", {
            camera: "Unknown camera",
            size: 0,
            seconds: null,
            line: "This file is empty: it has no recorded data at all.",
            detail: {
              headline: "This file is empty: it has no recorded data at all.",
              explanation: "There is nothing in this file to repair. If it came off a memory card, the recording may still be on the card.",
              tags: ["Empty file"],
              tracks: [],
              players: [],
              repair: "notYet",
              nothingRecorded: true,
            },
          }),
        ],
        { onCard: true },
      ),
    open: "list,row:10",
  },
  scanning: {
    data: () =>
      scenario("scanning", all.slice(5), {
        scan: { found: 4, folders: 2, read: 1, walked: false, current: "Harbour film/Drone" },
      }),
  },
  ready: {
    data: () => scenario("ready", all.slice(3), { notice: "Saved in /Users/sam/Movies/FootageFix because the original is on a memory card." }),
    open: "row:4",
  },
  repairing: {
    data: () =>
      scenario(
        "repairing",
        [file(1, "GX010021.MP4", "repairing", { progress: 0.42, line: "Repairing" }), file(2, "GX010022.MP4", "waiting"), ...all.slice(3)],
        { repair: { done: 3, total: 9, fraction: 0.38, etaSeconds: 240, elapsedSeconds: 70, paused: false } },
      ),
  },
  strips: {
    data: () => scenario("done", all, { repair: { done: 9, total: 9, fraction: 1, etaSeconds: null, elapsedSeconds: 95, paused: false } }),
    open: "row:2",
  },
  list: { data: () => scenario("done", all), open: "list,row:2" },
  failed: { data: () => scenario("done", all), open: "list,row:3" },
  report: { data: () => scenario("done", [failed]), open: ".rep" },
  player: { data: () => playing(false), open: ".btn.play" },
  // The web view says it can play the file but cannot: segments take over.
  playerFallback: { data: () => playing(true), open: ".btn.play" },
  hero: { data: () => scenario("done", [partly]) },
  heroFailed: { data: () => scenario("done", [failed]) },
};
