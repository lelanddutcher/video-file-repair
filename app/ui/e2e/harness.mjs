// Opens the built page (app/dist) in a browser with the stand-in back-end. Shared by the checks.
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";
import { chromium, webkit } from "playwright-core";

const here = fileURLToPath(new URL(".", import.meta.url));
const dist = join(here, "../../dist");
const backend = (await readFile(join(here, "backend.js"), "utf8")).trim().replace(/;$/, "");
const TYPES = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".wasm": "application/wasm", ".svg": "image/svg+xml", ".woff2": "font/woff2" };

/** Chromium stands for WebView2 (Windows), WebKit for WKWebView (macOS). */
export const engines = { chromium, webkit };
/** Both checks can run in parts, side by side: ONLY=<regular expression of screens>, LANGS=de,ja. */
export const LANGS = (process.env.LANGS || "en,es,de,ja").split(",");
export const chosen = (scenarios) => Object.entries(scenarios).filter(([name]) => new RegExp(process.env.ONLY || "").test(name));

export async function serve() {
  const server = createServer(async (req, res) => {
    const path = normalize(decodeURIComponent(new URL(req.url, "http://x").pathname)).replace(/^\/$/, "/index.html");
    try {
      const body = await readFile(join(dist, path));
      res.writeHead(200, { "Content-Type": TYPES[extname(path)] || "application/octet-stream" }).end(body);
    } catch {
      res.writeHead(404).end();
    }
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  return { url: `http://127.0.0.1:${server.address().port}/`, close: () => server.close() };
}

/** Draws one scenario. Returns the page and the errors it logged. */
export async function draw(browser, url, scenario, { lang = "en", theme = "light", width = 1280, height = 800, answers = "" } = {}) {
  const page = await browser.newPage({ viewport: { width, height }, reducedMotion: "reduce" });
  const errors = [];
  page.on("pageerror", (e) => errors.push(String(e)));
  page.on("console", (m) => m.type() === "error" && !/404|thumb:|ERR_UNKNOWN_URL_SCHEME|unsupported URL|URL can.t be shown/i.test(m.text()) && errors.push(m.text()));
  const data = scenario.data();
  data.job.settings.language = lang;
  await page.addInitScript(
    `localStorage.setItem("theme", ${JSON.stringify(theme)}); localStorage.setItem("lang", ${JSON.stringify(lang)}); localStorage.setItem("tourDone", "on"); ${answers}; ${backend}(${JSON.stringify(data)});`,
  );
  await page.goto(url);
  await page.waitForSelector(".app");
  await page.waitForFunction(() => window.__calls.some((c) => c[0] === "job_subscribe"));
  await page.waitForTimeout(250);
  for (const step of (scenario.open || "").split(",").filter(Boolean)) {
    if (step === "settings") await page.click(".gear");
    else if (step === "agent") await page.click(".advp + .advp .advl");
    else if (step === "list") await page.click(".seg button:nth-child(2)");
    else if (step.startsWith("row:")) await page.click(`#f${step.slice(4)}`, { position: { x: 60, y: 8 } });
    else await page.click(step);
    await page.waitForTimeout(120);
  }
  await page.waitForTimeout(150);
  return { page, errors };
}

export async function launch(name) {
  return engines[name].launch({ args: name === "chromium" ? ["--no-sandbox"] : [] });
}
