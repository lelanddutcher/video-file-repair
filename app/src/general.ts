// "Show me the broken file": the main screen. The person drops any video, and FootageFix says
// what is wrong in plain words, repairs it with the repair pipeline, and shows what came back.
//
// Flow for one file:
//   1. Drop (or choose) a file or a folder. -> each file is diagnosed (src-tauri engine/general.rs).
//   2. The diagnosis: what is wrong, the camera, and, only when it is needed or helps, a request
//      for a healthy clip from the same camera.
//   3. Repair -> one progress line per method (and per stage inside it), with Cancel.
//   4. Result -> quality label, preview frames, recovered vs expected length, lost time on a
//      timeline, left-out tracks, Show in Finder / Play / Save as, and every method's score
//      under "Details".
//
// The input is only ever read. The output is a new file whose name never matches the input.
// The Canon .DAT screens (main.ts) and "Recover from a memory card" (card.ts) stay reachable.

import { open, save } from "@tauri-apps/plugin-dialog";
import { openPath, openUrl, revealItemInDir } from "@tauri-apps/plugin-opener";
import { api, asAppError, generalApi, type AppError, type DevGeneralRun, type FileDiagnosis, type FixOutcome, type FixProgress, type LostView } from "./api";
import { h, type Child } from "./dom";
import * as fmt from "./format";

/** What main.ts lends these screens. */
export interface Host {
  render(): void;
  scheduleRender(): void;
  announce(text: string): void;
  toast(text: string): void;
  detailsBox(text: string): HTMLElement;
  progressBar(fraction: number, label: string): HTMLElement;
  spinner(): HTMLElement;
  os(): string;
  checkerFound(): boolean;
  /** Files are being dragged over the window. */
  dragging(): boolean;
  /** Opens "Recover from a memory card", optionally with a card image to scan. */
  openCard(image?: string): void;
  /** Opens the Canon .DAT screens with these files. */
  openDat(paths: string[]): void;
  devScreen(name: string): Promise<void>;
  setDevPause(ms: number): void;
  report(line: string): Promise<void>;
}

interface MethodRun {
  id: string;
  label: string;
  state: "waiting" | "running" | "scored" | "failed" | "skipped";
  stage?: string;
  done?: number;
  total?: number;
  unit?: "bytes" | "frames";
  score?: number;
  reason?: string;
}

interface Run {
  status: "idle" | "running" | "done" | "failed" | "cancelled";
  methods: MethodRun[];
  previews?: boolean;
  outcome?: FixOutcome;
  error?: AppError;
}

interface Item {
  id: string;
  path: string;
  name: string;
  diagnosing: boolean;
  diag?: FileDiagnosis;
  diagError?: AppError;
  /** A healthy clip the person chose for this file. */
  clip?: string;
  output?: string;
  outputProblem?: AppError | null;
  run: Run;
}

export const general = {
  items: [] as Item[],
  /** null = save next to each file. */
  outDir: null as string | null,
  running: false,
  stopRequested: false,
  currentJob: null as string | null,
  /** Ids of <details> sections the person opened. */
  open: new Set<string>(),
  /** Test hook: keep "diagnosing" on screen this long. */
  holdDiagnosingMs: 0,
};

let host: Host;
let nextId = 1;
const newId = (p: string) => `${p}-${nextId++}-${Date.now()}`;
const IMAGE_RE = /\.(img|dmg|dd|cdr|iso|raw|bin)$/i;
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

export function initGeneral(hst: Host) {
  host = hst;
}

// ---------------------------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------------------------

/** Adds dropped or chosen files and folders, and diagnoses each. */
export async function addPaths(paths: string[]) {
  if (general.running || paths.length === 0) return;
  const image = paths.find((p) => IMAGE_RE.test(p));
  if (image) {
    host.openCard(image);
    return;
  }
  let files: string[];
  try {
    files = await generalApi.expandPaths(paths);
  } catch (e) {
    host.toast(asAppError(e).message);
    return;
  }
  if (files.length === 0) {
    host.toast("No video files were found there.");
    return;
  }
  // A new drop replaces finished work, so the screen is about the files just dropped.
  if (general.items.every((i) => i.run.status === "done" || i.run.status === "failed")) general.items = [];
  const added: Item[] = [];
  for (const path of files) {
    if (general.items.some((i) => i.path === path)) continue;
    const item: Item = { id: newId("f"), path, name: fmt.baseName(path), diagnosing: true, run: { status: "idle", methods: [] } };
    general.items.push(item);
    added.push(item);
  }
  host.render();
  host.announce(added.length === 1 ? `Checking ${added[0].name}` : `Checking ${added.length} files`);
  for (const item of added) await diagnose(item);
}

