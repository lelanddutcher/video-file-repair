// Draws every screen in every language, at the smallest and a large window, and fails when
//  - a text is still English although it has a translation,
//  - a label is cut off or runs out of its box or the window,
//  - the page logs an error.
//
//   cd app && npm run check:languages            (needs app/dist: trunk build --release)
//   ONLY=agent LANGS=de npm run check:languages  only some screens and languages
//   SHOTS=dir npm run check:languages            also saves a picture of every screen
import { readFile, mkdir } from "node:fs/promises";
import { LANGS, chosen, draw, launch, serve } from "./harness.mjs";
import { scenarios } from "./fixtures.mjs";

const SIZES = [
  [1024, 700],
  [1600, 1000],
];
const shots = process.env.SHOTS;
if (shots) await mkdir(shots, { recursive: true });

/** English text -> translation, from the .po file. */
async function catalogue(lang) {
  if (lang === "en") return {};
  const po = await readFile(new URL(`../../protocol/locales/${lang}.po`, import.meta.url), "utf8");
  const out = {};
  for (const m of po.matchAll(/^msgid (".+")\nmsgstr (".+")$/gm)) out[JSON.parse(m[1])] = JSON.parse(m[2]);
  return out;
}

/** Runs in the page: the texts on it, and the boxes whose text does not fit. */
function inspect() {
  const texts = [];
  const bad = [];
  const seen = (el) => {
    const s = getComputedStyle(el);
    const r = el.getBoundingClientRect();
    return s.visibility !== "hidden" && s.display !== "none" && r.width > 1 && r.height > 1;
  };
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  for (let n; (n = walker.nextNode()); ) {
    const t = n.textContent.trim();
    if (t && seen(n.parentElement)) texts.push(t);
  }
  for (const el of document.querySelectorAll("[title],[aria-label],[placeholder],[alt]"))
    for (const a of ["title", "aria-label", "placeholder", "alt"]) if (el.getAttribute(a)) texts.push(el.getAttribute(a));

  // Controls and headings must show their whole text. Names, folders and notes may end in "…".
  const whole = "button:not(.save):not(.xb), .btn, .chip, .seg button, .tgl, .tabs button, h1, h2, h3, .rlab, .sl, .how li, .opt, .chk, .tot, .badge, .ot span, .oh .op, .res .rt, .act-ph, .wl, .alt, dt, .stg .ss, .legend span, .sum, small, .adv, .qa";
  for (const el of document.querySelectorAll(whole)) {
    if (!seen(el)) continue;
    const r = el.getBoundingClientRect();
    const name = `${el.tagName.toLowerCase()}.${el.className} "${el.textContent.trim().slice(0, 50)}"`;
    if (el.scrollWidth > el.clientWidth + 1 && getComputedStyle(el).display !== "inline") bad.push(`cut off: ${name} (${el.scrollWidth} > ${el.clientWidth})`);
    // The chips scroll sideways when there are many.
    if (!el.closest(".chips") && (r.right > innerWidth + 1 || r.left < -1)) bad.push(`outside the window: ${name}`);
    // Inside its row or bar.
    const box = el.closest(".foot, .h1, .bulk, .insp, .rail, .sheet, .dz, .well, .tb");
    if (box) {
      const b = box.getBoundingClientRect();
      if (r.right > b.right + 1 || r.left < b.left - 1) bad.push(`outside its box: ${name}`);
    }
  }
  // Neighbours in a bar must not lie over each other.
  for (const bar of document.querySelectorAll(".foot, .h1, .tools, .acts, .btns, .well")) {
    const kids = [...bar.children].filter(seen).map((k) => [k, k.getBoundingClientRect()]);
    for (let i = 1; i < kids.length; i++) {
      const [a, b] = [kids[i - 1][1], kids[i][1]];
      if (a.right > b.left + 1 && a.top < b.bottom - 1 && b.top < a.bottom - 1)
        bad.push(`overlap in .${bar.className}: "${kids[i - 1][0].textContent.trim().slice(0, 30)}" and "${kids[i][0].textContent.trim().slice(0, 30)}"`);
    }
  }
  // Every column of the list has its heading above it.
  const cells = (row) => (row ? [...row.children].filter((c) => c.getClientRects().length).map((c) => c.getBoundingClientRect()) : []);
  const heads = cells(document.querySelector(".lh"));
  const under = cells(document.querySelector(".lr"));
  if (heads.length !== under.length || heads.some((h, i) => Math.abs(h.left - under[i].left) > 8))
    bad.push("the list's headings are not above their columns");
  return { texts, bad };
}

const site = await serve();
const problems = new Set();
let drawn = 0;
for (const engine of (process.env.ENGINES || "chromium").split(",")) {
  const browser = await launch(engine);
  for (const lang of LANGS) {
    const cat = await catalogue(lang);
    for (const [name, sc] of chosen(scenarios)) {
      for (const [width, height] of SIZES) {
        const theme = width > 1200 ? "dark" : "light";
        const { page, errors } = await draw(browser, site.url, sc, { lang, theme, width, height });
        const { texts, bad } = await page.evaluate(inspect);
        const at = `${lang} ${name} ${width}x${height} ${engine}`;
        for (const e of errors) problems.add(`${at}: page error: ${e}`);
        for (const b of bad) problems.add(`${at}: ${b}`);
        for (const t of texts) if (cat[t] && cat[t] !== t) problems.add(`${lang}: still English: "${t}" (${name})`);
        // Sentences of the engine with no entry stay English: in German they show themselves.
        if (lang === "de")
          for (const t of texts)
            if (/\b(the|this|was|with|is|and|of)\b/.test(t) && !/\b(der|die|das|ist|und|mit|von|was)\b/i.test(t) && !/^\d+:\d\d /.test(t))
              problems.add(`${lang}: not translated: "${t.slice(0, 160)}" (${name})`);
        if (shots) await page.screenshot({ path: `${shots}/${name}-${lang}-${width}-${theme}-${engine}.png` });
        drawn++;
        await page.close();
      }
    }
  }
  await browser.close();
}
site.close();
for (const p of problems) console.log(p);
console.log(`${drawn} screens drawn, ${problems.size} problems`);
process.exit(problems.size ? 1 : 0);
