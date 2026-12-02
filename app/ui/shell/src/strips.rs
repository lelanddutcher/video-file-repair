//! The Strips view: one row per file, with a bar as long as the recording. A hatched part of
//! the bar is a **lost span**: time the repair could not bring back, drawn at its real place.
//!
//! Like the List, it is virtual: only the rows on screen (plus a margin) exist. Each row draws
//! its bar on its own small `<canvas>`; the bar redraws when that row's signal, the theme, the
//! zoom or the width changes. The colours come from the CSS tokens, read once per theme
//! ([`Palette`]), and the hatching is a cached `CanvasPattern`.
//!
//! The zoom slider runs from two-line rows (name, camera and folder, then the bar) through
//! compact one-line rows down to a barcode of 7 px bars with no text. Clicking a row selects it
//! (the List and the inspector share the selection) and opens the detail band under it.

use std::cell::RefCell;
use std::collections::HashMap;

use job_protocol::{FileId, FileRow, Status};
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{CanvasPattern, CanvasRenderingContext2d, HtmlCanvasElement};

use crate::icons::{self, icon};
use crate::list::{Group, Minimap, css_var};
use crate::model::{self, Item, Zoom};
use crate::store::Store;
use crate::{Derived, band};

/// Rows drawn above and below the screen.
const OVERSCAN_PX: f64 = 240.0;

/// The theme's colours, read from the CSS tokens.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Palette {
    pub well: String,
    pub well_deep: String,
    pub tx3: String,
    pub cobalt: String,
    pub hatch_bg: String,
    /// Outcome colour per status.
    pub status: HashMap<Status, String>,
}

impl Palette {
    pub fn read() -> Palette {
        let mut status = HashMap::new();
        for s in Status::ALL {
            status.insert(s, css_var(icons::status_color_var(s)));
        }
        Palette {
            well: css_var("--well"),
            well_deep: css_var("--well-deep"),
            tx3: css_var("--tx3"),
            cobalt: css_var("--cobalt"),
            hatch_bg: "#16120c".into(),
            status,
        }
    }

    fn oc(&self, s: Status) -> &str {
        self.status.get(&s).map_or("#888", String::as_str)
    }
}

thread_local! {
    /// Hatch patterns by colour and device pixel ratio.
    static PATTERNS: RefCell<HashMap<(String, u32), CanvasPattern>> = RefCell::new(HashMap::new());
}

/// A diagonal hatch in `color` on a dark ground, 5 px between lines at 1×.
fn hatch(ctx: &CanvasRenderingContext2d, color: &str, bg: &str, dpr: f64) -> Option<CanvasPattern> {
    let key = (color.to_string(), (dpr * 100.0) as u32);
    if let Some(p) = PATTERNS.with(|m| m.borrow().get(&key).cloned()) {
        return Some(p);
    }
    let doc = web_sys::window()?.document()?;
    let c: HtmlCanvasElement = doc.create_element("canvas").ok()?.dyn_into().ok()?;
    let n = (5.0 * dpr).round().max(4.0);
    c.set_width(n as u32);
    c.set_height(n as u32);
    let x: CanvasRenderingContext2d = c.get_context("2d").ok()??.dyn_into().ok()?;
    x.set_fill_style_str(bg);
    x.fill_rect(0.0, 0.0, n, n);
    x.set_stroke_style_str(color);
    x.set_line_width(1.6 * dpr);
    // Lines from bottom-left to top-right, drawn three times so the tile joins up.
    for k in [-1.0, 0.0, 1.0] {
        x.begin_path();
        x.move_to(k * n, n);
        x.line_to(k * n + n, 0.0);
        x.stroke();
    }
    let p = ctx
        .create_pattern_with_html_canvas_element(&c, "repeat")
        .ok()??;
    PATTERNS.with(|m| m.borrow_mut().insert(key, p.clone()));
    Some(p)
}

fn ctx2d(c: &HtmlCanvasElement) -> Option<CanvasRenderingContext2d> {
    c.get_context("2d").ok()??.dyn_into().ok()
}

