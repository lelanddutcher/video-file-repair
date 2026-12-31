// Accessibility of every screen, in light and dark:
//  - axe-core: names, roles, structure, and contrast to WCAG 2.2 AA;
//  - the keyboard: Tab reaches every control, each one shows where the focus is, nothing traps it
//    but an open window, and an open window gives the focus back;
//  - what screen readers hear when a repair moves on and ends.
//
//   cd app && npm run check:accessibility        (needs app/dist: trunk build --release)
//
// This finds mistakes in the page. How it sounds and feels still needs a person with VoiceOver
// and NVDA: docs/testing/accessibility.md.
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { chosen, draw, launch, serve } from "./harness.mjs";
import { scenarios } from "./fixtures.mjs";

const axe = await readFile(createRequire(import.meta.url).resolve("axe-core/axe.min.js"), "utf8");
const site = await serve();
const problems = new Set();
let screens = 0;

/** Everything a mouse can press must be a control the keyboard reaches. */
function unreachable() {
  const bad = [];
  for (const el of document.querySelectorAll("body *")) {
    if (el.closest("[aria-hidden=true],svg,select") || el.classList.contains("scrim")) continue;
    if (getComputedStyle(el).cursor !== "pointer" || !el.getClientRects().length) continue;
    if (el.parentElement && getComputedStyle(el.parentElement).cursor === "pointer") continue;
    if (el.matches("button,a[href],input,select,summary,textarea,[tabindex]") || el.closest("label,[role=row],[role=grid]")) continue;
    bad.push(`only a mouse can press: <${el.tagName.toLowerCase()} class="${el.className}"> "${el.textContent.trim().slice(0, 40)}"`);
  }
  return bad;
}

/** The focused element, and whether the focus shows on it. */
function focused() {
  const el = document.activeElement;
  if (!el || el === document.body) return null;
  // The search box shows the focus around the whole box.
  const s = getComputedStyle(el.closest(".search") || el);
  const ring = (s.outlineStyle !== "none" && parseFloat(s.outlineWidth) >= 2) || s.boxShadow.includes("inset");
  const r = el.getBoundingClientRect();
  window.__n = window.__n || 0;
  if (!el.dataset.seen) el.dataset.seen = String(++window.__n);
  return { key: el.dataset.seen, ring, shown: r.width > 0 && r.bottom > 0 && r.top < innerHeight, name: `<${el.tagName.toLowerCase()} class="${el.className}"> "${(el.getAttribute("aria-label") || el.textContent).trim().slice(0, 40)}"` };
}