async function diagnose(item: Item) {
  item.diagnosing = true;
  item.diagError = undefined;
  host.scheduleRender();
  const started = Date.now();
  try {
    item.diag = await generalApi.diagnose(item.path, item.clip ?? null);
  } catch (e) {
    item.diag = undefined;
    item.diagError = asAppError(e);
  }
  const hold = general.holdDiagnosingMs - (Date.now() - started);
  if (hold > 0) await sleep(hold);
  item.diagnosing = false;
  await planOutput(item);
  host.render();
  if (item.diag) host.announce(item.diag.headline);
}

async function planOutput(item: Item) {
  if (!item.diag?.canRepair) return;
  const taken = general.items.filter((i) => i !== item && i.output).map((i) => i.output!);
  try {
    const plan = await generalApi.planOutput(item.path, general.outDir, taken);
    item.output = plan.output;
    item.outputProblem = plan.problem;
  } catch (e) {
    item.outputProblem = asAppError(e);
  }
}

async function chooseClip(item: Item) {
  const picked = await open({
    title: "Choose a healthy clip from the same camera",
    multiple: false,
    directory: false,
    filters: [{ name: "Video", extensions: ["mp4", "MP4", "mov", "MOV", "insv", "lrv", "m4v"] }, { name: "All files", extensions: ["*"] }],
  });
  if (typeof picked === "string") await setClip(item, picked);
}

export async function setClip(item: Item, clip: string) {
  item.clip = clip;
  // A new clip is a new attempt.
  if (item.run.status !== "running") item.run = { status: "idle", methods: [] };
  await diagnose(item);
}

async function chooseFiles(folder: boolean) {
  const picked = await open({ title: folder ? "Choose a folder of videos" : "Choose the broken video", multiple: !folder, directory: folder });
  if (!picked) return;
  await addPaths(Array.isArray(picked) ? picked : [picked]);
}

async function chooseOutDir() {
  const picked = await open({ title: "Where should the repaired videos go?", directory: true, multiple: false });
  if (typeof picked !== "string") return;
  general.outDir = picked;
  for (const i of general.items) if (i.run.status === "idle") await planOutput(i);
  host.render();
}

const repairable = (i: Item) => !!i.diag?.canRepair && !i.outputProblem && (i.run.status === "idle" || i.run.status === "cancelled");

/** Repairs every file that can be repaired, one at a time. */
export async function repairAll() {
  if (general.running) return;
  general.running = true;
  general.stopRequested = false;
  for (const item of general.items.filter(repairable)) {
    if (general.stopRequested) break;
    await repairOne(item);
  }
  general.running = false;
  general.currentJob = null;
  host.render();
  const done = general.items.filter((i) => i.run.status === "done").length;
  host.announce(done ? `Finished. ${done} file${done === 1 ? "" : "s"} repaired.` : "Finished.");
  // One file: its result. Several: the list of how each went.
  if (general.items.length > 1) {
    window.scrollTo(0, 0);
    document.getElementById("summary")?.focus({ preventScroll: true });
  } else document.getElementById("results")?.focus();
}

async function repairOne(item: Item) {
  const job = newId("fix");
  general.currentJob = job;
  item.run = {
    status: "running",
    methods: item.diag!.methods.filter((m) => m.state === "ready").map((m) => ({ id: m.id, label: m.label, state: "waiting" as const })),
  };
  host.render();
  try {
    const outcome = await generalApi.fix(job, item.path, item.clip ?? null, item.output!, (p) => onProgress(item, p));
    if (outcome.result === "failed") {
      item.run.status = "failed";
      item.run.error = outcome.error ?? undefined;
      item.run.outcome = outcome;
    } else {
      item.run.status = "done";
      item.run.outcome = outcome;
    }
  } catch (e) {
    const err = asAppError(e);
    item.run.status = err.kind === "cancelled" ? "cancelled" : "failed";
    item.run.error = err;
  }
  host.render();
}

