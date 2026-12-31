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

// A healthy file, and what `footagefix profiles export` makes of a test picture.
const healthyDetail = {
  headline: "Healthy.",
  explanation: "",
  tags: [],
  methods: [],
  repair: "notNeeded",
  log: [],
  canShare: true,
};
const healthy = file(6, "DJI_0092.MP4", "healthy", { camera: "DJI Mini 4 Pro", line: "Nothing to repair: the file is healthy", folder: "Harbour film/Drone", detail: healthyDetail });
const profileExample = {
  footagefix_camera_profile: 1,
  make: "Example",
  model: "Camera One",
  summary: "H.264 1920x1080 25 fps, mp4a 2ch 48000",
  file_type: ["isom", "isom", "iso2", "avc1", "mp41"],
  clock: 48000,
  bytes_per_frame: 1457,
  tracks: [
    {
      kind: "vide",
      codec: "avc1",
      picture: "1920x1080",
      settings: {"avcC": "01640028ffe1001b67640028acd940780227e5c044000003000400000300c83c60c65801000668ebe3cb22c0fdf8f800", "btrt": "000000000004725500000000", "pasp": "0000000100000001"},
      clock: 12800,
      sample_ticks: "2x512",
      starts_at: 1024,
      reordered: true,
      keyframes: "1",
      layout: ["0: 11783 1292", "13376: 511", "14591: 556", "15781: 436", "16882: 1246", "18804: 618", "20097: 528", "21298: 488", "22488: 1198", "24031: 591", "25310: 570", "26552: 547", "27769: 868", "29344: 624"],
    },
    {
      kind: "soun",
      codec: "mp4a",
      sound: {"channels": 2, "bits": 16, "rate": 48000},
      settings: {"btrt": "000000000001f4000001ef74", "esds": "000000000380808025000000048080801740150000000001f4000001ef740580808005119056e500068080800102"},
      clock: 48000,
      sample_ticks: "2x1024",
      starts_at: 1024,
      group: 1,
      layout: ["13075: 301", "13887: 392 312", "15147: 314 320", "16217: 322 343", "18128: 330 346", "19422: 329 346", "20625: 325 348", "21786: 355 347", "23686: 345", "24622: 345 343", "25880: 339 333", "27099: 340 330", "28637: 356 351"],
    },
  ],
};
const sharing = (more = {}) => ({
  ...scenario("ready", [healthy]),
  profile: { text: JSON.stringify(profileExample, null, 2), form: "camera-profile.yml", known: false, unnamed: false, exportedWith: null, ...more },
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
  healthy,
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

/** A file with nothing in it. */
const emptyFile = file(10, "DJI_0096.MP4", "empty", {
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
});

// Damaged files moved out of the way: what the window says before, and the job after.
const away = "/Volumes/Work/Harbour film_damaged";
const movePlan = {
  groups: [
    { kind: "repaired", files: 2, bytes: 1_072_000_000 },
    { kind: "partly", files: 1, bytes: 474_000_000 },
    { kind: "failed", files: 1, bytes: 505_000_000 },
    { kind: "empty", files: 1, bytes: 0 },
    { kind: "open", files: 2, bytes: 1_227_000_000 },
    { kind: "unsupported", files: 1, bytes: 567_000_000 },
  ],
  folders: [away],
  copies: 0,
  copyBytes: 0,
  onCard: 0,
  listed: 0,
  moved: 0,
  problem: null,
};
const movedFiles = [1, 2, 3, 7].map((id) => {
  const f = all.find((f) => f.row.id === id);
  const rel = f.row.folder.replace("Harbour film/", "");
  return { id, now: `${away}/${rel}/${f.row.name}`, before: `/Volumes/Work/Harbour film/${rel}/${f.row.name}` };
});
/** The finished job; with `moved`, after the move. */
const moveScene = (plan = {}, moved = false, job = {}) => {
  const s = scenario("done", [...all, emptyFile], { movedTo: moved ? [away] : [], ...job });
  s.move = clone({ plan: { ...movePlan, ...plan }, files: moved ? movedFiles : [], away, all: movedFiles });
  for (const m of s.move.files) {
    s.files[m.id].row.moved = true;
    Object.assign(s.files[m.id].detail, {
      path: m.now,
      movedFrom: m.before,
      actions: [{ action: "put_back", label: "Put back", hint: "Move the original back to the folder it was in." }],
    });
  }
  return s;
};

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

// Private agent mode. The ids and the key are made up; so is the program's place.
const SIXTY_FOUR = "0123456789abcdef".repeat(4);
const TICKET = `ffa1-${SIXTY_FOUR}-501@/tmp/footagefix-agent-tt8sjqn9w0/s`;
const APP = "/Applications/FootageFix.app/Contents/MacOS/footagefix-app";
const agentView = (more) => ({
  phase: "off",
  inputs: ["/Volumes/Work/Harbour film"],
  healthy: [],
  out: "/Volumes/Work/Harbour film repaired",
  strict: false,
  separateUser: false,
  canCheckUser: true,
  session: false,
  commands: "",
  otherClient: "",
  foldersClosed: false,
  protection: null,
  refused: false,
  met: false,
  found: null,
  counts: null,
  requests: 0,
  failed: null,
  ...more,
});
const agentOn = {
  phase: "on",
  session: true,
  commands: [
    `export FOOTAGEFIX_AGENT_TICKET='${TICKET}'`,
    'cd "$(mktemp -d)"',
    'claude --restricted --tools "" --strict-mcp-config --allowedTools "mcp__footagefix" --mcp-config \\',
    `  '{"mcpServers":{"footagefix":{"command":"${APP}","args":["agent","connect"]}}}'`,
  ].join("\n"),
  otherClient: JSON.stringify({ mcpServers: { footagefix: { command: APP, args: ["agent", "connect"], env: { FOOTAGEFIX_AGENT_TICKET: TICKET } } } }, null, 2),
};
const agentCounts = { files: 9, unread: 0, open: 3, repaired: 4, closed: 1, healthy: 1, other: 0, unreadableFolders: 0, earlier: 0, working: true };
const agentFile = (id, name, place, more = {}) => ({ id, name, folder: "Card A/DCIM/100MEDIA", place, reason: null, output: null, ...more });
const agentFiles = [
  agentFile("f_tw5xxwc8bg", "GX010019.MP4", "healthy"),
  agentFile("f_288pkhtx56", "GX010021.MP4", "repaired", { output: "GX010021_repaired.MP4" }),
  agentFile("f_54nwx58c5f", "GX010022.MP4", "repaired", { output: "GX010022_repaired.MP4" }),
  agentFile("f_7zkh2qsk4b", "GX010023.MP4", "repaired"),
  agentFile("f_bs98s5bp0p", "C0007.MP4", "closed", { folder: "Card B/PRIVATE/M4ROOT/CLIP", reason: "no_healthy_clip" }),
  agentFile("f_d8qrbz6j4v", "DJI_0092.MP4", "open", { folder: "Drone" }),
  agentFile("f_dr989k8qr7", "DJI_0093.MP4", "open", { folder: "Drone" }),
  agentFile("f_nhdfx6rq8h", "DJI_0094.MP4", "open", { folder: "Drone" }),
  agentFile("f_pbqpwgqt5j", "DJI_0095.MP4", "repaired", { folder: "Drone", output: "DJI_0095_repaired.MP4" }),
];
const agentLog = [
  [true, null, '{"id":7,"jsonrpc":"2.0","result":{"structuredContent":{"accepted":4,"failed":0,"left":3}}}'],
  [false, "accept_best", '{"id":7,"jsonrpc":"2.0","method":"tools/call","params":{"arguments":{"min_score":900},"name":"accept_best"}}'],
  [true, null, '{"id":6,"jsonrpc":"2.0","result":{"structuredContent":{"file":"f_288pkhtx56","facts":{"kind":"mp4","maker":"gopro","seconds":22,"size_kb":190000,"verdict":"missing_index"}}}}'],
  [false, "diagnose", '{"id":6,"jsonrpc":"2.0","method":"tools/call","params":{"arguments":{"file":"f_288pkhtx56"},"name":"diagnose"}}'],
  [true, null, '{"id":5,"jsonrpc":"2.0","result":{}}'],
  [false, "ping", '{"id":5,"jsonrpc":"2.0","method":"ping"}'],
].map(([toAgent, tool, text], i, all) => ({ n: all.length - i, time: `2026-12-22T18:04:0${8 - i}Z`, toAgent, tool, text, damaged: false }));
const agentScene = (view, more = {}) => ({ ...scenario("empty", [], { clips: [] }), agent: clone({ view: agentView(view), files: agentFiles, log: agentLog, ...more }) });
const connected = (protection, refused = false) => ({ protection: refused ? null : protection, refused, met: !refused, counts: agentCounts, requests: 1284 });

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
          emptyFile,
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
  // "Move damaged files": the choice, every warning at once, at work, what moved and what stayed, and
  // the job with moved files in both views.
  moveAsk: { data: () => moveScene(), open: ".foot .away" },
  moveWarnings: {
    data: () => moveScene({ copies: 4, copyBytes: 2_051_000_000, onCard: 3, listed: 2, moved: 5, problem: "FootageFix cannot save in /Volumes/Archive. Choose another folder." }),
    open: ".foot .away",
  },
  moveWork: { data: () => moveScene({}, false, { moving: { back: false, done: 3, total: 12, fraction: 0.27 } }), open: ".foot .away" },
  moveDone: { data: () => moveScene(), open: ".foot .away,.move .btn.pri" },
  moved: { data: () => moveScene({}, true) },
  movedList: { data: () => moveScene({}, true), open: "list,row:3" },
  report: { data: () => scenario("done", [failed]), open: ".rep" },
  // "Share camera settings" of a healthy file: in the details, and in the one-file view with a hint.
  healthy: { data: () => scenario("done", all), open: "row:6" },
  heroHealthy: { data: () => sharing() },
  share: { data: () => sharing(), open: ".shr" },
  shareKnown: { data: () => sharing({ known: true }), open: ".shr" },
  shareExported: { data: () => sharing({ exportedWith: "an editing app" }), open: ".shr" },
  shareUnnamed: { data: () => sharing({ unnamed: true }), open: ".shr" },
  player: { data: () => playing(false), open: ".btn.play" },
  // The web view says it can play the file but cannot: segments take over.
  playerFallback: { data: () => playing(true), open: ".btn.play" },
  // Private agent mode: nothing chosen, ready to start, waiting for the agent, at work, the log,
  // a checked boundary, and a session from before.
  agentFirst: { data: () => ({ ...agentScene({ inputs: [], out: null }) }), open: "agent" },
  agentReady: { data: () => agentScene({ healthy: ["/Volumes/Work/Healthy clips"], failed: "in_use" }), open: "agent" },
  agentOn: { data: () => agentScene({ ...agentOn, counts: { ...agentCounts, unread: 9, open: 0, repaired: 0, closed: 0, healthy: 0, working: false } }), open: "agent,.agent details:nth-of-type(1) summary,.agent details:nth-of-type(2) summary" },
  agentWorking: { data: () => agentScene({ ...agentOn, ...connected("none") }), open: "agent" },
  agentLog: { data: () => agentScene({ ...agentOn, ...connected("separate_user"), foldersClosed: true }), open: "agent,.agent [role=tab]:nth-child(2),.alog li:nth-child(3) button" },
  agentRefused: { data: () => agentScene({ ...agentOn, ...connected("folder_open", true), separateUser: true }), open: "agent" },
  // The last two: on a network drive that nobody opened, and new since the last start.
  agentEarlier: {
    data: () =>
      agentScene(
        { session: true, counts: { ...agentCounts, working: false } },
        {
          files: [
            ...agentFiles.slice(0, -1),
            agentFile("f_pbqpwgqt5j", "DJI_0095.MP4", "notChecked", { folder: "Drone" }),
            agentFile("", "DJI_0096.MP4", "unread", { folder: "Drone" }),
          ],
        },
      ),
    open: "agent",
  },
  // A session that the person did not choose: here for the same folder, with results of a card before.
  agentFound: {
    data: () =>
      agentScene({ out: null, found: { out: "/Volumes/Work/Harbour film repaired", inputs: ["/Volumes/Work/Harbour film"], healthy: ["/Volumes/Work/Healthy clips"], strict: true, counts: { ...agentCounts, earlier: 2, working: false } } }),
    open: "agent",
  },
  // The agent has left, one line of the log is cut, and two repaired files are of an earlier card.
  agentGone: {
    data: () => {
      const s = agentScene({ ...agentOn, met: true, counts: { ...agentCounts, earlier: 2, working: false }, requests: 1284 });
      Object.assign(s.agent.log[2], { damaged: true, time: "", tool: null, text: "" });
      return s;
    },
    open: "agent,.agent [role=tab]:nth-child(2)",
  },
  agentOdd: { data: () => agentScene({ ...agentOn, commands: "", otherClient: "", oddProgram: true }), open: "agent" },
  agentForget: { data: () => agentScene({ session: true }), open: "agent,.aearly .btn" },
  agentPill: { data: () => agentScene({ ...agentOn, ...connected("none") }) },
  hero: { data: () => scenario("done", [partly]) },
  heroFailed: { data: () => scenario("done", [failed]) },
};
