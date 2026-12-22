// A stand-in for the Rust back-end, for checks of the page in a plain browser. It puts
// `window.__TAURI__` in place before the page starts and answers with the scenario's data
// (`fixtures.mjs`). Every name, camera and folder is invented. The page's own types reject a
// wrong shape, and the check fails on any console error, so these answers stay honest.
(function (scenario) {
  const calls = (window.__calls = []);
  let channel = null;
  const rows = () => Object.values(scenario.files).map((f) => f.row);
  const send = (type) => channel && channel.onmessage({ type, job: scenario.job, files: rows() });
  window.__emit = (change) => {
    change(scenario);
    send("changed");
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
        "FootageFix 0.1.1, macos aarch64",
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
    previews_cache_info: () => ({ bytes: 48300000, files: 212 }),
    previews_clear: () => ({ bytes: 0, files: 0 }),
    update_available: () => true,
    dev_autorun: () => null,
    job_retry: (a) => (a.ids || []).length,
    job_action: () => true,
    ...(window.__answers || {}),
  };
  window.__TAURI__ = {
    core: {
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