function onProgress(item: Item, p: FixProgress) {
  const ms = item.run.methods;
  let m = "method" in p ? ms.find((x) => x.id === p.method) : undefined;
  if (!m && "method" in p && p.type !== "methodSkipped") {
    m = { id: p.method, label: p.method, state: "waiting" };
    ms.push(m);
  }
  switch (p.type) {
    case "methodStarted":
      m!.state = "running";
      m!.label = p.label;
      m!.stage = "Starting";
      break;
    case "stage":
      if (m!.stage !== p.label) {
        m!.stage = p.label;
        m!.done = undefined;
        m!.total = undefined;
      }
      break;
    case "step":
      m!.done = p.done;
      m!.total = p.total;
      m!.unit = p.unit;
      break;
    case "scored":
      // A score of 0 means the file it made did not pass the checks.
      m!.state = p.score > 0 ? "scored" : "failed";
      m!.score = p.score;
      break;
    case "methodFailed":
      m!.state = "failed";
      m!.reason = p.reason;
      break;
    case "methodSkipped":
      if (m && m.state === "waiting") {
        m.state = "skipped";
        m.reason = p.reason;
      }
      break;
    case "previews":
      item.run.previews = true;
      break;
  }
  host.scheduleRender();
}

export async function cancel() {
  general.stopRequested = true;
  if (general.currentJob) await api.cancelJob(general.currentJob).catch(() => undefined);
  host.render();
}

async function saveAs(item: Item) {
  const o = item.run.outcome;
  if (!o?.output) return;
  const to = await save({ title: "Save the repaired video as", defaultPath: o.output, filters: [{ name: "Video", extensions: ["mp4", "MP4", "mov"] }] });
  if (!to) return;
  try {
    o.output = await generalApi.saveAs(o.output, to, item.path);
    host.toast(`Saved as ${fmt.baseName(o.output)}`);
  } catch (e) {
    const err = asAppError(e);
    host.toast(`${err.title}. ${err.message}`);
  }
  host.render();
}

function removeItem(item: Item) {
  general.items = general.items.filter((i) => i !== item);
  host.render();
}

function startOver() {
  general.items = [];
  general.open.clear();
  host.render();
  window.scrollTo(0, 0);
}

// ---------------------------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------------------------

export function renderGeneral(): HTMLElement[] {
  const out: HTMLElement[] = [];
  out.push(renderDrop());
  if (general.items.length > 1) out.push(renderSummary());
  for (const item of general.items) out.push(renderItem(item));
  const action = renderAction();
  if (action) out.push(action);
  return out;
}

function renderDrop(): HTMLElement {
  const empty = general.items.length === 0;
  const zone = h(
    "button",
    {
      id: "dropzone",
      class: `dropzone${host.dragging() ? " dragging" : ""}${empty ? "" : " compact"}`,
      type: "button",
      disabled: general.running,
      onclick: () => void chooseFiles(false),
    },
    empty
      ? [
          h("span", { class: "drop-icon", "aria-hidden": "true" }, "⬇︎"),
          h("span", { class: "drop-title" }, "Drop the broken video here"),
          h("span", { class: "drop-sub" }, "or click to choose it. Any camera, phone, drone or app: MP4, MOV, Canon .DAT, GoPro, DJI, iPhone, Insta360."),
        ]
      : [h("span", { class: "drop-title small" }, "Drop another video"), h("span", { class: "drop-sub" }, "or a folder, or click to choose.")],
  );
  return h("section", { class: "card", "aria-label": "Your video" }, [
    zone,
    empty
      ? h("p", { class: "hint" }, [
          "Several files? ",
          h("button", { id: "choose-folder", class: "link", type: "button", onclick: () => void chooseFiles(true) }, "Choose a folder"),
          " and FootageFix repairs every video in it.",
        ])
      : null,
    empty
      ? h("div", { class: "card-entry" }, [
          h("p", { class: "small" }, "Is the file missing, deleted or 0 bytes? The video may still be on the memory card."),
          h("div", { class: "row" }, [
            h("button", { id: "recover-card", type: "button", disabled: general.running, onclick: () => host.openCard() }, "Recover from a memory card…"),
            h("button", { id: "open-dat", class: "link", type: "button", disabled: general.running, onclick: () => host.openDat([]) }, "Canon .DAT with more options…"),
          ]),
        ])
      : null,
  ]);
}