for (const engine of (process.env.ENGINES || "chromium").split(",")) {
  const browser = await launch(engine);
  for (const [name, sc] of chosen(scenarios)) {
    for (const theme of ["light", "dark"]) {
      const { page, errors } = await draw(browser, site.url, sc, { theme });
      const at = `${name} ${theme}`;
      errors.forEach((e) => problems.add(`${at}: page error: ${e}`));
      await page.evaluate(axe);
      const r = await page.evaluate(() =>
        window.axe.run(document, { runOnly: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa", "best-practice"], rules: { region: { enabled: false } } }),
      );
      for (const v of r.violations)
        for (const n of v.nodes.slice(0, 12)) {
          const d = n.any[0]?.data;
          const how = d?.contrastRatio ? ` ${d.contrastRatio} (${d.fgColor} on ${d.bgColor})` : "";
          problems.add(`${at}: ${v.id}: ${n.target.join(" ")}${how}`);
        }
      (await page.evaluate(unreachable)).forEach((b) => problems.add(`${name}: ${b}`));
      screens++;
      if (theme === "dark" || engine !== "chromium") {
        await page.close();
        continue;
      }
      // Tab through the screen until the focus comes round.
      const seen = new Set();
      const controls = await page.evaluate(() => {
        const inside = document.querySelector("[aria-modal=true]") || document;
        return [...inside.querySelectorAll("button,input,select,summary,[tabindex='0']")].filter((e) => !e.disabled && e.tabIndex >= 0 && e.getClientRects().length && !e.closest("[aria-hidden=true]") && (e.matches("summary") || !e.closest("details:not([open])"))).length;
      });
      for (let i = 0; i < 200; i++) {
        await page.keyboard.press("Tab");
        const f = await page.evaluate(focused);
        if (!f) continue;
        if (seen.has(f.key)) break;
        seen.add(f.key);
        if (!f.ring) problems.add(`${name}: no visible focus on ${f.name}`);
        if (!f.shown) problems.add(`${name}: focus out of sight on ${f.name}`);
      }
      if (seen.size < controls) problems.add(`${name}: Tab reached ${seen.size} of ${controls} controls`);
      await page.close();
    }
  }

  // The whole flow without a mouse.
  const expect = (ok, what) => ok || problems.add(`keyboard: ${what}`);
  {
    const { page } = await draw(browser, site.url, scenarios.empty);
    await page.focus(".gear");
    await page.keyboard.press("Enter");
    await page.waitForSelector(".sheet");
    expect(await page.evaluate(() => !!document.activeElement.closest(".sheet")), "opening Settings moves the focus into it");
    for (let i = 0; i < 60; i++) await page.keyboard.press("Tab");
    expect(await page.evaluate(() => !!document.activeElement.closest(".sheet")), "Tab stays inside Settings");
    await page.keyboard.press("Escape");
    await page.waitForTimeout(80);
    expect(await page.evaluate(() => !document.querySelector(".sheet") && document.activeElement.matches(".gear")), "Esc closes Settings and gives the focus back");
    await page.close();
  }
  {
    const { page } = await draw(browser, site.url, scenarios.strips);
    await page.click(".seg button:nth-child(2)");
    await page.focus(".wall");
    await page.keyboard.press("Home");
    const first = await page.getAttribute(".wall", "aria-activedescendant");
    await page.keyboard.press("ArrowDown");
    const next = await page.getAttribute(".wall", "aria-activedescendant");
    expect(first && next && first !== next, "the arrow keys move through the files");
    await page.keyboard.press("Enter");
    await page.waitForTimeout(80);
    expect(await page.evaluate(() => !!document.activeElement.closest(".insp")), "Enter goes to the file's details");
    await page.keyboard.press("ArrowRight");
    expect(await page.evaluate(() => document.activeElement.matches("[role=tab][aria-selected=true]:nth-child(2)")), "the arrow keys move through the tabs");
    await page.keyboard.press("Escape");
    await page.waitForTimeout(80);
    expect(await page.evaluate(() => !document.querySelector(".insp") && document.activeElement.matches(".wall")), "Esc closes the details and goes back to the files");
    // Space on a button presses the button, also while a file is selected.
    await page.keyboard.press("ArrowDown");
    await page.focus(".tb .theme button:nth-child(2)");
    await page.keyboard.press("Space");
    expect((await page.getAttribute("html", "data-theme")) === "dark", "Space presses the focused button");
    await page.close();
  }
  {
    const { page } = await draw(browser, site.url, scenarios.repairing);
    const heard = () => page.textContent("[aria-live=polite].sr-only");
    await page.evaluate(() => window.__emit((s) => (s.job.repair = { ...s.job.repair, done: 5, fraction: 0.55 })));
    await page.waitForTimeout(80);
    expect(/50|55/.test(await heard()), `progress is spoken (heard "${await heard()}")`);
    await page.evaluate(() =>
      window.__emit((s) => {
        s.job.phase = "done";
        s.job.repair = { ...s.job.repair, done: 9, total: 9, fraction: 1 };
        s.files[1].row.status = "recovered";
        s.files[2].row.status = "failed";
      }),
    );
    await page.waitForTimeout(80);
    expect(/recovered.*(not be repaired|failed)/i.test(await heard()), `the result is spoken (heard "${await heard()}")`);
    await page.close();
  }
  {
    // "Report this" shows the report, copies exactly that, and opens a form with nothing in it.
    const { page } = await draw(browser, site.url, scenarios.heroFailed, {
      answers: "navigator.clipboard && Object.defineProperty(navigator.clipboard, 'writeText', { value: async (t) => { window.__copied = t; } })",
    });
    await page.click(".rep");
    await page.waitForFunction(() => document.querySelector(".report pre").textContent.includes("Result"));
    expect((await page.textContent(".report pre")).includes("Camera"), "the report names the camera while the box is ticked");
    await page.click(".report .chk input");
    await page.waitForFunction(() => !document.querySelector(".report pre").textContent.includes("Camera"));
    const shown = await page.textContent(".report pre");
    await page.click(".report .btn.pri");
    await page.waitForTimeout(80);
    const [copied, sent] = await page.evaluate(() => [window.__copied, window.__calls.filter((c) => c[0] === "open_report_form")]);
    expect(copied === shown, "the copied text is the shown text");
    expect(sent.length === 1 && Object.keys(sent[0][1]).join() === "form", "the form opens once, without the report in its address");
    await page.close();
  }
  {
    // "Share camera settings" shows the profile, copies exactly that, and opens a form with nothing in it.
    const { page } = await draw(browser, site.url, scenarios.heroHealthy, {
      answers: "navigator.clipboard && Object.defineProperty(navigator.clipboard, 'writeText', { value: async (t) => { window.__copied = t; } })",
    });
    await page.click(".shr");
    await page.waitForFunction(() => document.querySelector(".report pre").textContent.includes("footagefix_camera_profile"));
    const shown = await page.textContent(".report pre");
    await page.click(".report .btn.pri");
    await page.waitForTimeout(80);
    const [copied, sent] = await page.evaluate(() => [window.__copied, window.__calls.filter((c) => c[0] === "open_report_form")]);
    expect(copied === shown, "the copied profile is the shown profile");
    expect(JSON.stringify(sent.map((c) => c[1])) === '[{"form":"camera-profile.yml"}]', "the form opens once, without the profile in its address");
    await page.close();
  }
  {
    // Private agent mode: the way in and out, what is copied, a drop, and what is asked for.
    const { page } = await draw(browser, site.url, scenarios.agentWorking, {
      answers: "navigator.clipboard && Object.defineProperty(navigator.clipboard, 'writeText', { value: async (t) => { window.__copied = t; } })",
    });
    const calls = (name) => page.evaluate((n) => window.__calls.filter((c) => c[0] === n).map((c) => c[1]), name);
    const heard = () => page.textContent("[aria-live=polite].sr-only");
    expect(await page.evaluate(() => document.activeElement.matches(".agent h1")), "opening agent mode moves the focus to its heading");
    const shown = await page.textContent(".acmd");
    await page.focus(".acopy .btn");
    await page.keyboard.press("Enter");
    await page.waitForTimeout(80);
    expect((await page.evaluate(() => window.__copied)) === shown, "the copied commands are the shown commands");
    expect(!/GX0|DJI_|Harbour/.test(shown), "the commands name no file and no folder");
    expect(!/GX0|DJI_|Harbour/.test(await page.title()), "the window's title names no file and no folder");
    await page.click(".afiles .ares .btn");
    expect(JSON.stringify(await calls("agent_reveal")) === '[{"id":"f_288pkhtx56"}]', "the page asks for a file by its id only");
    await page.evaluate(() => window.__agent((v) => (v.protection = "separate_user")));
    await page.waitForTimeout(80);
    expect(/The system keeps it out/.test(await heard()), `a new protection is spoken (heard "${await heard()}")`);
    // A weaker one connects too, then all leave: never better news than there is.
    await page.evaluate(() => window.__agent((v) => (v.protection = "none")));
    await page.waitForTimeout(80);
    expect(/Only its own settings/.test(await heard()), "the weaker protection is spoken");
    expect((await page.locator(".aconn.good").count()) === 0, "no good news with a weak connection");
    await page.evaluate(() => window.__agent((v) => (v.protection = null)));
    await page.waitForTimeout(80);
    expect(/No agent is connected now/.test(await heard()), `the end of the last connection is spoken (heard "${await heard()}")`);
    expect((await calls("job_add_paths")).length === 0, "nothing went into the ordinary list");
    // The list of files follows the counts, each time.
    for (const repaired of [6, 7, 8]) {
      const before = (await calls("agent_files")).length;
      await page.evaluate((n) => window.__agent((v) => (v.counts = { ...v.counts, repaired: n })), repaired);
      await page.waitForTimeout(80);
      expect((await calls("agent_files")).length > before, `the list of files is read again at ${repaired} repaired`);
    }
    await page.click(".ahead .btn:last-child");
    await page.waitForTimeout(80);
    expect(/off/.test(await heard()), "the end is spoken");
    expect((await page.locator(".acmd").count()) === 0, "the key is gone from the screen after Stop");
    // A saved number can be of another card.
    expect((await page.locator(".atiles").count()) === 0, "no numbers while agent mode is off");
    // Deleting asks first, and gives the focus back.
    await page.focus(".aearly .btn");
    await page.keyboard.press("Enter");
    await page.waitForSelector(".sheet");
    expect((await calls("agent_forget")).length === 0, "Forget asks first");
    await page.keyboard.press("Escape");
    await page.waitForTimeout(80);
    expect(await page.evaluate(() => document.activeElement.matches(".aearly .btn")), "Esc keeps the session and gives the focus back");
    await page.click(".ahead .btn");
    expect(await page.isVisible(".dz"), "Back shows the first screen");
    await page.close();
  }
  {
    // While agent mode is off, nobody watches the card. Another one is noticed without a click.
    const { page } = await draw(browser, site.url, scenarios.agentEarlier);
    const looks = () => page.evaluate(() => window.__calls.filter((c) => c[0] === "agent_files").length);
    const good = () => page.locator(".afiles td.good").count();
    const card = (place) =>
      page.evaluate((p) => window.__files([{ id: "f_bcdfghjkmn", name: "C0001.MP4", folder: "", place: p, reason: null, output: null }]), place);
    const hide = (hidden) =>
      page.evaluate((h) => {
        Object.defineProperty(document, "hidden", { value: h, configurable: true });
        document.dispatchEvent(new Event("visibilitychange", { bubbles: true }));
      }, hidden);
    const focus = () => page.evaluate(() => window.dispatchEvent(new Event("focus")));
    await page.waitForSelector(".afiles");
    expect((await good()) > 0, "the first card has repaired files");
    // The same list again does not take the focus away.
    await page.focus(".afiles .ares .btn");
    const first = await looks();
    await page.waitForTimeout(5000);
    expect((await looks()) > first, "it looks again by itself");
    expect(await page.evaluate(() => document.activeElement.matches(".afiles .ares .btn")), "a look that finds the same keeps the focus");
    await card("open");
    await page.waitForTimeout(5000);
    expect((await good()) === 0, "another card is not shown as repaired");
    await card("repaired");
    await focus();
    await page.waitForTimeout(100);
    expect((await good()) === 1, "it looks when the window gets the focus");
    // A failed start: each change of the phase is a new look.
    for (const phase of ["starting", "off"]) {
      const before = await looks();
      await page.evaluate((p) => window.__agent((v) => (v.phase = p)), phase);
      await page.waitForTimeout(100);
      expect((await looks()) > before, `it looks again when the phase is ${phase}`);
    }
    // One look at a time, and what an old look says is not shown after a newer request.
    await page.evaluate(() => {
      window.__slow = 400;
      window.__looks.most = 0;
    });
    await focus();
    await card("open");
    for (let i = 0; i < 3; i++) await focus();
    await page.waitForTimeout(1200);
    expect((await page.evaluate(() => window.__looks.most)) === 1, "one look at a time");
    expect((await good()) === 0, "the last look counts");
    await page.evaluate(() => (window.__slow = 0));
    // A hidden window lets the drive sleep.
    await hide(true);
    const before = await looks();
    await page.waitForTimeout(6000);
    expect((await looks()) === before, "a hidden window does not look");
    await hide(false);
    await page.waitForTimeout(100);
    expect((await looks()) > before, "it looks when the window is back");
    await page.click(".ahead .btn");
    const last = await looks();
    await page.waitForTimeout(5000);
    expect((await looks()) === last, "a closed screen does not look");
    await page.close();
  }
  {
    // However slow the drive is, an old "Repaired" goes about 10 s after its look began. The names stay.
    const old = async (name, slow, during) => {
      const { page } = await draw(browser, site.url, scenarios.agentEarlier);
      const good = () => page.locator(".afiles td.good").count();
      const card = (place) =>
        page.evaluate((p) => window.__files([{ id: "f_bcdfghjkmn", name: "C0001.MP4", folder: "", place: p, reason: null, output: null }]), place);
      const focus = () => page.evaluate(() => window.dispatchEvent(new Event("focus")));
      await page.waitForSelector(".afiles");
      await card("repaired");
      await focus();
      await page.waitForTimeout(200);
      expect((await good()) === 1, `${name}: the first card is repaired`);
      await page.evaluate((ms) => (window.__slow = ms), slow);
      await focus();
      await page.waitForTimeout(100);
      await card("open");
      const start = Date.now();
      let step = 0;
      while ((await good()) && Date.now() - start < 20000) {
        await page.waitForTimeout(100);
        await during?.(page, focus, step++);
      }
      const took = Date.now() - start;
      // One look that began before the change can still be on its way.
      expect(took < slow_limit(slow), `${name}: the old "Repaired" stayed ${(took / 1000).toFixed(1)} s`);
      expect((await page.locator("text=C0001.MP4").count()) === 1, `${name}: the name stays`);
      await page.close();
    };
    const slow_limit = (slow) => (slow < 1000 ? 7000 : 11000);
    const steady = async () => {
      // A look of 3 s on a card that nobody changes: the states do not come and go.
      const { page } = await draw(browser, site.url, scenarios.agentEarlier);
      await page.waitForSelector(".afiles td.good");
      await page.evaluate(() => (window.__slow = 3000));
      let gaps = 0;
      for (const end = Date.now() + 20000; Date.now() < end; await page.waitForTimeout(100)) gaps += !(await page.locator(".afiles td.good").count());
      expect(gaps === 0, `the states of a slow card went away ${gaps} times`);
      await page.close();
    };
    const again = async () => {
      // The list of an earlier server says nothing when a new one runs. The look between them hangs.
      const { page } = await draw(browser, site.url, scenarios.agentEarlier);
      const good = () => page.locator(".afiles td.good").count();
      const phase = (p) => page.evaluate((p) => window.__agent((v) => (v.phase = p)), p);
      await page.waitForSelector(".afiles");
      await phase("starting");
      await phase("on");
      await page.waitForTimeout(12000);
      expect((await good()) > 0, "a server that runs keeps the states on the screen");
      await page.evaluate(() => (window.__slow = 1e8));
      await phase("stopping");
      await phase("off");
      await page.waitForTimeout(100);
      expect((await good()) === 0, "no old state after the stop");
      await phase("starting");
      await phase("on");
      for (let i = 0; i < 10; i++) {
        expect((await good()) === 0, "a new server does not bring the states of the earlier one back");
        await page.waitForTimeout(100);
      }
      await page.close();
    };
    await Promise.all([
      again(),
      old("a quick look", 50),
      old("a look of 3 s", 3000),
      old("a look of 3 s and many focus events", 3000, async (_, focus, n) => n % 15 === 0 && (await focus())),
      old("a look that never ends", 1e8, async (page, _, n) => n === 30 && (await page.locator(".abar .btn").first().click())),
      steady(),
    ]);
  }
  {
    // A session that was found: nothing starts before the person has answered.
    for (const goOn of [false, true]) {
      const { page } = await draw(browser, site.url, scenarios.agentFound);
      const calls = (name) => page.evaluate((n) => window.__calls.filter((c) => c[0] === n).map((c) => c[1]), name);
      const start = page.locator(".acard:not(.afound) .btn.pri");
      expect(await start.isDisabled(), "it cannot start before the answer");
      expect(/Tell the agent less/.test(await page.innerText(".afound")), "it says how much the session tells the agent");
      expect((await page.locator(".afiles").count()) === 0, "its files are not shown before the answer");
      expect(!/repaired\b/.test(await page.locator(".afound p").first().innerText()), "nothing is called repaired before anybody looked");
      await page.focus(`.afound .btn:nth-of-type(${goOn ? 1 : 2})`);
      await page.keyboard.press("Enter");
      await page.waitForTimeout(80);
      expect(JSON.stringify(await calls("agent_answer")) === `[{"goOn":${goOn}}]`, "the answer is sent");
      expect((await page.locator(".afound").count()) === 0, "the question is gone");
      expect(await start.isEnabled(), "now it can start");
      if (goOn) {
        // The healthy folder of the session is on the screen, and can be taken away.
        expect((await page.locator("text=Healthy clips").count()) > 0, "the healthy folder is shown");
        await page.click("text=Remove");
        expect((await calls("agent_no_healthy")).length === 1, "a healthy folder can be removed");
      }
      await page.close();
    }
  }
  {
    // The player: play, jump to damage, compare, keep, close. No mouse needed.
    const { page } = await draw(browser, site.url, scenarios.playerFallback);
    const at = () => page.evaluate(() => +document.querySelector(".scrub input").value);
    const calls = (name) => page.evaluate((n) => window.__calls.filter((c) => c[0] === n).map((c) => c[1]), name);
    await page.waitForSelector(".stage canvas");
    await page.waitForFunction(() => !document.querySelector(".stage .wait"), null, { timeout: 15000 });
    expect(await page.isVisible(".stage .low"), "a file the web view cannot play shows as a preview that says so");
    const lit = () => page.evaluate(() => { const c = document.querySelector(".stage canvas"); return c.getContext("2d").getImageData(0, 0, c.width, c.height).data.some((v, i) => i % 4 !== 3 && v > 40); });
    expect(await lit(), "the preview shows a picture");
    await page.focus(".scrub input");
    await page.keyboard.press("Space");
    await page.waitForTimeout(1500);
    const one = await at();
    expect(one > 0.3 && one < 3, `Space plays (at ${one} s)`);
    await page.keyboard.press("Space");
    await page.waitForTimeout(100);
    const two = await at();
    await page.waitForTimeout(300);
    expect((await at()) === two, "Space pauses");
    await page.focus(".jump:nth-child(2)");
    await page.keyboard.press("Enter");
    await page.waitForTimeout(700);
    const there = await at();
    expect(there > 13 && there < 16, `the button goes to just before the damage (at ${there} s)`);
    await page.focus(".cmp.on");
    await page.keyboard.press("ArrowRight");
    await page.waitForTimeout(200);
    expect((await page.getAttribute(".cmp:nth-child(2)", "aria-checked")) === "true", "the arrow keys choose a result");
    expect(Math.abs((await at()) - there) < 2, "the other result opens at the same moment");
    await page.click(".cmps > .btn");
    await page.waitForTimeout(300);
    expect((await calls("player_keep")).some((a) => a.which === 1), "Keep this one keeps the chosen result");
    expect(/19.4/.test(await page.textContent(".cmp:has(em)")), "the kept result is marked");
    await page.keyboard.press("Escape");
    await page.waitForTimeout(100);
    expect(await page.evaluate(() => !document.querySelector(".player") && document.activeElement.matches(".play")), "Esc closes the player and gives the focus back");
    expect((await calls("player_close")).length === 1, "closing stops the work");
    await page.close();
  }
  await browser.close();
}
site.close();
for (const p of problems) console.log(p);
console.log(`${screens} screens checked, ${problems.size} problems`);
process.exit(problems.size ? 1 : 0);
