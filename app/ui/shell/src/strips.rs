//! The Strips view: one row per file, with a bar as long as the recording. A hatched part of
//! the bar is a **lost span**: time the repair could not bring back, drawn at its real place.
//!
//! Like the List, it is virtual: only the rows on screen (plus a margin) exist. Each row draws
//! its bar on its own small `<canvas>`; the bar redraws when that row's signal, the theme, the
//! zoom or the width changes. The colours come from the CSS tokens, read once per theme
//! ([`Palette`]), and the hatching is a cached `CanvasPattern`.
//!
//! The zoom slider runs from two-line rows (name, camera and folder, then the bar) through
//! compact one-line rows down to a barcode of 7 px bars with no text, then the wall. Clicking a
//! row selects it (the List and the inspector share the selection) and opens the detail band
//! under it.
//!
//! By default each strip fills the row, scaled to its own length (concept E): a one-second
//! clip and a fifteen-minute one are both readable, and the length is printed beside them.
//! "To scale" draws every strip to one time scale instead, the longest filling the row.
//!
//! The wall ([`WallBlock`]) sizes its bars to fill the area ([`model::wall_fit`]). Outcomes
//! differ in shape as well as colour there: Recovered is a solid bar, Partly a bar filled to
//! half its height, Healthy an outline with a light fill, Failed an outline crossed by a
//! diagonal, Unsupported and Empty a dashed outline.

use std::cell::RefCell;
use std::collections::HashMap;

use job_protocol::i18n::{message, tr};
use job_protocol::{FileId, FileRow, Status, ThumbSet};
use job_protocol::{t, tn};
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{CanvasPattern, CanvasRenderingContext2d, HtmlCanvasElement};

use crate::icons::{self, icon};
use crate::list::{Group, Minimap, css_var};
use crate::model::{self, Item, Zoom};
use crate::store::Store;
use crate::thumbs::{self, Thumb};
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
    pub ac: String,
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
            ac: css_var("--ac"),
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

/// Drops the hatch patterns: their small canvases lose their pixels with the others.
pub fn forget_patterns() {
    PATTERNS.with(|m| m.borrow_mut().clear());
}

fn ctx2d(c: &HtmlCanvasElement) -> Option<CanvasRenderingContext2d> {
    let ctx = c
        .get_context("2d")
        .ok()
        .flatten()
        .and_then(|x| x.dyn_into().ok());
    if ctx.is_none() {
        NO_CONTEXT.with(|n| n.set(n.get() + 1));
    }
    ctx
}

thread_local! {
    /// Canvases the web view gave no drawing context (its canvas memory was used up).
    static NO_CONTEXT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Canvases that could not be drawn since the page started (for the measurements).
pub fn no_context() -> u32 {
    NO_CONTEXT.with(|n| n.get())
}

/// Preview frames to draw on a strip, and the counter their images bump when they load.
pub struct Frames<'a> {
    pub set: &'a ThumbSet,
    pub loaded: RwSignal<u32>,
}