/** A short list of every file and how it went (batch). */
function renderSummary(): HTMLElement {
  const rows = general.items.map((i) => {
    const o = i.run.outcome;
    const text =
      i.run.status === "done" && o?.quality
        ? o.quality.label
        : i.run.status === "done"
          ? "Healthy, nothing to repair"
          : i.run.status === "failed"
            ? "Could not be repaired"
            : i.run.status === "cancelled"
              ? "Stopped"
              : i.run.status === "running"
                ? "Repairing…"
                : i.diagnosing
                  ? "Checking…"
                  : i.diag
                    ? i.diag.canRepair
                      ? "Ready to repair"
                      : i.diag.clipNeed === "needed"
                        ? "Needs a healthy clip"
                        : statusWord(i.diag)
                    : "Could not be read";
    const level = o?.quality?.level ?? (i.run.status === "failed" ? "bad" : "");
    return h("li", { class: `sum-row ${level}` }, [
      h("a", { href: `#${i.id}`, class: "file-name", title: i.path }, i.name),
      h("span", { class: "sum-state" }, text),
    ]);
  });
  const done = general.items.filter((i) => i.run.status === "done").length;
  return h("section", { class: "card", id: "summary", tabindex: "-1", "aria-labelledby": "sum-h" }, [
    h("h2", { id: "sum-h" }, `${general.items.length} files${done ? ` · ${done} repaired` : ""}`),
    h("ul", { class: "sum-list" }, rows),
  ]);
}

function statusWord(d: FileDiagnosis): string {
  switch (d.status) {
    case "healthy":
      return "Healthy, nothing to repair";
    case "unsupported":
      return `Not supported yet (${d.unsupported?.name ?? d.format})`;
    case "empty":
      return "Empty file";
    case "notVideo":
      return "Not a video";
    case "cardImage":
      return "Card image";
    default:
      return "Can't be repaired yet";
  }
}

function renderItem(item: Item): HTMLElement {
  const rows: Child[] = [];
  const d = item.diag;
  if (item.diagnosing) {
    rows.push(h("p", { class: "stage", id: "diagnosing" }, [host.spinner(), " Checking the file… This only reads it."]));
  } else if (item.diagError) {
    rows.push(errorBox(item.diagError, item));
  } else if (d) {
    rows.push(renderDiagnosis(item, d));
  }
  rows.push(renderRun(item));
  return h("article", { class: "card item gen", id: item.id }, [
    h("div", { class: "item-head" }, [
      h("span", { class: "file-name", title: item.path }, item.name),
      general.running || item.run.status === "running"
        ? null
        : h("button", { id: `remove-${item.id}`, class: "icon-btn", type: "button", "aria-label": `Remove ${item.name}`, onclick: () => removeItem(item) }, "✕"),
    ]),
    ...rows,
  ]);
}

function fact(label: string, value: string | null | undefined): Child[] {
  return value ? [h("dt", {}, label), h("dd", {}, value)] : [];
}

function renderDiagnosis(item: Item, d: FileDiagnosis): HTMLElement {
  const done = item.run.status === "done" || item.run.status === "failed";
  const tone = d.status === "healthy" ? "ok" : d.status === "broken" ? (d.canRepair || d.clipNeed === "needed" ? "warn" : "bad") : "bad";
  const parts: Child[] = [
    h("p", { class: `verdict ${tone}`, id: `verdict-${item.id}` }, d.headline),
    done || d.unsupported ? null : h("p", { class: "explain" }, d.explanation),
    h("dl", { class: "facts" }, [
      ...fact("Kind of file", d.format),
      ...fact("Camera", d.camera),
      ...fact("Picture", d.picture),
      ...fact("Sound", d.sound),
      ...fact("Length", d.expectedSeconds ? `about ${fmt.duration(d.expectedSeconds)}` : null),
      ...fact("Size", fmt.bytes(d.sizeBytes)),
    ]),
  ];
  if (d.warnings.length && !done) parts.push(h("ul", { class: "warn-list small" }, d.warnings.map((w) => h("li", {}, w))));
  if (d.unsupported) {
    parts.push(
      h("div", { class: "notice" }, [
        h("p", {}, d.explanation),
        h("button", { id: `sample-${item.id}`, type: "button", onclick: () => void openUrl(d.unsupported!.link).catch(() => undefined) }, "Offer a sample file…"),
      ]),
    );
  }
  if (d.status === "empty" || d.status === "cardImage") {
    parts.push(
      h("div", { class: "row" }, [
        h(
          "button",
          { id: `card-${item.id}`, class: "primary", type: "button", onclick: () => host.openCard(d.status === "cardImage" ? d.path : undefined) },
          d.status === "cardImage" ? "Search this card image…" : "Recover from a memory card…",
        ),
      ]),
    );
  }
  if (!done && item.run.status !== "running") {
    const clip = renderClip(item, d);
    if (clip) parts.push(clip);
    if (d.canRepair) parts.push(renderOutput(item));
  }
  parts.push(disclosure(`tech-${item.id}`, "Technical details", h("pre", {}, d.technical)));
  return h("div", { class: "diag" }, parts);
}

