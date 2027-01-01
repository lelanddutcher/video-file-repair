// A stand-in for the Rust back-end, for checks of the page in a plain browser. It puts
// `window.__TAURI__` in place before the page starts and answers with the scenario's data
// (`fixtures.mjs`). Every name, camera and folder is invented. The page's own types reject a
// wrong shape, and the check fails on any console error, so these answers stay honest.
(function (scenario) {
  const calls = (window.__calls = []);
  let channel = null;
  let agentChannel = null;
  const looks = (window.__looks = { now: 0, most: 0 });
  const agent = scenario.agent || { view: { phase: "off", inputs: [], healthy: [], out: null, strict: false, separateUser: false, canCheckUser: true, session: false, commands: "", otherClient: "", foldersClosed: false, protection: null, refused: false, met: false, found: null, counts: null, requests: 0, failed: null } };
  window.__agent = (change) => {
    const { phase, run } = agent.view;
    change(agent.view);
    // Each start has its own number.
    agent.view.run = (run || 0) + (phase !== "starting" && agent.view.phase === "starting");
    agentChannel.onmessage(agent.view);
  };
  const rows = () => Object.values(scenario.files).map((f) => f.row);
  const send = (type) => channel && channel.onmessage({ type, job: scenario.job, files: rows() });
  window.__emit = (change) => {
    change(scenario);
    send("changed");
  };
  // What `player::pack` makes: fps, sound rate, work in ms, frame count; each JPEG with its
  // length; then 16-bit stereo sound.
  const segment = async (part) => {
    const canvas = Object.assign(document.createElement("canvas"), { width: 320, height: 180 });
    const g = canvas.getContext("2d");
    const [fps, rate, n] = [12, 8000, Math.round(part.seconds * 12)];
    const jpegs = [];
    for (let i = 0; i < n; i++) {
      const t = part.from + i / fps;
      const sky = g.createLinearGradient(0, 0, 0, 180);
      sky.addColorStop(0, "#24405f");
      sky.addColorStop(1, "#c98f5a");
      g.fillStyle = sky;
      g.fillRect(0, 0, 320, 180);
      g.fillStyle = "#f3d27a";
      g.beginPath();
      g.arc(20 + t * 11, 60, 14, 0, 7);
      g.fill();
      g.fillStyle = "#33463a";
      g.fillRect(0, 130, 320, 50);
      jpegs.push(new Uint8Array(await (await new Promise((r) => canvas.toBlob(r, "image/jpeg", 0.8))).arrayBuffer()));
    }
    const sound = part.sound ? Math.round(part.seconds * rate) * 4 : 0;
    const out = new DataView(new ArrayBuffer(16 + jpegs.reduce((s, j) => s + 4 + j.length, 0) + sound));
    [fps, rate, 40, n].forEach((v, i) => out.setUint32(i * 4, v, true));
    let at = 16;
    for (const j of jpegs) {
      out.setUint32(at, j.length, true);
      new Uint8Array(out.buffer).set(j, at + 4);
      at += 4 + j.length;
    }
    return out.buffer;
  };
  const answers = {
    job_subscribe: (a) => {
      channel = a.onEvent;
      setTimeout(() => send("snapshot"), 0);
      return null;
    },
    settings_set: (a) => {
      scenario.job.settings = a.settings;
      setTimeout(() => send("changed"), 0);
      return null;
    },
    file_detail: (a) => (scenario.files[a.id] || {}).detail || null,
    file_previews: (a) => (scenario.files[a.id] || {}).previews || [],
    file_waveform: (a) => (scenario.files[a.id] || {}).wave || null,
    file_report: (a) => ({
      form: "repair-report.yml",
      text: [
        "FootageFix 0.3.1, macos aarch64",
        "Result: Failed",
        ...(a.camera ? ["Camera: Sony ILCE-7M4"] : []),
        "Diagnosis: This recording was cut off before the camera or app finished saving it.",
        "",
        "Repair",
        "  Rebuild the index: failed",
        "    The scan found no video frames in the file.",
        "  Healthy clip used: no",
        "",
        "File",
        "  MP4 or MOV video (mp4)",
        "  505000000 bytes; missing_index: the index (moov) is missing",
        "  box ftyp at 0, 28 bytes",
        "  box mdat at 28, 504999972 bytes, cut off",
        "  index: missing",
        "  methods that apply: generic_scan (needs a clip)",
      ].join("\n"),
    }),
    file_profile: () => scenario.profile,
    // The kept result plays as segments; `scenario.play` holds what the player may show.
    player_open: () => scenario.play || [],
    player_segment: (a) => segment(a.part),
    player_keep: (a) => {
      const all = scenario.play;
      const [kept, other] = [all[0], all.find((r) => r.which === a.which)];
      scenario.play = [{ ...other, which: 0 }, ...all.slice(1).map((r) => (r === other ? { ...kept, which: a.which } : r))];
      return null;
    },
    previews_cache_info: () => ({ bytes: 48300000, files: 212 }),
    previews_clear: () => ({ bytes: 0, files: 0 }),
    update_available: () => true,
    // Private agent mode. The page may only ask; it never gets to name a path.
    agent_subscribe: (a) => {
      agentChannel = a.onEvent;
      setTimeout(() => agentChannel.onmessage(agent.view), 0);
      return null;
    },
    agent_options: (a) => {
      window.__agent((v) => Object.assign(v, a));
      return null;
    },
    agent_answer: (a) => {
      window.__agent((v) => {
        const f = v.found;
        Object.assign(v, a.goOn ? { inputs: f.inputs, healthy: f.healthy, out: f.out, session: true, found: null } : { out: f.out + " 2", found: null });
        if (a.goOn) v.strict = f.strict;
      });
      return null;
    },
    agent_no_healthy: () => {
      window.__agent((v) => Object.assign(v, { healthy: [] }));
      return null;
    },
    agent_stop: () => {
      window.__agent((v) => Object.assign(v, { phase: "off", commands: "", otherClient: "" }));
      return null;
    },
    agent_forget: () => {
      window.__agent((v) => Object.assign(v, { session: false, counts: null }));
      return null;
    },
    // `__files` puts another card in; `__slow` is how long a look takes.
    agent_files: async () => {
      const files = agent.files || [];
      looks.now += 1;
      looks.most = Math.max(looks.most, looks.now);
      if (window.__slow) await new Promise((r) => setTimeout(r, window.__slow));
      looks.now -= 1;
      return files;
    },
    agent_log: (a) => ({ total: agent.log.length, messages: agent.log.filter((m) => !a.before || m.n < a.before).slice(0, 4) }),
    // "Move damaged files". One file stays, so the window shows why.
    job_move_plan: ({ ask }) => {
      const p = scenario.move.plan;
      return { ...p, files: p.groups.filter((g) => ask.kinds.includes(g.kind)).reduce((n, g) => n + g.files, 0), folders: ask.folder ? [ask.folder] : p.folders };
    },
    job_move_folder: () => "/Volumes/Archive",
    job_moved: () => scenario.move.files,
    job_move: () => {
      scenario.move.files = scenario.move.all.slice(1);
      scenario.job.movedTo = [scenario.move.away];
      for (const m of scenario.move.files) scenario.files[m.id].row.moved = true;
      send("changed");
      return { moved: 3, stayed: [{ name: "GX010021.MP4", why: "Its repaired file is not where FootageFix saved it, so the original stays." }] };
    },
    job_put_back: () => {
      const n = scenario.move.files.length;
      for (const m of scenario.move.files) scenario.files[m.id].row.moved = false;
      scenario.move.files = [];
      scenario.job.movedTo = [];
      send("changed");
      return { moved: n, stayed: [] };
    },
    dev_autorun: () => null,
    job_retry: (a) => (a.ids || []).length,
    job_action: () => true,
    ...(window.__answers || {}),
  };
  window.__files = (f) => (agent.files = f);
  window.__TAURI__ = {
    core: {
      convertFileSrc: (path) => "asset://localhost/" + encodeURIComponent(path),
      Channel: class {
        onmessage() {}
      },
      invoke: async (cmd, args) => {
        calls.push([cmd, args]);
        const f = answers[cmd];
        return f ? f(args || {}) : null;
      },
    },
    event: { listen: async () => () => {} },
  };
});