/// Draws one strip. `w` and `h` are CSS pixels.
#[allow(clippy::too_many_arguments)]
pub fn draw_strip(
    c: &HtmlCanvasElement,
    r: &FileRow,
    longest: f64,
    zoom: Zoom,
    pal: &Palette,
    w: f64,
    h: f64,
) {
    let dpr = web_sys::window()
        .map_or(1.0, |w| w.device_pixel_ratio())
        .max(1.0);
    let (pw, ph) = ((w * dpr).round().max(1.0), (h * dpr).round().max(1.0));
    if c.width() != pw as u32 || c.height() != ph as u32 {
        c.set_width(pw as u32);
        c.set_height(ph as u32);
    }
    let Some(ctx) = ctx2d(c) else { return };
    let _ = ctx.set_transform(dpr, 0.0, 0.0, dpr, 0.0, 0.0);
    ctx.clear_rect(0.0, 0.0, w, h);
    let st = r.status;
    let oc = pal.oc(st);
    let g = model::strip_geom(r, longest, 2.0 / w.max(1.0));
    let bw = (g.len * w).max(2.0);
    let barcode = zoom.barcode();
    let radius = if barcode { 1.5 } else { 3.0 };
    ctx.save();
    rounded(&ctx, 0.0, 0.0, bw, h, radius);
    ctx.clip();

    // A file with no recording to draw: failed or unsupported, hatched across.
    if matches!(st, Status::Failed | Status::Unsupported) {
        let col = if st == Status::Failed {
            oc
        } else {
            pal.tx3.as_str()
        };
        if barcode {
            ctx.set_fill_style_str(if st == Status::Failed {
                oc
            } else {
                &pal.well_deep
            });
            ctx.fill_rect(0.0, 0.0, bw, h);
        } else if let Some(p) = hatch(&ctx, col, &pal.hatch_bg, dpr) {
            ctx.set_fill_style_canvas_pattern(&p);
            ctx.fill_rect(0.0, 0.0, bw, h);
            if zoom.0 == Zoom::MAX {
                ctx.set_font("600 9.5px 'IBM Plex Mono', ui-monospace, monospace");
                ctx.set_text_align("center");
                ctx.set_text_baseline("middle");
                ctx.set_fill_style_str("#fff");
                let label = if st == Status::Failed {
                    "COULD NOT REPAIR"
                } else {
                    "UNSUPPORTED"
                };
                let _ = ctx.fill_text(label, bw / 2.0, h / 2.0 + 0.5);
            }
        }
        ctx.restore();
        return;
    }

    // The bar, tinted by outcome.
    if barcode {
        ctx.set_fill_style_str(oc);
        ctx.fill_rect(0.0, 0.0, bw, h);
    } else {
        ctx.set_fill_style_str(&pal.well_deep);
        ctx.fill_rect(0.0, 0.0, bw, h);
        ctx.set_global_alpha(0.22);
        ctx.set_fill_style_str(oc);
        ctx.fill_rect(0.0, 0.0, bw, h);
        // Faint frame lines, as if thumbnails sat there.
        ctx.set_global_alpha(0.09);
        ctx.set_fill_style_str("#000");
        let fw = if zoom.0 == Zoom::MAX { 50.0 } else { 27.0 };
        let mut x = fw;
        while x < bw {
            ctx.fill_rect(x - 1.0, 0.0, 1.0, h);
            x += fw;
        }
        ctx.set_global_alpha(1.0);
        // The outcome line along the bottom.
        ctx.set_fill_style_str(oc);
        ctx.fill_rect(0.0, h - 2.0, bw, 2.0);
    }

    // Lost spans.
    for s in &g.spans {
        let (x0, x1) = (s.from * bw, s.to * bw);
        let sw = (x1 - x0).max(1.0);
        let (y0, sh) = if s.audio_only {
            (h * 0.68, h * 0.32)
        } else {
            (0.0, h)
        };
        if barcode {
            ctx.set_fill_style_str(if s.cutoff { &pal.well } else { &pal.well_deep });
            ctx.fill_rect(x0, y0, sw, sh);
            continue;
        }
        let col = if s.cutoff {
            pal.tx3.as_str()
        } else {
            pal.oc(Status::Partly)
        };
        if let Some(p) = hatch(&ctx, col, &pal.hatch_bg, dpr) {
            ctx.set_fill_style_canvas_pattern(&p);
            ctx.fill_rect(x0, y0, sw, sh);
        }
        ctx.set_fill_style_str(col);
        ctx.fill_rect(x0, y0, 1.0, sh);
        ctx.fill_rect(x0 + sw - 1.0, y0, 1.0, sh);
    }

    // Not repaired yet: dimmed. Repairing: the part still to do is dimmed, with a moving edge.
    match st {
        Status::Ready | Status::Reading | Status::Waiting | Status::NeedsClip | Status::Healthy => {
            if st != Status::Healthy {
                ctx.set_global_alpha(0.42);
                ctx.set_fill_style_str(&pal.well);
                ctx.fill_rect(0.0, 0.0, bw, h);
                ctx.set_global_alpha(1.0);
            }
        }
        Status::Repairing => {
            let px = (r.progress as f64).clamp(0.0, 1.0) * bw;
            ctx.set_global_alpha(0.6);
            ctx.set_fill_style_str(&pal.well);
            ctx.fill_rect(px, 0.0, bw - px, h);
            ctx.set_global_alpha(1.0);
            ctx.set_fill_style_str(&pal.cobalt);
            ctx.fill_rect(px, 0.0, 2.0, h);
        }
        _ => {}
    }
    ctx.restore();
}