/** The healthy-clip request: only when the diagnosis says one is needed or would help. */
function renderClip(item: Item, d: FileDiagnosis): HTMLElement | null {
  const choose = (label: string, primary: boolean) =>
    h("button", { id: `clip-${item.id}`, class: primary ? "primary" : "", type: "button", disabled: general.running, onclick: () => void chooseClip(item) }, label);
  if (d.clipNeed === "needed") {
    return h("div", { class: "ask", id: "needs-clip" }, [
      h("p", { class: "ask-title" }, "One more thing: a healthy clip from the same camera"),
      h("p", {}, d.clipWhy ?? ""),
      item.clip ? h("p", { class: "small error-text" }, `${fmt.baseName(item.clip)} doesn't fit this file. Try another clip from the same camera and settings.`) : null,
      choose("Choose a healthy clip…", true),
    ]);
  }
  if (d.clip) {
    return h("p", { class: "small" }, [
      d.clipFound ? `Using the healthy clip ${fmt.baseName(d.clip)}, found next to this file. ` : `Using the healthy clip ${fmt.baseName(d.clip)}. `,
      h("button", { id: `clip-${item.id}`, class: "link", type: "button", disabled: general.running, onclick: () => void chooseClip(item) }, "Use another clip…"),
    ]);
  }
  if (d.clipNeed === "helps") {
    return h("p", { class: "small" }, [`${d.clipWhy ?? ""} `, h("button", { id: `clip-${item.id}`, class: "link", type: "button", onclick: () => void chooseClip(item) }, "Choose a healthy clip…")]);
  }
  return null;
}

function renderOutput(item: Item): HTMLElement {
  if (item.outputProblem) {
    return h("div", { class: "error", role: "alert" }, [
      h("p", { class: "error-title" }, item.outputProblem.title),
      h("p", {}, item.outputProblem.message),
      h("button", { id: `outdir-${item.id}`, class: "primary", type: "button", onclick: () => void chooseOutDir() }, "Choose where to save…"),
    ]);
  }
  return h("p", { class: "small muted out-row" }, [
    item.output ? `Saves as ${fmt.baseName(item.output)} in ${general.outDir ? fmt.baseName(general.outDir) : "the same folder"}. Your file is not changed. ` : "",
    h("button", { id: `outdir-${item.id}`, class: "link", type: "button", disabled: general.running, onclick: () => void chooseOutDir() }, "Change…"),
  ]);
}

function renderAction(): HTMLElement | null {
  const ready = general.items.filter(repairable);
  if (general.running) {
    return h("div", { class: "card action" }, [
      h("button", { id: "cancel", type: "button", disabled: general.stopRequested, onclick: () => void cancel() }, general.stopRequested ? "Stopping…" : "Cancel"),
    ]);
  }
  if (ready.length) {
    return h("div", { class: "card action" }, [
      h("button", { id: "repair", class: "primary big-btn", type: "button", onclick: () => void repairAll() }, ready.length === 1 ? "Repair" : `Repair ${ready.length} files`),
    ]);
  }
  if (general.items.length && general.items.every((i) => !i.diagnosing)) {
    return h("div", { class: "card action static" }, [h("button", { id: "start-over", type: "button", onclick: startOver }, "Start over")]);
  }
  return null;
}

function renderRun(item: Item): Child {
  const r = item.run;
  if (r.status === "running") {
    return h("div", { class: "run", id: "repairing" }, [
      h("p", { class: "stage" }, r.previews ? "Making preview pictures…" : "Repairing. Your file is only read."),
      h("ol", { class: "methods" }, r.methods.map((m) => renderMethod(m))),
    ]);
  }
  if (r.status === "cancelled") return h("p", { class: "status muted", id: "results", tabindex: "-1" }, "Stopped. Nothing was saved, and your file was not changed.");
  if (r.status === "failed" && r.error) return h("div", { id: "results", tabindex: "-1" }, [errorBox(r.error, item), r.outcome ? attemptsBox(item, r.outcome) : null]);
  if (r.status === "done" && r.outcome) return renderResult(item, r.outcome);
  return null;
}