/// Draws `img` over `(x, y, w, h)`, cropped to fill it (like CSS `object-fit: cover`).
pub fn draw_cover(
    ctx: &CanvasRenderingContext2d,
    img: &web_sys::HtmlImageElement,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) {
    let (nw, nh) = (img.natural_width() as f64, img.natural_height() as f64);
    if !img.complete() || nw < 1.0 || nh < 1.0 || w < 1.0 || h < 1.0 {
        return;
    }
    let (ia, ta) = (nw / nh, w / h);
    let (sx, sy, sw, sh) = if ia > ta {
        let sw = nh * ta;
        ((nw - sw) / 2.0, 0.0, sw, nh)
    } else {
        let sh = nw / ta;
        (0.0, (nh - sh) / 2.0, nw, sh)
    };
    let _ = ctx.draw_image_with_html_image_element_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
        img, sx, sy, sw, sh, x, y, w, h,
    );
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
    frames: Option<Frames<'_>>,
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

    // A file with no recording to draw: failed, unsupported or empty, hatched across.
    if matches!(st, Status::Failed | Status::Unsupported | Status::Empty) {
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
                let label = match st {
                    Status::Failed => "COULD NOT REPAIR",
                    Status::Empty => "EMPTY",
                    _ => "UNSUPPORTED",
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
        ctx.set_global_alpha(1.0);
        let tiles = frames
            .as_ref()
            .map(|f| {
                model::frame_tiles(r, &f.set.times, f.set.aspect as f64, bw, h)
                    .into_iter()
                    .map(|(a, tw, i)| (a * bw, tw * bw, i))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if let Some(f) = &frames {
            // Preview frames, each cropped to its tile, with a hairline between tiles.
            for &(x, tw, i) in &tiles {
                if let Some(img) = i.and_then(|i| thumbs::image(f.set.id, &f.set.key, i, f.loaded))
                {
                    draw_cover(&ctx, &img, x, 0.0, tw, h);
                }
            }
            ctx.set_global_alpha(0.35);
            ctx.set_fill_style_str("#000");
            for &(x, _, _) in tiles.iter().skip(1) {
                ctx.fill_rect(x, 0.0, 1.0, h);
            }
            ctx.set_global_alpha(1.0);
        } else {
            // Faint frame lines: the neutral placeholder until frames are ready.
            ctx.set_global_alpha(0.09);
            ctx.set_fill_style_str("#000");
            let fw = if zoom.0 == Zoom::MAX { 50.0 } else { 27.0 };
            let mut x = fw;
            while x < bw {
                ctx.fill_rect(x - 1.0, 0.0, 1.0, h);
                x += fw;
            }
            ctx.set_global_alpha(1.0);
        }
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
        Status::Ready
        | Status::Reading
        | Status::Unread
        | Status::Waiting
        | Status::NeedsClip
        | Status::Healthy => {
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
    // The scrolling area also changes width when the inspector opens or closes.
    observe_width(store);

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
    let active = move || {
        let wall = Zoom(store.zoom.get()).wall();
        store
            .selected
            .get()
            .filter(|_| !wall)
            .map(|id| format!("f{id}"))
    };

    view! {
        <div class=move || format!("wall sv {}", zoom_class()) tabindex="0" node_ref=store.wall
            role="grid" aria-label=t!("Files") aria-multiselectable="true"
            aria-rowcount=move || d.layout.with(|l| l.items.len()).to_string()
            aria-activedescendant=active
            on:scroll=move |ev| {
                let el = event_target::<web_sys::HtmlElement>(&ev);
                store.scroll_top.set(el.scroll_top() as f64);
            }>
            <div class="vs" style=move || format!("height:{}px", d.layout.with(|l| l.total))>
                <For
                    each=move || visible.get()
                    key=|(i, top, h, item)| (*i, *top as i64, *h as i64, item.key())
                    children=move |(i, top, h, item)| {
                        let style = format!("top:{top}px;height:{h}px");
                        match item {
                            Item::Row(id) => view! { <div class="vi" style=style><StripRow id=id at=i/></div> }.into_any(),
                            Item::Group(g) => view! { <div class="vi" style=style><Group head=g at=i/></div> }.into_any(),
                            Item::Band(id) => view! { <div class="vi bandi" role="row" style=style><div role="gridcell" class="bandc"><band::Band id=id big=false/></div></div> }.into_any(),
                            Item::Wall { ids, cols, pitch } => view! { <div class="vi" role="row" style=style><WallBlock ids=ids cols=cols pitch=pitch/></div> }.into_any(),
                        }
                    }
                />
            </div>
        </div>
        <Minimap/>
    }
}

#[component]
fn StripRow(id: FileId, at: usize) -> impl IntoView {
    let store = expect_context::<Store>();
    let sc = expect_context::<StripCtx>();
    let Some(row) = store.row(id) else {
        return ().into_any();
    };
    let canvas: NodeRef<html::Canvas> = NodeRef::new();
    let d = expect_context::<Derived>();
    // Frames for this row while it is on screen, at a zoom that shows them, once repaired.
    let slot = thumbs::slot(&store, id);
    let show_frames = Memo::new(move |_| {
        store.previews.get()
            && Zoom(store.zoom.get()).frames()
            && row.with(|r| thumbs::eligible(r.status))
    });
    Effect::new(move |_| {
        if show_frames.get() && slot.state.with(|t| *t == Thumb::Waiting) {
            thumbs::want(store, id);
        }
    });
    on_cleanup(move || thumbs::unwant(id));
    Effect::new(move |_| {
        let z = Zoom(store.zoom.get());
        let _ = store.wall_width.get();
        let _ = store.repaint.get();
        let _ = slot.loaded.get();
        // 0: the strip fills the row at its own scale.
        let longest = if store.to_scale.get() {
            sc.longest.get()
        } else {
            0.0
        };
        let Some(c) = canvas.get() else { return };
        let (w, h) = (c.client_width() as f64, c.client_height() as f64);
        if w < 2.0 || h < 1.0 {
            return;
        }
        let on = show_frames.get();
        slot.state.with(|t| {
            let frames = match t {
                Thumb::Ready(set) if on => Some(Frames {
                    set,
                    loaded: slot.loaded,
                }),
                _ => None,
            };
            sc.palette
                .with(|pal| row.with(|r| draw_strip(&c, r, longest, z, pal, w, h, frames)));
        });
    });
    let sel = move || crate::is_chosen(store, id);
    let title = move || {
        row.with(|r| {
            let mut t = format!("{} · {}", r.name, tr(r.status.label()));
            if let Some(n) = &r.note {
                t.push_str(&format!(" · {}", message(n)));
            }
            if r.moved {
                t.push_str(&format!(" · {}", t!("moved out of the folder")));
            }
            t
        })
    };
    view! {
        <div class="sr" class:sel=sel title=title id=format!("f{id}") role="row" aria-rowindex=(at + 1).to_string()
            aria-selected=move || sel().to_string()
            aria-label=move || row.with(model::spoken)
            style=move || format!("--oc:{}", icons::status_color(row.with(|r| r.status)))
            on:click=move |ev| crate::click_row(store, d.layout, id, &ev)>
            {move || row.with(|r| {
                let st = r.status;
                let spin = if icons::spins(st) { "spin" } else { "" };
                let len = r.seconds.map(model::length_text).unwrap_or_else(|| "—".into());
                let loss = model::loss_text(r);
                let tag = match (st, &loss) {
                    (Status::Repairing, _) => Some((format!("{}%", (r.progress * 100.0).round() as u32), false)),
                    (_, Some(l)) => Some(l.clone()),
                    (Status::Failed | Status::Unsupported | Status::Empty | Status::NeedsClip, None) => Some((tr(st.label()).to_string(), false)),
                    _ => None,
                };
                let sub = format!("{} · {}", message(&r.camera), model::folder_tail(&r.folder));
                view! {
                    <span class="st">{icon(icons::status_icon(st), spin)}</span>
                    <span class="nm" role="gridcell"><b>{r.name.clone()}</b>
                        {r.moved.then(|| view! { <em class="mv">{icon(icons::AWAY, "")}{t!("Moved")}</em> })}
                        <span>{sub}</span></span>
                    <span class="mt" role="gridcell">
                        <span class="d">{len}</span>
                        {tag.map(|(t, cut)| view! { <span class="tg" class:cut=cut>{t}</span> })}
                    </span>
                }
            })}
            <canvas class="bar" aria-hidden="true" node_ref=canvas></canvas>
        </div>
    }
    .into_any()
}

/// Calls the Strips' measure whenever the scrolling area changes size (the inspector opens,
/// the window resizes), so bars and the wall's columns follow.
fn observe_width(store: Store) {
    Effect::new(move |_| {
        let Some(wall) = store.wall.get() else { return };
        let cb = Closure::<dyn FnMut()>::new(move || {
            if let Some(w) = store.wall.get_untracked() {
                let width = w.client_width() as f64;
                if (width - store.wall_width.get_untracked()).abs() >= 1.0 {
                    store.wall_width.set(width);
                    store.viewport.set(w.client_height() as f64);
                }
            }
        });
        if let Ok(ro) = web_sys::ResizeObserver::new(cb.as_ref().unchecked_ref()) {
            ro.observe(&wall);
            let ro = send_wrapper(ro);
            on_cleanup(move || ro.with_some(|r| r.disconnect()));
        }
        cb.forget();
    });
}

/// A JavaScript value kept on the one WebAssembly thread (Leptos asks cleanups to be `Send`).
fn send_wrapper<T: 'static>(v: T) -> StoredValue<Option<T>, LocalStorage> {
    StoredValue::new_local(Some(v))
}

trait WithLocal<T> {
    fn with_some(&self, f: impl FnOnce(&T));
}

impl<T: 'static> WithLocal<T> for StoredValue<Option<T>, LocalStorage> {
    fn with_some(&self, f: impl FnOnce(&T)) {
        self.with_value(|v| {
            if let Some(v) = v {
                f(v)
            }
        });
    }
}

/// A block of the barcode wall: up to [`model::WALL_BLOCK`] lines of `cols` bars on one canvas.
/// Each bar is a file: its length is the recording's, its colour the outcome, its gaps the lost
/// spans. Click picks (with ⌘ or ⇧ as in the rows); hovering names the file.
#[component]
fn WallBlock(ids: Vec<FileId>, cols: usize, pitch: f64) -> impl IntoView {
    let store = expect_context::<Store>();
    let sc = expect_context::<StripCtx>();
    let d = expect_context::<Derived>();
    let canvas: NodeRef<html::Canvas> = NodeRef::new();
    let rows: Vec<(FileId, RwSignal<FileRow>)> = ids
        .iter()
        .filter_map(|&id| store.row(id).map(|r| (id, r)))
        .collect();
    let rows = StoredValue::new(rows);
    Effect::new(move |_| {
        let _ = store.wall_width.get();
        let _ = store.repaint.get();
        let longest = sc.longest.get();
        let sel = store.selected.get();
        let picked = store.picked.get();
        let Some(c) = canvas.get() else { return };
        let (w, h) = (c.client_width() as f64, c.client_height() as f64);
        if w < 2.0 || h < 1.0 {
            return;
        }
        sc.palette.with(|pal| {
            rows.with_value(|rows| {
                draw_wall(&c, rows, cols, pitch, longest, pal, w, h, |id| {
                    sel == Some(id) || picked.contains(&id)
                })
            })
        });
    });
    let at = move |ev: &web_sys::MouseEvent| -> Option<FileId> {
        let c = canvas.get_untracked()?;
        let colw = c.client_width() as f64 / cols as f64;
        let col = (ev.offset_x() as f64 / colw).floor() as usize;
        let line = (ev.offset_y() as f64 / pitch).floor() as usize;
        let i = line * cols + col.min(cols - 1);
        rows.with_value(|r| r.get(i).map(|x| x.0))
    };
    let label = tn!(
        ids.len(),
        "{n} file as a bar; use the arrow keys to move",
        "{n} files as bars; use the arrow keys to move"
    );
    view! {
        <div role="gridcell"><canvas class="wallc" node_ref=canvas role="img" aria-label=label
            style=format!("height:{}px", ids.len().div_ceil(cols) as f64 * pitch)
            on:click=move |ev| {
                if let Some(id) = at(&ev) {
                    crate::click_row(store, d.layout, id, &ev);
                }
            }
            on:mousemove=move |ev| {
                let t = at(&ev)
                    .and_then(|id| store.row(id))
                    .map(|r| r.with_untracked(|r| format!("{} · {}", r.name, tr(r.status.label()))))
                    .unwrap_or_default();
                if let Some(c) = canvas.get_untracked() {
                    let _ = c.set_attribute("title", &t);
                }
            }></canvas></div>
    }
}

/// Draws a wall block.
#[allow(clippy::too_many_arguments)]
fn draw_wall(
    c: &HtmlCanvasElement,
    rows: &[(FileId, RwSignal<FileRow>)],
    cols: usize,
    pitch: f64,
    longest: f64,
    pal: &Palette,
    w: f64,
    h: f64,
    chosen: impl Fn(FileId) -> bool,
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
    let colw = w / cols as f64;
    // Room between columns and lines grows with the bars.
    let gap_x = (pitch * 0.5).clamp(6.0, 14.0);
    let full = (colw - gap_x).max(4.0);
    let bh = (pitch - (pitch * 0.22).round().max(1.0)).max(1.0);
    let radius = if pitch >= 10.0 { 3.0 } else { 0.0 };
    let line = if pitch >= 10.0 { 1.5 } else { 1.0 };
    for (i, (id, row)) in rows.iter().enumerate() {
        let (x, y) = ((i % cols) as f64 * colw, (i / cols) as f64 * pitch);
        row.with(|r| {
            let st = r.status;
            let g = model::strip_geom(r, longest, 1.5 / full);
            // On the wall a bar's length follows the log of the recording's: one very long file
            // must not shrink every other bar to a dot.
            let bw = (model::wall_share(g.len) * full).max(3.0);
            let pending = matches!(
                st,
                Status::Ready
                    | Status::Reading
                    | Status::Unread
                    | Status::Waiting
                    | Status::NeedsClip
            );
            let oc = if matches!(st, Status::Unsupported | Status::Empty) {
                pal.tx3.as_str()
            } else {
                pal.oc(st)
            };
            ctx.set_global_alpha(if pending { 0.45 } else { 1.0 });
            ctx.save();
            rounded(&ctx, x, y, bw, bh, radius);
            ctx.clip();
            match st {
                // Outlines: the shape says the outcome, not only the colour.
                Status::Failed | Status::Unsupported | Status::Empty | Status::Healthy => {
                    ctx.set_global_alpha(if st == Status::Healthy { 0.3 } else { 0.12 });
                    ctx.set_fill_style_str(oc);
                    ctx.fill_rect(x, y, bw, bh);
                    ctx.set_global_alpha(1.0);
                    if st == Status::Failed {
                        ctx.set_stroke_style_str(oc);
                        ctx.set_line_width(line);
                        ctx.begin_path();
                        ctx.move_to(x, y + bh);
                        ctx.line_to(x + bw, y);
                        ctx.stroke();
                    }
                }
                // Partly: filled to half its height, like its half-disc icon.
                Status::Partly => {
                    ctx.set_global_alpha(0.35);
                    ctx.set_fill_style_str(oc);
                    ctx.fill_rect(x, y, bw, bh);
                    ctx.set_global_alpha(1.0);
                    let half = (bh / 2.0).max(1.0);
                    ctx.fill_rect(x, y + bh - half, bw, half);
                }
                _ => {
                    ctx.set_fill_style_str(oc);
                    ctx.fill_rect(x, y, bw, bh);
                }
            }
            ctx.restore();
            if matches!(
                st,
                Status::Failed | Status::Unsupported | Status::Empty | Status::Healthy
            ) {
                ctx.set_stroke_style_str(oc);
                ctx.set_line_width(line);
                if matches!(st, Status::Unsupported | Status::Empty) {
                    let dash = js_sys::Array::of2(&2.0.into(), &2.0.into());
                    let _ = ctx.set_line_dash(&dash);
                }
                rounded(
                    &ctx,
                    x + line / 2.0,
                    y + line / 2.0,
                    bw - line,
                    bh - line,
                    radius,
                );
                ctx.stroke();
                let _ = ctx.set_line_dash(&js_sys::Array::new());
            }
            ctx.set_global_alpha(1.0);
            for s in g.spans.iter().filter(|s| !s.audio_only) {
                ctx.set_fill_style_str(if s.cutoff { &pal.well } else { &pal.well_deep });
                ctx.fill_rect(x + s.from * bw, y, ((s.to - s.from) * bw).max(1.0), bh);
            }
            if st == Status::Repairing {
                let px = (r.progress as f64).clamp(0.0, 1.0) * bw;
                ctx.set_fill_style_str(&pal.well);
                ctx.fill_rect(x + px, y, bw - px, bh);
            }
            if chosen(*id) {
                ctx.set_stroke_style_str(&pal.ac);
                ctx.set_line_width(2.0);
                ctx.stroke_rect(x - 1.5, y - 1.0, bw + 3.0, bh + 2.0);
            }
        });
    }
}