fn rounded(ctx: &CanvasRenderingContext2d, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    ctx.begin_path();
    ctx.move_to(x + r, y);
    ctx.line_to(x + w - r, y);
    ctx.quadratic_curve_to(x + w, y, x + w, y + r);
    ctx.line_to(x + w, y + h - r);
    ctx.quadratic_curve_to(x + w, y + h, x + w - r, y + h);
    ctx.line_to(x + r, y + h);
    ctx.quadratic_curve_to(x, y + h, x, y + h - r);
    ctx.line_to(x, y + r);
    ctx.quadratic_curve_to(x, y, x + r, y);
    ctx.close_path();
}

/// Values every strip row reads.
#[derive(Clone, Copy)]
struct StripCtx {
    /// The longest recording among the rows shown, seconds.
    longest: Memo<f64>,
    palette: Memo<Palette>,
}

#[component]
pub fn Strips() -> impl IntoView {
    let store = expect_context::<Store>();
    let d = expect_context::<Derived>();

    let measure = move || {
        if let Some(w) = store.wall.get_untracked() {
            store.viewport.set(w.client_height() as f64);
            store.wall_width.set(w.client_width() as f64);
            store.scroll_top.set(w.scroll_top() as f64);
        }
    };
    Effect::new(move |_| {
        if store.wall.get().is_some() {
            measure();
        }
    });
    let resize = window_event_listener(leptos::ev::resize, move |_| measure());
    on_cleanup(move || resize.remove());

    // Back to the top when the filter, grouping or zoom changes.
    Effect::new(move |prev: Option<()>| {
        let _ = (
            store.status_filter.get(),
            store.query.get(),
            store.camera_filter.get(),
            store.folder_filter.get(),
            store.group.get(),
            store.sort.get(),
        );
        if prev.is_some()
            && let Some(w) = store.wall.get_untracked()
        {
            w.set_scroll_top(0);
        }
    });
    // Keep the selected row in view when the zoom changes.
    Effect::new(move |prev: Option<u8>| {
        let z = store.zoom.get();
        if prev.is_some_and(|p| p != z)
            && let Some(id) = store.selected.get_untracked()
        {
            crate::select_and_show(store, d.layout, id);
        }
        z
    });

    let longest = Memo::new(move |_| {
        d.layout.with(|l| {
            l.rows
                .iter()
                .filter_map(|&id| store.row(id))
                .filter_map(|r| r.with_untracked(|r| r.bar_seconds()))
                .fold(0.0, f64::max)
        })
    });
    let palette = Memo::new(move |_| {
        // Set the theme on the page first: the tokens are read from it.
        crate::apply_theme(store.theme.get());
        Palette::read()
    });
    provide_context(StripCtx { longest, palette });

    let visible = Memo::new(move |_| {
        let top = store.scroll_top.get();
        let h = store.viewport.get();
        d.layout.with(|l| {
            let r = model::visible(l, top, h, OVERSCAN_PX);
            r.map(|i| (i, l.offsets[i], l.heights[i], l.items[i].clone()))
                .collect::<Vec<_>>()
        })
    });
    let zoom_class = move || Zoom(store.zoom.get()).class();

    view! {
        <div class=move || format!("wall sv {}", zoom_class()) tabindex="0" node_ref=store.wall
            on:scroll=move |ev| {
                let el = event_target::<web_sys::HtmlElement>(&ev);
                store.scroll_top.set(el.scroll_top() as f64);
            }>
            <div class="vs" style=move || format!("height:{}px", d.layout.with(|l| l.total))>
                <For
                    each=move || visible.get()
                    key=|(i, top, h, item)| (*i, *top as i64, *h as i64, match item {
                        Item::Row(id) => *id as i64,
                        Item::Group(g) => -(g.count as i64) - 1,
                        Item::Band(id) => -(*id as i64) - 1_000_000,
                    })
                    children=move |(_, top, h, item)| {
                        let style = format!("top:{top}px;height:{h}px");
                        match item {
                            Item::Row(id) => view! { <div class="vi" style=style><StripRow id=id/></div> }.into_any(),
                            Item::Group(g) => view! { <div class="vi" style=style><Group head=g/></div> }.into_any(),
                            Item::Band(id) => view! { <div class="vi bandi" style=style><band::Band id=id big=false/></div> }.into_any(),
                        }
                    }
                />
            </div>
            <Show when=move || d.layout.with(|l| l.items.is_empty()) && d.counts.with(|c| c.all > 0)>
                <div class="nores">"No files match the filters."</div>
            </Show>
        </div>
        <Minimap/>
    }
}