function renderMethod(m: MethodRun): HTMLElement {
  const icon = { waiting: "○", running: "", scored: "✓", failed: "✕", skipped: "–" }[m.state];
  const children: Child[] = [
    h("span", { class: "m-head" }, [m.state === "running" ? host.spinner() : h("span", { class: "m-icon", "aria-hidden": "true" }, icon), " ", m.label]),
  ];
  if (m.state === "running") {
    const frac = m.total ? (m.done ?? 0) / m.total : 0;
    const amount = m.total ? (m.unit === "frames" ? `${(m.done ?? 0).toLocaleString()} of ${m.total.toLocaleString()} frames` : `${fmt.bytes(m.done ?? 0)} of ${fmt.bytes(m.total)}`) : "";
    children.push(h("span", { class: "m-stage small" }, [m.stage ?? "", amount ? ` · ${amount}` : ""]));
    if (m.total) children.push(host.progressBar(frac, `${m.label}: ${m.stage ?? ""}`));
  } else if (m.state === "scored") {
    children.push(h("span", { class: "m-stage small muted" }, `Made a file · score ${m.score} of 1000`));
  } else if (m.state === "failed") {
    children.push(h("span", { class: "m-stage small muted" }, "Did not work"));
  } else if (m.state === "skipped") {
    children.push(h("span", { class: "m-stage small muted" }, "Not needed"));
  }
  return h("li", { class: `method ${m.state}` }, children);
}

function renderResult(item: Item, o: FixOutcome): HTMLElement {
  const reveal = host.os() === "windows" ? "Show in Explorer" : host.os() === "macos" ? "Show in Finder" : "Show in folder";
  if (o.result === "healthy") {
    return h("div", { class: "result", id: "results", tabindex: "-1" }, [h("p", { class: "recovered" }, "Nothing to repair: this file is healthy."), ...o.summary.slice(1).map((s) => h("p", { class: "small" }, s))]);
  }
  const q = o.quality!;
  const rec = o.recoveredSeconds ?? 0;
  const exp = o.expectedSeconds;
  // The engine's tolerance for an estimated length: a gap under 2 % or 1 s is not a loss.
  const gap = exp != null && exp - rec > Math.max(exp * 0.02, 1);
  const held = o.lost.some((l) => l.held);
  const lengthLine = gap
    ? `Recovered ${fmt.duration(rec)} of about ${fmt.duration(exp!)}`
    : held
      ? `Recovered ${fmt.duration(rec)}, with the damaged part skipped`
      : `Recovered ${fmt.duration(rec)}, the whole recording`;
  const lostWithTime = o.lost.filter((l) => l.seconds != null);
  const lostOther = o.lost.filter((l) => l.seconds == null);
  return h("div", { class: `result q-${q.level}`, id: "results", tabindex: "-1" }, [
    h("p", { class: `quality ${q.level}`, id: `quality-${item.id}` }, [h("span", { "aria-hidden": "true" }, q.level === "full" ? "✓ " : "! "), q.label]),
    h("p", { class: "big" }, lengthLine),
    timeline(rec, gap ? exp : null, o.lost),
    h("div", { class: "previews" }, o.previews.map((p) =>
      h("figure", { class: "preview" }, [
        p.image ? h("img", { src: p.image, alt: `Frame from the ${p.label.toLowerCase()} of the repaired video` }) : h("div", { class: "no-preview" }, "No preview"),
        h("figcaption", { class: "small muted" }, `${p.label} · ${fmt.duration(p.atSeconds)}`),
      ]),
    )),
    lostWithTime.length || lostOther.length
      ? h("div", { class: "lost" }, [
          h("p", { class: "small strong" }, "What could not be recovered"),
          h("ul", { class: "small" }, [...lostWithTime, ...lostOther].map((l) => h("li", {}, plainLoss(l)))),
        ])
      : null,
    o.leftOut.length ? h("ul", { class: "small warn-list" }, o.leftOut.map((x) => h("li", {}, x))) : null,
    h("p", { class: "small" }, [
      o.decodeErrors == null
        ? "Not checked: the video checker is missing."
        : o.decodeErrors === 0
          ? "✓ Checked: every frame plays without errors."
          : `Checked: ${o.decodeErrors} decode error${o.decodeErrors === 1 ? "" : "s"}. A few frames may show glitches.`,
    ]),
    h("p", { class: "small muted" }, `Saved as ${fmt.baseName(o.output ?? "")}. Your original file was not changed.`),
    h("div", { class: "row" }, [
      h("button", { id: `reveal-${item.id}`, class: "primary", type: "button", onclick: () => void revealItemInDir(o.output!).catch((e) => host.toast(String(e))) }, reveal),
      h("button", { id: `play-${item.id}`, type: "button", onclick: () => void openPath(o.output!).catch((e) => host.toast(String(e))) }, "Play"),
      h("button", { id: `saveas-${item.id}`, type: "button", onclick: () => void saveAs(item) }, "Save as…"),
    ]),
    attemptsBox(item, o),
  ]);
}

/** The engine's sentence about a loss, kept as it is: it already says what and why in plain words. */
function plainLoss(l: LostView): string {
  return l.message;
}

/** A bar for the whole recording with the lost or damaged stretches marked. */
function timeline(recovered: number, expected: number | null, lost: LostView[]): HTMLElement | null {
  const total = Math.max(recovered, expected ?? 0);
  if (!(total > 0)) return null;
  const spans: HTMLElement[] = [];
  for (const l of lost) {
    let from = l.from;
    let to = l.to;
    if (from == null && !l.held && l.seconds) {
      // A loss at the end without a known place: the end of the recording.
      from = total - l.seconds;
      to = total;
    }
    if (from == null || to == null || to <= from) continue;
    spans.push(h("span", { class: `tl-lost${l.held ? " held" : ""}`, style: `left:${((from / total) * 100).toFixed(2)}%;width:${(Math.max(0.6, ((to - from) / total) * 100)).toFixed(2)}%`, title: l.message }));
  }
  const missingEnd = expected && expected > recovered + 0.05 && !lost.some((l) => l.from != null && !l.held) ? h("span", { class: "tl-lost", style: `left:${((recovered / total) * 100).toFixed(2)}%;width:${(((total - recovered) / total) * 100).toFixed(2)}%` }) : null;
  return h("div", { class: "timeline-wrap" }, [
    h("div", { class: "timeline", role: "img", "aria-label": spans.length || missingEnd ? "Timeline of the recording with the lost parts marked" : "Timeline: the whole recording was recovered" }, [h("span", { class: "tl-ok" }), ...spans, missingEnd]),
    h("div", { class: "tl-scale small muted" }, [h("span", {}, "0 s"), spans.length || missingEnd ? h("span", { class: "tl-key" }, [h("span", { class: "tl-swatch" }), " lost or damaged"]) : null, h("span", {}, fmt.duration(total))]),
  ]);
}

/** Every method's score, behind "Details". */
function attemptsBox(item: Item, o: FixOutcome): HTMLElement {
  const tried = o.attempts.filter((a) => a.state !== "skipped");
  return disclosure(
    `details-${item.id}`,
    "Details",
    h("div", {}, [
      h("ul", { class: "attempts small" }, tried.map((a) =>
        h("li", { class: a.state }, [
          h("strong", {}, `${a.label}${a.state === "won" ? " (used)" : ""}: `),
          a.note,
          a.explain.length ? h("ul", {}, a.explain.map((x) => h("li", { class: "muted" }, x))) : null,
        ]),
      )),
      h("ul", { class: "small muted" }, o.summary.map((s) => h("li", {}, s))),
      h("p", { class: "small muted" }, `Not tried: ${o.attempts.filter((a) => a.state === "skipped").map((a) => a.label.toLowerCase()).join("; ") || "none"}.`),
      h("button", { id: `copy-${item.id}`, class: "link", type: "button", onclick: (ev: Event) => void copy(o.details, ev.currentTarget as HTMLButtonElement) }, "Copy details"),
    ]),
  );
}