#[component]
fn StripRow(id: FileId) -> impl IntoView {
    let store = expect_context::<Store>();
    let sc = expect_context::<StripCtx>();
    let Some(row) = store.row(id) else {
        return ().into_any();
    };
    let canvas: NodeRef<html::Canvas> = NodeRef::new();
    Effect::new(move |_| {
        let z = Zoom(store.zoom.get());
        let _ = store.wall_width.get();
        let longest = sc.longest.get();
        let Some(c) = canvas.get() else { return };
        let (w, h) = (c.client_width() as f64, c.client_height() as f64);
        if w < 2.0 || h < 1.0 {
            return;
        }
        sc.palette
            .with(|pal| row.with(|r| draw_strip(&c, r, longest, z, pal, w, h)));
    });
    let sel = move || store.selected.get() == Some(id);
    let title = move || {
        row.with(|r| {
            let mut t = format!("{} · {}", r.name, r.status.label());
            if let Some(n) = &r.note {
                t.push_str(&format!(" · {n}"));
            }
            t
        })
    };
    view! {
        <div class="sr" class:sel=sel title=title
            style=move || format!("--oc:{}", icons::status_color(row.with(|r| r.status)))
            on:click=move |_| store.selected.update(|s| *s = if *s == Some(id) { None } else { Some(id) })>
            {move || row.with(|r| {
                let st = r.status;
                let spin = if icons::spins(st) { "spin" } else { "" };
                let len = r.seconds.map(model::clock).unwrap_or_else(|| "—".into());
                let loss = model::loss_text(r);
                let tag = match (st, &loss) {
                    (Status::Repairing, _) => Some((format!("{}%", (r.progress * 100.0).round() as u32), false)),
                    (_, Some(l)) => Some(l.clone()),
                    (Status::Failed | Status::Unsupported | Status::NeedsClip, None) => Some((st.label().to_string(), false)),
                    _ => None,
                };
                let sub = format!("{} · {}", r.camera, model::folder_tail(&r.folder));
                view! {
                    <span class="st">{icon(icons::status_icon(st), spin)}</span>
                    <span class="nm"><b>{r.name.clone()}</b><span>{sub}</span></span>
                    <span class="mt">
                        <span class="d">{len}</span>
                        {tag.map(|(t, cut)| view! { <span class="tg" class:cut=cut>{t}</span> })}
                    </span>
                }
            })}
            <canvas class="bar" node_ref=canvas></canvas>
        </div>
    }
    .into_any()
}