function errorBox(err: AppError, item: Item): HTMLElement {
  return h("div", { class: "error", role: "alert" }, [
    h("p", { class: "error-title" }, err.title),
    h("p", {}, err.message),
    err.reasons.length ? h("ul", { class: "small" }, err.reasons.map((x) => h("li", {}, x))) : null,
    h("p", { class: "next" }, [h("strong", {}, "What to do: "), err.nextStep]),
    h("div", { class: "row" }, [
      item.diag && (item.diag.clipNeed !== "no" || item.diag.clip) ? h("button", { id: `clip-again-${item.id}`, type: "button", onclick: () => void chooseClip(item) }, "Choose a healthy clip…") : null,
      err.link ? h("button", { id: `link-${item.id}`, type: "button", onclick: () => void openUrl(err.link!).catch(() => undefined) }, "Offer this file as a sample…") : null,
    ]),
    err.details && !item.run.outcome ? host.detailsBox(err.details) : null,
  ]);
}

function disclosure(id: string, summary: string, children: Child): HTMLElement {
  const d = h("details", { class: "tech", id, open: general.open.has(id) }, [h("summary", {}, summary), children]);
  d.addEventListener("toggle", () => {
    if ((d as HTMLDetailsElement).open) general.open.add(id);
    else general.open.delete(id);
  });
  return d;
}

async function copy(text: string, button: HTMLButtonElement) {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    const ta = document.createElement("textarea");
    ta.value = text;
    document.body.append(ta);
    ta.select();
    document.execCommand("copy");
    ta.remove();
  }
  button.textContent = "Copied";
  setTimeout(() => (button.textContent = "Copy details"), 2000);
}

// ---------------------------------------------------------------------------------------------
// Test hook
// ---------------------------------------------------------------------------------------------

const until = async (test: () => boolean, ms = 600_000) => {
  const end = Date.now() + ms;
  while (!test() && Date.now() < end) await sleep(100);
};

/** Drives these screens from FOOTAGEFIX_DEV_AUTORUN `{"general": {...}}` (see api.ts). */
export async function devGeneralRun(cfg: DevGeneralRun) {
  host.setDevPause(cfg.pauseMs ?? 0);
  general.holdDiagnosingMs = cfg.holdDiagnosingMs ?? 0;
  if (cfg.outDir) general.outDir = cfg.outDir;
  await host.devScreen("empty");
  const adding = addPaths(cfg.files);
  if (general.holdDiagnosingMs) {
    await until(() => general.items.some((i) => i.diagnosing), 10_000);
    await host.devScreen("diagnosing");
  }
  await adding;
  await until(() => general.items.every((i) => !i.diagnosing));
  await host.devScreen("diagnosed");
  if (cfg.clip) {
    for (const i of general.items) {
      if (i.diag?.clipNeed === "needed" || i.diag?.clipNeed === "helps") await setClip(i, cfg.clip);
    }
    await host.devScreen("clip-chosen");
  }
  const reportState = () =>
    host.report(
      JSON.stringify(
        general.items.map((i) => ({
          path: i.path,
          status: i.diag?.status,
          headline: i.diag?.headline,
          clipNeed: i.diag?.clipNeed,
          clip: i.diag?.clip,
          canRepair: i.diag?.canRepair,
          unsupported: i.diag?.unsupported?.name,
          diagError: i.diagError?.kind,
          output: i.output,
          outputProblem: i.outputProblem?.kind,
          run: i.run.status,
          methods: i.run.methods.map((m) => ({ id: m.id, state: m.state, score: m.score })),
          quality: i.run.outcome?.quality,
          recoveredSeconds: i.run.outcome?.recoveredSeconds,
          expectedSeconds: i.run.outcome?.expectedSeconds,
          lost: i.run.outcome?.lost,
          leftOut: i.run.outcome?.leftOut,
          decodeErrors: i.run.outcome?.decodeErrors,
          previews: i.run.outcome?.previews.map((p) => ({ label: p.label, at: p.atSeconds, ok: !!p.image })),
          error: i.run.error?.kind,
          checker: host.checkerFound(),
        })),
      ),
    );
  if (cfg.repair === false || !general.items.some(repairable)) {
    await reportState();
    return;
  }
  if (cfg.cancelAfterMs) setTimeout(() => void cancel(), cfg.cancelAfterMs);
  const running = repairAll();
  await until(() => !general.running || general.items.some((i) => i.run.methods.some((m) => m.state === "running" && (m.done ?? 0) > 0)), 60_000);
  if (general.running) await host.devScreen("repairing");
  await running;
  await host.devScreen("done");
  for (const i of general.items) general.open.add(`details-${i.id}`);
  host.render();
  window.scrollTo(0, document.body.scrollHeight);
  await host.devScreen("done-bottom");
  await reportState();
}
