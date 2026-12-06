//! Vision pipelines (port of the platform's takeoffPipeline / takeoffGeometry):
//! - detect: tiled symbol sweep → pending marks, deduplicated
//! - calibrate: find a printed dimension, pin its two endpoints, set the scale,
//!   cross-check against a second dimension
//! - trace: tiled polylines / polygons → measurements
//!
//! Every call is an OpenAI-format image chat call to `ctx.llm`, so it runs on
//! llama-server or a cloud model alike. Coordinates go through the dialect.

use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex as StdMutex;

use image::RgbaImage;
use serde::Deserialize;
use serde_json::{json, Value};
use takeoff_core::coords::{extract_array, image_fit, safe_max_edge, Dialect};
use takeoff_core::geometry::{iou, point_distance_px, scale_units_per_px};
use takeoff_core::*;
use takeoff_pdf::FracRect;

use super::doors;
use super::items::{ai_meta, is_duplicate, resolve_category};
use super::render::{evidence, render_view, RegionArg, RenderSpec};
use super::{view_box_to_page, ToolCtx, ToolOutput};
use crate::{llm, AgentEvent, ProviderConfig};

const TILE_PX: f64 = 1000.0;
const TILE_STRIDE: f64 = 800.0;
const DETECT_DPI: f32 = 200.0;
const MAX_TILES: usize = 140;

fn png(img: &RgbaImage) -> Vec<u8> {
	let mut out = Vec::new();
	let _ = img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png);
	out
}

fn is_local(p: &ProviderConfig) -> bool {
	crate::is_local_endpoint(&p.base_url)
}

fn concurrency(p: &ProviderConfig) -> usize {
	if is_local(p) {
		2
	} else {
		6
	}
}

/// One image chat call: `text` then images. Returns the reply text.
fn ask(p: &ProviderConfig, text: &str, images: &[&[u8]]) -> Result<String, String> {
	let mut content = vec![json!({"type": "text", "text": text})];
	for img in images {
		content.push(llm::image_part(img, &p.model));
	}
	let msgs = vec![json!({"role": "user", "content": content})];
	llm::complete_with(p, &msgs, Some(4096), is_local(p)).map(|(t, _, _)| t)
}

/// Rendered tile of a page, with where it sits (fractions) and what the model sees.
struct Tile {
	region: FracRect,
	png: Vec<u8>,
	seen: (u32, u32),
}

fn tiles(ctx: &mut ToolCtx, page: u32, scope: FracRect, dpi: f32, tile_px: f64, stride_px: f64, max: usize) -> Result<Vec<Tile>, String> {
	let (w_pt, h_pt) = ctx.doc.lock().page_size_pt(page);
	let (pw, ph) = (w_pt * dpi as f64 / 72.0, h_pt * dpi as f64 / 72.0);
	let (x0, y0, x1, y1) = (scope.x * pw, scope.y * ph, (scope.x + scope.w) * pw, (scope.y + scope.h) * ph);
	let starts = |a: f64, b: f64| -> Vec<f64> {
		let mut v = vec![];
		let mut s = a;
		loop {
			v.push(s);
			if s + tile_px >= b {
				break;
			}
			s += stride_px;
		}
		v
	};
	let (xs, ys) = (starts(x0, x1), starts(y0, y1));
	if xs.len() * ys.len() > max {
		return Err(format!(
			"that scope needs {} tiles (max {max} per call). Narrow it: one region or page at a time.",
			xs.len() * ys.len()
		));
	}
	let mut out = Vec::new();
	for y in &ys {
		for x in &xs {
			let r = FracRect { x: x / pw, y: y / ph, w: (tile_px.min(x1 - x)) / pw, h: (tile_px.min(y1 - y)) / ph };
			let rendered = ctx.drawing.render(page, dpi, r, None).map_err(|e| e.to_string())?;
			let mut img = rendered.image;
			let seen = image_fit(&ctx.model_for_vision(), img.width(), img.height());
			if seen != img.dimensions() {
				img = image::imageops::resize(&img, seen.0, seen.1, image::imageops::FilterType::Triangle);
			}
			out.push(Tile { region: rendered.region, png: png(&img), seen });
		}
	}
	Ok(out)
}

impl ToolCtx {
	fn vision(&self) -> Result<ProviderConfig, String> {
		match &self.llm {
			Some(p) if p.vision => Ok(p.clone()),
			Some(_) => Err("the selected model has no vision, so it can't run this sweep — pick a vision model".into()),
			None => Err("no model is configured for vision sweeps".into()),
		}
	}
	fn model_for_vision(&self) -> String {
		self.llm.as_ref().map(|p| p.model.clone()).unwrap_or_else(|| self.model_id.clone())
	}
	fn vision_dialect(&self) -> Dialect {
		takeoff_core::coords::dialect_for(&self.model_for_vision())
	}
}

/// Run `f` over items with a few worker threads; results keep input order.
fn parallel<T: Sync, R: Send>(items: &[T], workers: usize, cancel: &(dyn Fn() -> bool + Sync), f: impl Fn(&T) -> R + Sync) -> Vec<Option<R>> {
	let next = AtomicUsize::new(0);
	let out: StdMutex<Vec<Option<R>>> = StdMutex::new((0..items.len()).map(|_| None).collect());
	// Workers' model calls stop with the turn too.
	let stop = llm::thread_cancel();
	std::thread::scope(|s| {
		for _ in 0..workers.max(1).min(items.len().max(1)) {
			s.spawn(|| loop {
				llm::set_thread_cancel(stop.clone());
				let i = next.fetch_add(1, Ordering::Relaxed);
				if i >= items.len() || cancel() {
					break;
				}
				let r = f(&items[i]);
				out.lock().unwrap()[i] = Some(r);
			});
		}
	});
	out.into_inner().unwrap()
}

fn scope_of(ctx: &ToolCtx, page: Option<u32>, region: Option<&RegionArg>, view: Option<&String>, bbox: Option<&Value>) -> Result<(u32, FracRect), String> {
	if let Some(vid) = view {
		let v = ctx.view(vid)?;
		return Ok(match bbox {
			Some(b) => {
				let (x, y, w, h) = view_box_to_page(&v, b)?;
				(v.page, FracRect { x, y, w, h })
			}
			None => (v.page, v.region),
		});
	}
	let page = ctx.page_or_current(page)?;
	Ok((page, region.map(|r| FracRect { x: r.x, y: r.y, w: r.w, h: r.h }).unwrap_or(FracRect::FULL)))
}

// ── detect ─────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct DetectTarget {
	pub category: String,
	pub hint: String,
}

#[derive(Deserialize)]
pub struct DetectArgs {
	/// Category id or name (created if new) — single-symbol sweep.
	pub category: Option<String>,
	/// What the symbol looks like, in words.
	pub symbol_hint: Option<String>,
	/// Up to 8 symbols in one sweep (each tile is read once for all).
	pub targets: Option<Vec<DetectTarget>>,
	/// The symbol's legend sample, read off a view.
	pub legend_view: Option<String>,
	pub legend_box: Option<Value>,
	pub page: Option<u32>,
	pub region: Option<RegionArg>,
	/// Scope = this view (optionally a box in it).
	pub view: Option<String>,
	#[serde(rename = "box")]
	pub bbox: Option<Value>,
	pub hidden_layers: Option<Vec<String>>,
}

const EMPTY_RULE: &str = "IMPORTANT: Many sections contain NO instances at all — for those, respond with exactly []. \
An empty array is a correct and expected answer; NEVER guess or invent boxes just to return something. \
Include a box ONLY when you can clearly and unambiguously see the symbol.";

struct Det {
	target: usize,
	b: (f64, f64, f64, f64),
	edge: bool,
	note: Option<String>,
	/// Read from the line work (a door swing), not a model's box.
	exact: bool,
}

/// Which swing doors an item asks for, going by its name.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DoorKind {
	Any,
	/// One leaf.
	Single,
	/// Two leaves in one opening.
	Double,
}

/// Words in an item's name that make it something other than a door drawn
/// with a swing: another kind of door, or a part or device on or by a door.
const NOT_A_SWING_DOOR: &[&str] = &[
	"overhead", "sliding", "slider", "slide", "rolling", "roll", "rollup", "coiling", "pocket", "bifold", "fold", "folding", "accordion", "revolving", "sectional", "garage", "barn", "shutter", "grille", "gate", "hatch", "access", "cabinet", "elevator", "acting",
	"tag", "number", "schedule", "hardware", "frame", "bell", "holder", "contact", "closer", "operator", "strike", "stop", "handle", "lock", "hinge", "sill", "threshold", "sign", "signage", "valve", "unit", "switch", "sensor", "reader", "louver", "louvre", "plate", "seal", "sweep", "gasket", "knob", "pull", "viewer",
];

/// Whether an item is a door drawn with a swing, and which doors it asks for.
/// Decided from the item's NAME alone, on whole words: a hint also describes
/// what is around the symbol ("exit sign above doors"), and "outdoor unit",
/// "door closer" or "overhead door" are not swing doors.
pub fn swing_door(name: &str) -> Option<DoorKind> {
	let lower = name.to_lowercase();
	let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
	// The word itself or its plural.
	let is = |w: &str, k: &str| w == k || w.strip_suffix('s') == Some(k) || w.strip_suffix("es") == Some(k);
	let has = |ks: &[&str]| words.iter().any(|w| ks.iter().any(|k| is(w, k)));
	if !has(&["door"]) || has(NOT_A_SWING_DOOR) {
		return None;
	}
	Some(match (has(&["single", "sgl"]), has(&["double", "dbl", "pair", "paired"])) {
		(true, false) => DoorKind::Single,
		(false, true) => DoorKind::Double,
		_ => DoorKind::Any,
	})
}

/// Door items that are drawn as swings (not overhead, sliding, tags, closers…).
pub fn is_swing_door(name: &str) -> bool {
	swing_door(name).is_some()
}

/// Each door to the target that asks for it (`kinds[i]`: target `i`'s door
/// kind, None = not a door target), as indices into `found`. None when a door
/// would go to two targets: the line work cannot tell those apart.
fn share_doors(kinds: &[Option<DoorKind>], found: &[doors::Door]) -> Option<Vec<Option<Vec<usize>>>> {
	let mut times = vec![0; found.len()];
	let shares: Vec<Option<Vec<usize>>> = kinds
		.iter()
		.map(|k| {
			let k = (*k)?;
			let mine: Vec<usize> = (0..found.len()).filter(|&d| k == DoorKind::Any || (k == DoorKind::Double) == (found[d].leaves == 2)).collect();
			mine.iter().for_each(|&d| times[d] += 1);
			Some(mine)
		})
		.collect();
	times.iter().all(|n| *n <= 1).then_some(shares)
}

const PT_PER_M: f64 = 72.0 / 0.0254;
/// Door leaf widths looked for, metres.
const LEAF_M: (f64, f64) = (0.35, 1.5);
/// Swing radii looked for on paper, points, whatever the scale says: a 1.5 m
/// leaf at 1:20 is 213 pt, and beyond a plan's range there are only fillets,
/// kerbs and site curves to find.
const SWING_PT: (f64, f64) = (4.0, 300.0);

/// A printed scale that a plan with door swings may be drawn at. A slope is
/// written the same way ("1:12", "RAMP 1:20 MAX"), so a bare ratio steeper
/// than 1:20 and one beside a slope word are not taken as scales.
fn plan_scale_callout(text: &str) -> Option<f64> {
	let k = parse_scale_callout(text)?;
	let lower = text.to_lowercase();
	let slope = lower.contains('%') || lower.split(|c: char| !c.is_alphanumeric()).any(|w| ["slope", "sloped", "ramp", "grade", "gradient", "pitch", "rise", "fall", "max", "min", "maximum", "minimum"].contains(&w));
	let steepest = if text.contains('=') { 5.0 } else { 20.0 };
	(!slope && (steepest..=1000.0).contains(&k)).then_some(k)
}

/// A length in metres, in words in `unit` ("0.35", "1150").
fn length_in(metres: f64, unit: &str) -> String {
	let v = metres * takeoff_core::units::length_factor("m", unit).unwrap_or(1.0);
	if v >= 100.0 {
		format!("{v:.0}")
	} else {
		format!("{v:.2}").trim_end_matches('0').trim_end_matches('.').to_string()
	}
}

/// What the line work says about swing doors in a scope.
struct DoorRead {
	/// Boxes in page fractions.
	doors: Vec<doors::Door>,
	/// The leaf widths that were looked for, in words.
	searched: String,
}

/// Door swings (arc + leaf) in the scope's own line work. Err says why the
/// line work cannot answer here (the model sweeps instead).
fn door_swings(ctx: &mut ToolCtx, page: u32, scope: FracRect, hidden_layers: Option<&[String]>) -> Result<DoorRead, String> {
	// The line work comes with every layer on: swings on a hidden layer would be counted.
	let hidden = match hidden_layers {
		Some(h) => !h.is_empty(),
		None => !ctx.doc.lock().data.hidden_layers.is_empty(),
	};
	if hidden || !ctx.drawing.default_off_layers().is_empty() {
		return Err("a PDF layer is hidden, and the line work can only be read with every layer on".into());
	}
	let idx = ctx.snap_index(page).map_err(|e| format!("the page's line work could not be read ({e})"))?;
	let (w, h) = ctx.doc.lock().page_size_pt(page);
	let pt_per_m = |s: &PageScale| Some(1.0 / (scale_units_per_px(s, w, h)? * takeoff_core::units::length_factor(&s.unit, "m")?)).filter(|k: &f64| k.is_finite() && *k > 0.0);
	// Swing radii of a door leaf at `k` points per metre.
	let radii = |k: f64| ((LEAF_M.0 * k).max(SWING_PT.0), (LEAF_M.1 * k).min(SWING_PT.1));
	let page_scale = ctx.doc.lock().data.scale_for(page).and_then(|s| Some((pt_per_m(s)?, s.unit.clone())));
	// Details at their own scale (viewports) that the scope touches.
	let details: Vec<(f64, String)> = ctx.doc.lock().data.viewports.iter().filter(|v| v.page == page && v.x < scope.x + scope.w && v.x + v.w > scope.x && v.y < scope.y + scope.h && v.y + v.h > scope.y).filter_map(|v| Some((pt_per_m(&v.scale)?, v.scale.unit.clone()))).collect();
	// Where no scale is set: the scales printed on the sheet ("1 : 50",
	// "1/4\" = 1'-0\""), else 1:200 to 1:20-ish.
	let unscaled = page_scale.is_none().then(|| {
		let printed: Vec<f64> = ctx.drawing.text_runs(page, None, 20_000).unwrap_or_default().iter().filter_map(|t| plan_scale_callout(&t.text)).collect();
		if printed.is_empty() {
			return ((8.0, 150.0), String::new());
		}
		let (lo, hi) = printed.iter().fold((f64::MAX, f64::MIN), |(a, b), k| (a.min(*k), b.max(*k)));
		let r = ((LEAF_M.0 * PT_PER_M / hi).max(SWING_PT.0), (LEAF_M.1 * PT_PER_M / lo).min(SWING_PT.1));
		let at = if lo == hi { format!("scale 1:{lo:.0}") } else { format!("scales 1:{lo:.0} to 1:{hi:.0}") };
		(r, format!("; that is {}–{} m at the printed {at}", length_in(r.0 * hi / PT_PER_M, "m"), length_in(r.1 * lo / PT_PER_M, "m")))
	});
	// Everything a door can be anywhere in the scope; each swing is then held
	// to the scale it is drawn at.
	let ranges: Vec<(f64, f64)> = page_scale.iter().chain(&details).map(|s| radii(s.0)).chain(unscaled.iter().map(|u| u.0)).collect();
	let r_range = ranges.iter().fold((f64::MAX, f64::MIN), |(a, b), r| (a.min(r.0), b.max(r.1)));
	if r_range.0 > r_range.1 {
		return Err(format!("at this scale a door swing is under {:.0} pt on paper, too small to read", SWING_PT.0));
	}
	let mut searched = Vec::new();
	if page_scale.is_some() || !details.is_empty() {
		// The widths looked for at every scale in the scope.
		let (lo, hi) = page_scale.iter().chain(&details).map(|s| (radii(s.0).0 / s.0, radii(s.0).1 / s.0)).fold((0f64, f64::MAX), |(a, b), r| (a.max(r.0), b.min(r.1)));
		let unit = page_scale.iter().chain(&details).map(|s| s.1.as_str()).next().unwrap_or("m");
		searched.push(if lo <= hi { format!("door leaves {}–{} {unit} wide", length_in(lo, unit), length_in(hi, unit)) } else { format!("door leaves within {}–{} {unit} wide, as far as each detail's scale shows them", length_in(LEAF_M.0, unit), length_in(LEAF_M.1, unit)) });
	}
	if let Some((r, from)) = &unscaled {
		searched.push(format!("door leaves drawn {:.0}–{:.0} pt wide on paper (no scale is set there{from})", r.0, r.1));
	}
	let searched = searched.join(", and ");
	// Take line work a door's width around the scope so edge doors come whole.
	let pad = r_range.1 * 1.2;
	let (x0, y0, x1, y1) = (scope.x * w - pad, scope.y * h - pad, (scope.x + scope.w) * w + pad, (scope.y + scope.h) * h + pad);
	let inside = |p: (f64, f64)| p.0 >= x0 && p.0 <= x1 && p.1 >= y0 && p.1 <= y1;
	let segs: Vec<doors::Seg> = idx.segments.iter().map(|s| ((s.a.x * w, s.a.y * h), (s.b.x * w, s.b.y * h))).filter(|s| inside(s.0) || inside(s.1)).collect();
	if segs.iter().filter(|s| (s.0 .0 - s.1 .0).hypot(s.0 .1 - s.1 .1) >= 2.0).count() < 50 {
		return Err("there is too little line work here to read swings from (a scan?)".into());
	}
	let cancel = ctx.cancel.clone();
	let (mut swings, whole) = doors::find_swings_until(&segs, r_range, &|| cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)));
	if !whole {
		return Err("the line work here is too dense to read swings from".into());
	}
	{
		let doc = ctx.doc.lock();
		swings.retain(|s| {
			let (lo, hi) = doc.data.scale_at(page, Point { x: s.hinge.0 / w, y: s.hinge.1 / h }).and_then(&pt_per_m).map(&radii).or(unscaled.as_ref().map(|u| u.0)).unwrap_or(r_range);
			s.radius >= lo && s.radius <= hi
		});
	}
	let found: Vec<doors::Door> = doors::doors(&swings)
		.into_iter()
		.map(|mut d| {
			d.bbox = (d.bbox.0 / w, d.bbox.1 / h, d.bbox.2 / w, d.bbox.3 / h);
			d
		})
		.filter(|d| {
			let (cx, cy) = ((d.bbox.0 + d.bbox.2) / 2.0, (d.bbox.1 + d.bbox.3) / 2.0);
			cx >= scope.x && cx <= scope.x + scope.w && cy >= scope.y && cy <= scope.y + scope.h
		})
		.collect();
	if found.is_empty() {
		return Err(format!("no swing (quarter arc + leaf) was found in the line work for {searched}"));
	}
	Ok(DoorRead { doors: found, searched })
}

pub fn detect(ctx: &mut ToolCtx, a: DetectArgs) -> Result<ToolOutput, String> {
	let (page, scope) = scope_of(ctx, a.page, a.region.as_ref(), a.view.as_ref(), a.bbox.as_ref())?;
	// Targets: one category with a hint/legend, or several described ones.
	let mut targets: Vec<(String, String)> = Vec::new();
	if let Some(ts) = &a.targets {
		if ts.len() > 8 {
			return Err("at most 8 targets per sweep".into());
		}
		for t in ts {
			targets.push((t.category.clone(), t.hint.clone()));
		}
	}
	if let Some(c) = &a.category {
		targets.push((c.clone(), a.symbol_hint.clone().unwrap_or_default()));
	}
	if targets.is_empty() {
		return Err("give category (+ symbol_hint or legend) or targets".into());
	}
	// The items that exist already. New ones are made once the sweep can run,
	// so a call that fails leaves no empty item behind.
	let known: Vec<Option<String>> = targets.iter().map(|t| resolve_category(ctx, &t.0, CategoryKind::Count, false, None).ok()).collect();
	// Legend crop: explicit box, else the category's stored legend region.
	let legend_region = match (&a.legend_view, &a.legend_box) {
		(Some(v), Some(b)) => {
			let view = ctx.view(v)?;
			let (x, y, w, h) = view_box_to_page(&view, b)?;
			Some((view.page, FracRect { x, y, w, h }))
		}
		_ if targets.len() == 1 => known[0].as_ref().and_then(|id| ctx.doc.lock().data.category(id).and_then(|c| c.legend_region)).map(|r| (r.page, FracRect { x: r.x, y: r.y, w: r.w, h: r.h })),
		_ => None,
	};
	if legend_region.is_none() && targets.iter().any(|t| t.1.trim().is_empty()) {
		return Err("describe the symbol (symbol_hint) or point at its legend sample (legend_view + legend_box)".into());
	}
	if legend_region.is_some() && targets.len() > 1 {
		return Err("a legend sample works for one target; run multi-target sweeps with text hints".into());
	}
	// Which targets are swing doors, by the item's own name.
	let kinds: Vec<Option<DoorKind>> = targets.iter().zip(&known).map(|(t, id)| swing_door(&id.as_ref().and_then(|id| ctx.doc.lock().data.category(id).map(|c| c.name.clone())).unwrap_or_else(|| t.0.clone()))).collect();
	// Anything else needs the model whatever the line work says.
	if kinds.iter().any(Option::is_none) {
		ctx.vision()?;
	}
	ctx.emit(AgentEvent::Viewport { page, region: (scope.x, scope.y, scope.w, scope.h), label: format!("Sweeping for {}", targets.iter().map(|t| t.0.as_str()).collect::<Vec<_>>().join(", ")), drawing: None });
	// Swing doors on a vector sheet: read the arcs and leaves from the line
	// work. A vision model boxes wall corners, stair nosings, tags and light
	// fixtures as swings, misses some and places boxes loosely; the geometry
	// does none of that. Where the line work cannot answer (a scan, hidden
	// layers, no swing found, door items it cannot tell apart) the doors
	// still go to the model, and `doors_note` says why.
	let mut geo: Vec<Option<Vec<doors::Door>>> = vec![None; targets.len()];
	let (mut doors_note, mut searched) = (None, String::new());
	// Swings found that no target asked for (one leaf, when only pairs are wanted).
	let mut left_out = 0;
	if kinds.iter().any(Option::is_some) {
		let read = door_swings(ctx, page, scope, a.hidden_layers.as_deref());
		if is_cancelled_now(ctx) {
			return Err("cancelled".into());
		}
		match read.map(|r| (share_doors(&kinds, &r.doors), r)) {
			Ok((Some(shares), r)) => {
				left_out = r.doors.len() - shares.iter().flatten().map(Vec::len).sum::<usize>();
				for (g, share) in geo.iter_mut().zip(shares) {
					*g = share.map(|s| s.into_iter().map(|d| r.doors[d].clone()).collect());
				}
				searched = r.searched;
			}
			Ok((None, r)) => {
				let names: Vec<String> = targets.iter().zip(&kinds).filter(|(_, k)| k.is_some()).map(|(t, _)| format!("\"{}\"", t.0)).collect();
				doors_note = Some(format!("the line work shows {} swing door(s) but cannot tell {} apart", r.doors.len(), names.join(" from ")));
			}
			Err(why) => doors_note = Some(why),
		}
	}
	// What the model still has to find (index into `targets`).
	let by_model: Vec<usize> = (0..targets.len()).filter(|i| geo[*i].is_none()).collect();
	let provider = match by_model.is_empty() {
		true => None,
		false => Some(ctx.vision().map_err(|e| match &doors_note {
			Some(why) => format!("{e} (the doors could not be read from the line work: {why})"),
			None => e,
		})?),
	};
	let mut dets: Vec<Det> = Vec::new();
	for (i, g) in geo.iter().enumerate() {
		for d in g.iter().flatten() {
			let note = (d.leaves == 2).then(|| "pair of doors (two leaves)".to_string());
			dets.push(Det { target: i, b: (d.bbox.0, d.bbox.1, d.bbox.2 - d.bbox.0, d.bbox.3 - d.bbox.1), edge: false, note, exact: true });
		}
	}
	let (mut raw, mut failed, mut n_tiles) = (0usize, 0usize, 0usize);
	let mut first_error = None;
	if let Some(p) = provider {
		let model_targets: Vec<(String, String)> = by_model.iter().map(|&i| targets[i].clone()).collect();
		let swept = sweep_tiles(ctx, &p, page, scope, &model_targets, legend_region, a.hidden_layers.as_deref())?;
		n_tiles = swept.tiles;
		raw = swept.raw;
		failed = swept.failed;
		first_error = swept.first_error;
		dets.extend(swept.dets.into_iter().map(|mut d| {
			d.target = by_model[d.target];
			d
		}));
	}
	if is_cancelled_now(ctx) {
		return Err("cancelled".into());
	}
	// The sweep ran: now the items it fills are made.
	let mut cat_ids = Vec::new();
	for (name, hint) in &targets {
		cat_ids.push(resolve_category(ctx, name, CategoryKind::Count, true, Some(hint.as_str()).filter(|h| !h.is_empty()))?);
	}
	if legend_region.is_some() {
		let id = cat_ids[0].clone();
		let lr = legend_region.map(|(pg, r)| Region { page: pg, x: r.x, y: r.y, w: r.w, h: r.h });
		ctx.doc.lock().edit("AI: legend", |d| {
			if let Some(c) = d.categories.iter_mut().find(|c| c.id == id) {
				c.legend_region = lr;
			}
		});
	}
	// Cross-tile dedup: tiles overlap by 200 px; keep interior boxes over edge-cut ones.
	// Swings read from the line work are one per door already, and two doors
	// whose swings overlap are still two doors.
	dets.sort_by_key(|d| d.edge);
	let mut kept: Vec<Det> = Vec::new();
	for d in dets {
		let dup = !d.exact
			&& kept.iter().any(|k| {
				k.target == d.target && (iou(k.b, d.b) > 0.3 || ((k.b.0 + k.b.2 / 2.0) - (d.b.0 + d.b.2 / 2.0)).hypot((k.b.1 + k.b.3 / 2.0) - (d.b.1 + d.b.3 / 2.0)) < 0.004)
			});
		if !dup {
			kept.push(d);
		}
	}
	let mut added: Vec<Vec<String>> = vec![Vec::new(); targets.len()];
	let mut skipped = 0;
	{
		let mut doc = ctx.doc.lock();
		let existing = doc.data.marks.clone();
		let mut fresh = Vec::new();
		for d in &kept {
			let cat = &cat_ids[d.target];
			if is_duplicate(&existing, page, cat, d.b) {
				skipped += 1;
				continue;
			}
			let id = new_id("m");
			added[d.target].push(id.clone());
			fresh.push(Mark {
				id,
				category_id: Some(cat.clone()),
				page,
				x: d.b.0,
				y: d.b.1,
				w: d.b.2,
				h: d.b.3,
				source: Source::Ai,
				status: MarkStatus::Pending,
				tile: None,
				note: d.note.clone(),
				fields: None,
				meta: ai_meta(),
			});
		}
		if !fresh.is_empty() {
			doc.edit(&format!("AI: detect {} mark(s)", fresh.len()), |dd| dd.marks.extend(fresh));
		}
	}
	ctx.emit(AgentEvent::DocChanged);
	let mut text = if n_tiles > 0 { format!("Swept {n_tiles} tile(s) on page {page}") } else { format!("Read the line work on page {page}") };
	if failed > 0 {
		text.push_str(&format!(" ({failed} failed: {})", first_error.unwrap_or_default()));
	}
	if n_tiles > 0 {
		text.push_str(&format!(". {raw} raw find(s)"));
	}
	text.push_str(&format!(" → {} after dedup", kept.len()));
	if skipped > 0 {
		text.push_str(&format!(", {skipped} already marked"));
	}
	text.push_str(".\n");
	for (i, (name, _)) in targets.iter().enumerate() {
		let how = match (&geo[i], kinds[i]) {
			(Some(g), Some(DoorKind::Single)) => format!(" — {} one-leaf swing door(s) read from the drawing's own arcs + leaves", g.len()),
			(Some(g), Some(DoorKind::Double)) => format!(" — {} pair(s) of swing doors read from the drawing's own arcs + leaves", g.len()),
			(Some(g), _) => format!(" — {} swing door(s) read from the drawing's own arcs + leaves", g.len()),
			(None, _) => String::new(),
		};
		text.push_str(&format!("  {name}: +{} pending mark(s){how}\n", added[i].len()));
	}
	if geo.iter().any(Option::is_some) {
		text.push_str(&format!("Doors: the line work was searched for swings (quarter arc + leaf) of {searched}. NOT looked for: swings outside that range (a detail at another scale), sliding, pocket and overhead doors, cased openings and any door drawn without a swing — check for those yourself. Wall corners, stairs, tags and fixtures are not counted.\n"));
		if left_out > 0 {
			text.push_str(&format!("{left_out} more swing door(s) in the line work have a different number of leaves than was asked for and were not marked.\n"));
		}
	}
	if let Some(why) = &doors_note {
		text.push_str(&format!("The doors were left to the model's sweep, not read from the line work: {why}.\n"));
	}
	text.push_str("A count you have not looked at is not a count: check the render below, zoom into dense areas, add what was missed and delete false finds (by location).");
	let mut out = ToolOutput::text(text);
	let filter: std::collections::HashSet<String> = cat_ids.iter().cloned().collect();
	let burn = takeoff_pdf::burn::BurnOptions { categories: Some(filter), ..Default::default() };
	if let Ok((img, _)) = render_view(ctx, RenderSpec { page, region: scope, burn, preferred_max: 2000, hidden_override: None }) {
		out.images.push(img);
	}
	Ok(out)
}

struct Swept {
	dets: Vec<Det>,
	tiles: usize,
	raw: usize,
	failed: usize,
	first_error: Option<String>,
}

/// The vision sweep: tiles of the scope to the model, boxes back (targets
/// indexed into `targets`).
fn sweep_tiles(ctx: &mut ToolCtx, p: &ProviderConfig, page: u32, scope: FracRect, targets: &[(String, String)], legend_region: Option<(u32, FracRect)>, hidden_layers: Option<&[String]>) -> Result<Swept, String> {
	ctx.sync_layers(hidden_layers)?;
	let legend_png = match legend_region {
		Some((lp, r)) => {
			let pad_w = r.w * 0.15;
			let pad_h = r.h * 0.15;
			let rr = FracRect { x: r.x - pad_w, y: r.y - pad_h, w: r.w + 2.0 * pad_w, h: r.h + 2.0 * pad_h };
			let img = ctx.drawing.render(lp, DETECT_DPI, rr, Some(600)).map_err(|e| e.to_string())?.image;
			Some(png(&img))
		}
		None => None,
	};
	let tiles = tiles(ctx, page, scope, DETECT_DPI, TILE_PX, TILE_STRIDE, MAX_TILES)?;
	if hidden_layers.is_some() {
		ctx.sync_layers(None)?;
	}
	let dialect = ctx.vision_dialect();
	let multi = targets.len() > 1;
	let prompt_for = |seen: (u32, u32)| -> String {
		let spec = format!(
			"Respond with ONLY a JSON array where each entry is a location plus a \"label\": \"<short note>\". {}",
			dialect.box_request(seen.0, seen.1)
		);
		if legend_png.is_some() {
			let hint = if targets[0].1.is_empty() { String::new() } else { format!(" ({})", targets[0].1) };
			format!("Image 1 shows a construction drawing symbol{hint}. Image 2 is a section of a construction drawing. Find EVERY instance of the image-1 symbol in image 2. {spec} Only report clear matches of this exact symbol. {EMPTY_RULE}")
		} else if multi {
			let list: Vec<String> = targets.iter().enumerate().map(|(i, t)| format!("{}. \"{}\": {}", i + 1, t.0, t.1)).collect();
			format!(
				"The image is a section of a construction drawing. Find EVERY instance of ANY of these items:\n{}\n{spec} Each entry's \"label\" MUST begin with the exact key of the item it is (e.g. \"{}\"), optionally followed by a short note. Only report clear matches. {EMPTY_RULE}",
				list.join("\n"),
				targets[0].0
			)
		} else {
			format!("The image is a section of a construction drawing. Find EVERY instance of this symbol/item: {}. {spec} Only report clear matches of the described symbol. {EMPTY_RULE}", targets[0].1)
		}
	};
	let cancel = ctx.cancel.clone();
	let is_cancelled = move || cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed));
	let replies = parallel(&tiles, concurrency(p), &is_cancelled, |t| {
		let prompt = prompt_for(t.seen);
		let mut imgs: Vec<&[u8]> = Vec::new();
		if let Some(l) = &legend_png {
			imgs.push(l);
		}
		imgs.push(&t.png);
		ask(p, &prompt, &imgs)
	});
	let mut dets: Vec<Det> = Vec::new();
	let (mut raw, mut failed) = (0usize, 0usize);
	let mut first_error = None;
	for (t, r) in tiles.iter().zip(replies) {
		let text = match r {
			Some(Ok(t)) => t,
			Some(Err(e)) => {
				failed += 1;
				first_error.get_or_insert(e);
				continue;
			}
			None => continue,
		};
		for bx in dialect.parse_boxes(&text) {
			if !dialect.box_in_bounds(bx.clone(), t.seen.0 as f64, t.seen.1 as f64) {
				continue;
			}
			raw += 1;
			let f = dialect.box_to_fractions(bx.clone(), t.seen.0 as f64, t.seen.1 as f64);
			if f.2 <= 0.0 || f.3 <= 0.0 || f.2 * f.3 > 0.35 {
				continue; // a "symbol" spanning most of the tile is a hallucination
			}
			let target = if multi {
				let l = bx.label.clone().unwrap_or_default().to_lowercase();
				match targets.iter().position(|tg| l.starts_with(&tg.0.to_lowercase())).or_else(|| targets.iter().position(|tg| l.contains(&tg.0.to_lowercase()))) {
					Some(i) => i,
					None => continue,
				}
			} else {
				0
			};
			let m = 0.004;
			let edge = f.0 <= m || f.1 <= m || f.0 + f.2 >= 1.0 - m || f.1 + f.3 >= 1.0 - m;
			let b = takeoff_core::coords::region_to_page((t.region.x, t.region.y, t.region.w, t.region.h), f);
			let note = bx.label.filter(|l| {
				let l = l.to_lowercase();
				["?", "maybe", "possibl", "unclear", "partial", "uncertain"].iter().any(|k| l.contains(k))
			});
			dets.push(Det { target, b, edge, note, exact: false });
		}
	}
	Ok(Swept { dets, tiles: tiles.len(), raw, failed, first_error })
}

fn is_cancelled_now(ctx: &ToolCtx) -> bool {
	ctx.cancelled()
}

// ── calibrate ──────────────────────────────────────────────────────────────

/// A printed dimension, parsed.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedDimension {
	pub value: f64,
	pub unit: String,
	pub unit_known: bool,
}

fn round4(v: f64) -> f64 {
	(v * 10_000.0).round() / 10_000.0
}

/// "22'-6\"", "22' 6 1/2\"", "6\"", "3600 mm", "3.6m", or a bare number (unit guessed).
pub fn parse_dimension_text(raw: &str) -> Option<ParsedDimension> {
	let t: String = raw
		.replace(['‘', '’', '′'], "'")
		.replace(['“', '”', '″'], "\"")
		.replace("''", "\"")
		.trim()
		.to_string();
	let num_at = |s: &str| -> Option<(f64, usize)> {
		let end = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
		if end == 0 {
			return None;
		}
		s[..end].parse().ok().map(|v| (v, end))
	};
	// Feet with optional inches + fraction.
	if let Some(q) = t.find('\'') {
		let before = t[..q].trim_end();
		// Counted in bytes from the end: the char before the digits may be multibyte (Ø, ×).
		let start = before.len() - before.bytes().rev().take_while(|b| b.is_ascii_digit() || *b == b'.').count();
		let (mut value, _) = num_at(&before[start..])?;
		let rest = t[q + 1..].trim_start().trim_start_matches('-').trim_start();
		// inches: "6", "6 1/2", or "1/2" before a "
		if let Some(dq) = rest.find('"') {
			let inch_part = rest[..dq].trim();
			let mut inches = 0.0;
			let mut parts = inch_part.split_whitespace();
			if let Some(first) = parts.next() {
				if let Some((n, d)) = first.split_once('/') {
					inches += n.trim().parse::<f64>().ok()? / d.trim().parse::<f64>().ok()?;
				} else {
					inches += first.parse::<f64>().ok()?;
					if let Some(frac) = parts.next() {
						if let Some((n, d)) = frac.split_once('/') {
							inches += n.parse::<f64>().ok()? / d.parse::<f64>().ok()?;
						}
					}
				}
			}
			value += inches / 12.0;
		}
		return (value > 0.0).then(|| ParsedDimension { value: round4(value), unit: "ft".into(), unit_known: true });
	}
	if let Some(dq) = t.find('"') {
		let s = t[..dq].trim();
		let mut parts = s.split_whitespace().rev();
		let last = parts.next()?;
		let mut value = 0.0;
		if let Some((n, d)) = last.split_once('/') {
			value += n.parse::<f64>().ok()? / d.parse::<f64>().ok()?;
			if let Some(w) = parts.next() {
				value += w.parse::<f64>().unwrap_or(0.0);
			}
		} else {
			value = last.parse().ok()?;
		}
		return (value > 0.0).then(|| ParsedDimension { value: round4(value), unit: "in".into(), unit_known: true });
	}
	let lower = t.to_lowercase();
	for unit in ["mm", "cm", "m"] {
		if let Some(pos) = lower.find(unit) {
			let before = lower[..pos].trim_end();
			let start = before.len() - before.bytes().rev().take_while(|b| b.is_ascii_digit() || *b == b'.' || *b == b',').count();
			let after_ok = lower[pos + unit.len()..].chars().next().is_none_or(|c| !c.is_alphabetic());
			if start < before.len() && after_ok {
				let v: f64 = before[start..].replace(',', ".").parse().ok()?;
				return (v > 0.0).then(|| ParsedDimension { value: round4(v), unit: unit.into(), unit_known: true });
			}
		}
	}
	// Several numbers in one run ("1500 1300", "979 164 865") are separate
	// dimensions the PDF merged into one text run, not one long dimension.
	if t.split_whitespace().filter(|w| w.chars().any(|c| c.is_ascii_digit())).count() > 1 {
		return None;
	}
	// Bare number (allow two non-digit chars around, like the platform).
	let digits: String = t.chars().filter(|c| c.is_ascii_digit() || *c == '.' || *c == ',').collect();
	let others = t.chars().filter(|c| !(c.is_ascii_digit() || *c == '.' || *c == ',')).count();
	if !digits.is_empty() && others <= 4 && t.len() <= 12 {
		let v: f64 = digits.replace(',', ".").parse().ok()?;
		if v <= 0.0 {
			return None;
		}
		return Some(ParsedDimension { value: round4(v), unit: if v >= 1000.0 { "mm".into() } else { "ft".into() }, unit_known: false });
	}
	None
}

/// Text that is nothing but a dimension (22'-6", 6015, 3.6 m, 4 1/2"),
/// not a callout that contains one ("20' AB @ 305 o/c", "SHEET 3").
pub fn is_pure_dimension(text: &str) -> bool {
	let t = text.trim();
	if t.is_empty() || t.len() > 16 || !t.chars().any(|c| c.is_ascii_digit()) {
		return false;
	}
	let lower = t.to_lowercase();
	let stripped = lower.trim_end_matches("mm").trim_end_matches("cm").trim_end_matches('m').trim();
	stripped.chars().all(|c| c.is_ascii_digit() || " '\"-/.,’”′″".contains(c))
}

fn comparable(d: &ParsedDimension) -> Option<(u8, f64)> {
	if !d.unit_known {
		return Some((2, d.value));
	}
	match d.unit.as_str() {
		"ft" => Some((0, d.value)),
		"in" => Some((0, d.value / 12.0)),
		"m" => Some((1, d.value)),
		"cm" => Some((1, d.value / 100.0)),
		"mm" => Some((1, d.value / 1000.0)),
		_ => None,
	}
}

// ── calibrate stage A: which printed dimensions to try ─────────────────────

/// Candidates stage B reads; the vote picks the scale most of them agree on.
const STAGE_A_PICKS: usize = 8;
/// Words that make a nearby number a level / elevation, not a dimension.
const ELEVATION_WORDS: [&str; 17] =
	["level", "lvl", "rl", "ffl", "fl", "sfl", "ssl", "el", "elev", "elevation", "tos", "tow", "tof", "bos", "usb", "datum", "geodetic"];

/// Real length per paper length of a printed scale callout: "1 : 50" → 50,
/// "SCALE: 1/4\" = 1'-0\"" → 48, "1\" = 20'" → 240.
pub fn parse_scale_callout(text: &str) -> Option<f64> {
	let t = text.replace(['‘', '’', '′'], "'").replace(['“', '”', '″'], "\"");
	if let Some((l, r)) = t.split_once('=') {
		let inches = |s: &str| {
			let d = parse_dimension_text(s.trim())?;
			match (d.unit_known, d.unit.as_str()) {
				(true, "in") => Some(d.value),
				(true, "ft") => Some(d.value * 12.0),
				_ => None,
			}
		};
		let (paper, real) = (inches(l)?, inches(r)?);
		return (paper > 0.0 && real > paper).then(|| real / paper);
	}
	let colon = t.find(':')?;
	let left = t[..colon].trim_end();
	// "1" standing alone before the colon (not "11:30", not "A1:").
	if !left.ends_with('1') || left[..left.len() - 1].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric() || c == '.') {
		return None;
	}
	let right = t[colon + 1..].trim_start();
	let digits: String = right.chars().take_while(|c| c.is_ascii_digit()).collect();
	let n: f64 = digits.parse().ok()?;
	let after_ok = right[digits.len()..].chars().next().is_none_or(|c| !c.is_ascii_alphanumeric() && c != ':');
	(n >= 2.0 && after_ok).then_some(n)
}

/// Value in millimetres (unit-less numbers as their guessed unit).
fn in_mm(d: &ParsedDimension) -> Option<f64> {
	let f = match d.unit.as_str() {
		"mm" => 1.0,
		"cm" => 10.0,
		"m" => 1000.0,
		"in" => 25.4,
		"ft" => 304.8,
		_ => return None,
	};
	Some(d.value * f)
}

/// Gap between two boxes (x, y, w, h), in the boxes' units (0 when they overlap).
fn box_gap(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> f64 {
	let dx = (b.0 - (a.0 + a.2)).max(a.0 - (b.0 + b.2)).max(0.0);
	let dy = (b.1 - (a.1 + a.3)).max(a.1 - (b.1 + b.3)).max(0.0);
	dx.hypot(dy)
}

/// A level or elevation, not a dimension: over 100 m (no building dimension
/// is; "237800" on a section is the level's height), or a level word
/// ("Level 2", RL, FFL, EL, T.O.S.) printed right beside it.
/// `cand`: the candidate's box; `runs`: every text run; boxes in paper points.
pub fn looks_like_elevation(d: &ParsedDimension, cand: (f64, f64, f64, f64), runs: &[(String, (f64, f64, f64, f64))]) -> bool {
	if in_mm(d).is_some_and(|mm| mm > 100_000.0) {
		return true;
	}
	let near = cand.3.max(cand.2.min(cand.3 * 4.0)) * 2.5;
	runs.iter().any(|(text, rect)| {
		*rect != cand
			&& box_gap(cand, *rect) <= near
			&& {
				let t = text.to_lowercase();
				// "Level 2", "EL.+12.5" and dotted "T.O.S." alike.
				t.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| ELEVATION_WORDS.contains(&w))
					|| t.split_whitespace().any(|w| ELEVATION_WORDS.contains(&w.replace('.', "").as_str()))
			}
	})
}

/// Vector evidence that a text labels a dimension, 0–3: 1 for a dimension
/// line parallel to the text, right beside it and longer than it (pieces
/// broken around the text count together), plus 1 for each side of the text
/// where a crossing line (extension line or tick) cuts that line.
/// `rect` and `segs` in paper points.
pub fn dimension_evidence(rect: (f64, f64, f64, f64), segs: &[((f64, f64), (f64, f64))]) -> u8 {
	dimension_line(rect, segs).map_or(0, |l| l.2)
}

/// The dimension line beside a text, as [`dimension_evidence`] finds it:
/// its two ends (paper points) and the evidence score (1–3). With a score
/// of 3 both ends meet a crossing line, so the ends are the measured span.
pub fn dimension_line(rect: (f64, f64, f64, f64), segs: &[((f64, f64), (f64, f64))]) -> Option<((f64, f64), (f64, f64), u8)> {
	let horizontal = rect.2 >= rect.3;
	// Along / across the text's reading direction.
	let (len, thick) = if horizontal { (rect.2, rect.3) } else { (rect.3, rect.2) };
	let (ca, cx) = if horizontal { (rect.0 + rect.2 / 2.0, rect.1 + rect.3 / 2.0) } else { (rect.1 + rect.3 / 2.0, rect.0 + rect.2 / 2.0) };
	let split = |p: (f64, f64)| if horizontal { (p.0, p.1) } else { (p.1, p.0) };
	let band = thick * 1.6 + 3.0;
	// Parallel segments near the text, grouped by their offset across it.
	let mut groups: Vec<(f64, f64, f64)> = Vec::new(); // (offset, from, to)
	for (a, b) in segs {
		let ((a0, a1), (b0, b1)) = (split(*a), split(*b));
		let (da, dx) = (b0 - a0, b1 - a1);
		if da.abs() < 1e-9 || dx.abs() > da.abs() * 0.09 {
			continue; // not parallel (more than ~5°)
		}
		let off = (a1 + b1) / 2.0;
		if (off - cx).abs() > band {
			continue;
		}
		let (lo, hi) = (a0.min(b0), a0.max(b0));
		if hi < ca - len * 40.0 || lo > ca + len * 40.0 {
			continue;
		}
		match groups.iter_mut().find(|g| (g.0 - off).abs() <= 1.0 && lo <= g.2 + len * 1.5 && hi >= g.1 - len * 1.5) {
			Some(g) => {
				g.1 = g.1.min(lo);
				g.2 = g.2.max(hi);
			}
			None => groups.push((off, lo, hi)),
		}
	}
	let line = groups.iter().filter(|g| g.1 <= ca && g.2 >= ca && g.2 - g.1 >= len * 1.2).min_by(|x, y| (x.0 - cx).abs().total_cmp(&(y.0 - cx).abs()))?;
	let (off, from, to) = *line;
	let tol = 2.5;
	// Where crossing lines (extension lines, ticks; steeper than ~40° to the
	// dimension line) cut it. In a chain of dimensions the span of this text
	// runs between the nearest cut on each side of it.
	let cuts: Vec<f64> = segs
		.iter()
		.filter_map(|(a, b)| {
			let ((a0, a1), (b0, b1)) = (split(*a), split(*b));
			let (da, dx) = ((b0 - a0).abs(), (b1 - a1).abs());
			if dx < 1e-9 || da > dx * 1.2 {
				return None;
			}
			let (lo, hi) = (a1.min(b1), a1.max(b1));
			if lo > off + tol || hi < off - tol {
				return None;
			}
			let t = ((off - a1) / (b1 - a1)).clamp(0.0, 1.0);
			let at = a0 + (b0 - a0) * t;
			(at >= from - tol && at <= to + tol).then_some(at)
		})
		.collect();
	let inner = len * 0.5;
	let left = cuts.iter().copied().filter(|a| *a < ca - inner).max_by(f64::total_cmp);
	let right = cuts.iter().copied().filter(|a| *a > ca + inner).min_by(f64::total_cmp);
	let unsplit = |along: f64| if horizontal { (along, off) } else { (off, along) };
	Some((unsplit(left.unwrap_or(from)), unsplit(right.unwrap_or(to)), 1 + left.is_some() as u8 + right.is_some() as u8))
}

/// Dimensions measured from the drawing's own lines: every candidate (levels
/// out) whose dimension line has a crossing line on both sides of its text.
/// Exact where it applies, and free; the vote sorts out misreads.
fn vector_resolved(cands: &[DimCandidate], runs: &[(String, (f64, f64, f64, f64))], segs: &[((f64, f64), (f64, f64))], w_pt: f64, h_pt: f64) -> Vec<Resolved> {
	let runs_pt: Vec<(String, (f64, f64, f64, f64))> = runs.iter().map(|(t, r)| (t.clone(), (r.0 * w_pt, r.1 * h_pt, r.2 * w_pt, r.3 * h_pt))).collect();
	cands
		.iter()
		.filter_map(|c| {
			let b = ((c.cx - c.w / 2.0) * w_pt, (c.cy - c.h / 2.0) * h_pt, c.w * w_pt, c.h * h_pt);
			if looks_like_elevation(&c.parsed, b, &runs_pt) {
				return None;
			}
			let (a, z, 3) = dimension_line(b, segs)? else { return None };
			let (p1, p2) = (Point { x: a.0 / w_pt, y: a.1 / h_pt }, Point { x: z.0 / w_pt, y: z.1 / h_pt });
			let span_pt = point_distance_px(p1, p2, w_pt, h_pt);
			(span_pt >= 12.0).then(|| Resolved { c: DimCandidate { text: c.text.clone(), parsed: c.parsed.clone(), cx: c.cx, cy: c.cy, w: c.w, h: c.h }, p1, p2, span_pt })
		})
		.collect()
}

/// Ratio of real length to paper length a resolved dimension implies.
fn implied_ratio(r: &Resolved) -> Option<f64> {
	in_mm(&r.c.parsed).map(|mm| mm / (r.span_pt * 25.4 / 72.0))
}

/// The dimension most others agree with (units per paper point, within 3%).
/// The sheet's printed scale counts as one more witness; ties go to the
/// longest span (most precise). Returns (index, how many agree incl. itself).
fn vote(resolved: &[Resolved], printed: Option<f64>) -> Option<(usize, usize)> {
	let upp = |r: &Resolved| comparable(&r.c.parsed).map(|(fam, v)| (fam, v / r.span_pt));
	let mut best: Option<(usize, usize, usize)> = None; // (index, votes, agree)
	for (i, r) in resolved.iter().enumerate() {
		let Some((fam, u)) = upp(r) else { continue };
		let agree = resolved.iter().filter(|o| upp(o).is_some_and(|(f2, u2)| f2 == fam && ((u2 - u) / u).abs() <= 0.03)).count();
		let witness = printed.zip(implied_ratio(r)).is_some_and(|(k, got)| (got / k - 1.0).abs() <= 0.03) as usize;
		let votes = agree + witness;
		let better = match best {
			None => true,
			Some((b, bv, _)) => votes > bv || (votes == bv && r.span_pt > resolved[b].span_pt),
		};
		if better {
			best = Some((i, votes, agree));
		}
	}
	let (i, _, agree) = best?;
	// Within the agreeing group, the longest span near its median (a 3% band
	// lets one edge member be 3% off; the median is the group's best guess).
	let (fam, u) = upp(&resolved[i])?;
	let mut group: Vec<(usize, f64)> =
		resolved.iter().enumerate().filter_map(|(j, o)| upp(o).filter(|(f2, u2)| *f2 == fam && ((u2 - u) / u).abs() <= 0.03).map(|x| (j, x.1))).collect();
	group.sort_by(|a, b| a.1.total_cmp(&b.1));
	let median = group[group.len() / 2].1;
	let pick = group
		.iter()
		.filter(|(_, v)| ((v - median) / median).abs() <= 0.01)
		.max_by(|a, b| resolved[a.0].span_pt.total_cmp(&resolved[b.0].span_pt))
		.map_or(i, |g| g.0);
	Some((pick, agree))
}

/// Do the dimensions measured from the line work settle the scale on their
/// own? Yes when the largest agreeing group is at least 3 strong and twice
/// any group that disagrees with it (a small sheet: 2 that agree and none
/// against, or 2 that agree with the printed scale).
fn lines_settle_it(measured: &[Resolved], printed: Option<f64>) -> bool {
	let Some((best, agree)) = vote(measured, printed) else { return false };
	let u = |r: &Resolved| comparable(&r.c.parsed).map(|(f, v)| (f, v / r.span_pt));
	let Some((fam, ub)) = u(&measured[best]) else { return false };
	let agrees = |a: (u8, f64), b: (u8, f64)| a.0 == b.0 && ((a.1 - b.1) / b.1).abs() <= 0.03;
	let others: Vec<&Resolved> = measured.iter().filter(|r| u(r).is_none_or(|x| !agrees(x, (fam, ub)))).collect();
	let rival = others.iter().filter_map(|r| u(r)).map(|x| others.iter().filter(|o| u(o).is_some_and(|y| agrees(y, x))).count()).max().unwrap_or(0);
	let printed_ok = printed.zip(implied_ratio(&measured[best])).is_some_and(|(k, got)| (got / k - 1.0).abs() <= 0.03);
	(agree >= 3 && agree >= rival * 2) || (agree >= 2 && (rival == 0 || printed_ok) && agree > rival)
}

/// Rank stage-A candidates and pick up to `max` spread over the sheet:
/// elevations out; then dimensions in a detail drawn at the sheet's main
/// printed scale first, then the ones with the most vector evidence, then
/// the longest. `runs`: every text run (page fractions); `segs` in points.
fn pick_candidates(cands: Vec<DimCandidate>, runs: &[(String, (f64, f64, f64, f64))], segs: &[((f64, f64), (f64, f64))], w_pt: f64, h_pt: f64, max: usize) -> (Vec<DimCandidate>, Option<f64>) {
	let pt = |r: (f64, f64, f64, f64)| (r.0 * w_pt, r.1 * h_pt, r.2 * w_pt, r.3 * h_pt);
	let runs_pt: Vec<(String, (f64, f64, f64, f64))> = runs.iter().map(|(t, r)| (t.clone(), pt(*r))).collect();
	// Printed scale callouts, and the sheet's most common one.
	let callouts: Vec<(f64, f64, f64)> =
		runs_pt.iter().filter_map(|(t, r)| parse_scale_callout(t).map(|k| (k, r.0 + r.2 / 2.0, r.1 + r.3 / 2.0))).collect();
	let main = {
		let mut best: Option<(f64, usize)> = None;
		for (k, _, _) in &callouts {
			let n = callouts.iter().filter(|c| (c.0 - k).abs() < 1e-6).count();
			if best.is_none_or(|b| n > b.1) {
				best = Some((*k, n));
			}
		}
		best.map(|b| b.0)
	};
	// A dimension belongs to the detail whose scale callout is nearest to it.
	let at_main = |b: (f64, f64, f64, f64)| -> bool {
		let (cx, cy) = (b.0 + b.2 / 2.0, b.1 + b.3 / 2.0);
		let nearest = callouts.iter().min_by(|a, c| (a.1 - cx).hypot(a.2 - cy).total_cmp(&(c.1 - cx).hypot(c.2 - cy)));
		match (nearest, main) {
			(Some(n), Some(m)) => (n.0 - m).abs() < 1e-6,
			_ => true,
		}
	};
	let mut ranked: Vec<(bool, u8, f64, DimCandidate)> = cands
		.into_iter()
		.filter_map(|c| {
			let b = pt((c.cx - c.w / 2.0, c.cy - c.h / 2.0, c.w, c.h));
			if looks_like_elevation(&c.parsed, b, &runs_pt) {
				return None;
			}
			let v = comparable(&c.parsed).map(|x| x.1).unwrap_or(0.0);
			Some((at_main(b), dimension_evidence(b, segs), v, c))
		})
		.collect();
	ranked.sort_by(|x, y| y.0.cmp(&x.0).then(y.1.cmp(&x.1)).then(y.2.total_cmp(&x.2)));
	let mut picked: Vec<DimCandidate> = Vec::new();
	for (_, _, _, c) in ranked {
		if picked.len() >= max {
			break;
		}
		if picked.iter().any(|p| (p.cx - c.cx).hypot(p.cy - c.cy) < 0.05) {
			continue;
		}
		picked.push(c);
	}
	(picked, main)
}

#[derive(Deserialize)]
pub struct CalibrateArgs {
	pub page: Option<u32>,
	/// Replace an existing scale (default false: refuse).
	pub replace: Option<bool>,
	pub hidden_layers: Option<Vec<String>>,
}

struct DimCandidate {
	text: String,
	parsed: ParsedDimension,
	/// Text box centre + size, page fractions.
	cx: f64,
	cy: f64,
	w: f64,
	h: f64,
}

struct Resolved {
	c: DimCandidate,
	p1: Point,
	p2: Point,
	span_pt: f64,
}

pub fn calibrate(ctx: &mut ToolCtx, a: CalibrateArgs) -> Result<ToolOutput, String> {
	let p = ctx.vision()?;
	let page = ctx.page_or_current(a.page)?;
	if ctx.doc.lock().data.scale_for(page).is_some() && !a.replace.unwrap_or(false) {
		return Err(format!("page {page} already has a scale; pass replace: true to recalibrate"));
	}
	ctx.sync_layers(a.hidden_layers.as_deref())?;
	let (w_pt, h_pt) = ctx.doc.lock().page_size_pt(page);
	ctx.emit(AgentEvent::Viewport { page, region: (0.0, 0.0, 1.0, 1.0), label: "Reading dimensions".into(), drawing: None });
	let dialect = ctx.vision_dialect();
	// Stage A: dimension texts. The PDF text layer first (free and exact),
	// then a vision tile sweep when the sheet has no usable text.
	let mut cands: Vec<DimCandidate> = Vec::new();
	let runs: Vec<(String, (f64, f64, f64, f64))> = ctx.drawing.text_runs(page, None, 20_000).map(|rs| rs.into_iter().map(|r| (r.text, r.rect)).collect()).unwrap_or_default();
	for (text, rect) in &runs {
		if !is_pure_dimension(text) || rect.2 <= 0.0 {
			continue;
		}
		if let Some(pd) = parse_dimension_text(text) {
			cands.push(DimCandidate { text: text.clone(), parsed: pd, cx: rect.0 + rect.2 / 2.0, cy: rect.1 + rect.3 / 2.0, w: rect.2, h: rect.3 });
		}
	}
	let known = cands.iter().filter(|c| c.parsed.unit_known).count();
	if known >= 2 {
		cands.retain(|c| c.parsed.unit_known);
	} else {
		// Unit-less numbers: keep plausible dimension values (grid / sheet numbers are small).
		cands.retain(|c| c.parsed.unit_known || c.parsed.value >= 100.0);
	}
	let mut source = "text layer";
	if cands.len() < 2 {
		source = "vision sweep";
		let ts = tiles(ctx, page, FracRect::FULL, 150.0, TILE_PX, TILE_PX, 60)?;
		let prompt = |seen: (u32, u32)| format!(
			"The image is a section of a construction drawing. Find every DIMENSION TEXT in it: a measurement number written on or next to a dimension line or dimensional callout (like 22'-6\" or 3600 or 24 — the number may be unit-less). Respond with ONLY a JSON array, one entry per dimension text, each a location plus \"text\": \"<the text exactly as written>\". {} The box tightly encloses JUST THE TEXT. Skip radius/diameter/angle callouts, elevation tags, sheet/grid/room numbers, and text cut off by the section edge. Many sections contain none — respond with exactly [] for those; never invent entries.",
			dialect.box_request(seen.0, seen.1)
		);
		let cancel = ctx.cancel.clone();
		let replies = parallel(&ts, concurrency(&p), &move || cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)), |t| ask(&p, &prompt(t.seen), &[&t.png]));
		for (t, r) in ts.iter().zip(replies) {
			let Some(Ok(text)) = r else { continue };
			for b in dialect.parse_boxes(&text) {
				let Some(label) = b.label.clone() else { continue };
				if !is_pure_dimension(&label) {
					continue;
				}
				let Some(pd) = parse_dimension_text(&label) else { continue };
				let f = dialect.box_to_fractions(b, t.seen.0 as f64, t.seen.1 as f64);
				let g = takeoff_core::coords::region_to_page((t.region.x, t.region.y, t.region.w, t.region.h), f);
				cands.push(DimCandidate { text: label, parsed: pd, cx: g.0 + g.2 / 2.0, cy: g.1 + g.3 / 2.0, w: g.2, h: g.3 });
			}
			if cands.len() >= 12 {
				break;
			}
		}
	}
	if cands.is_empty() {
		ctx.sync_layers(None)?;
		return Err(format!("No readable dimension annotations found on page {page}. Set the scale by hand: view a dimension, then set_scale with its two arrowhead points and value."));
	}
	// Elevations out; the sheet's main detail scale, vector evidence of a
	// dimension line, then length (precision) decide which ones stage B reads.
	let snap = ctx.snap_index(page).ok();
	let segs_pt: Vec<((f64, f64), (f64, f64))> =
		snap.as_ref().map(|i| i.segments.iter().map(|s| ((s.a.x * w_pt, s.a.y * h_pt), (s.b.x * w_pt, s.b.y * h_pt))).collect()).unwrap_or_default();
	let measured = vector_resolved(&cands, &runs, &segs_pt, w_pt, h_pt);
	let (picked, printed_scale) = pick_candidates(cands, &runs, &segs_pt, w_pt, h_pt, STAGE_A_PICKS);
	// Enough dimensions measured from the line work agree: no need to look.
	let from_lines = lines_settle_it(&measured, printed_scale);
	let mut resolved: Vec<Resolved> = Vec::new();
	let mut refined = 0;
	if from_lines {
		source = "the drawing's dimension lines";
		resolved = measured;
	} else {
		if picked.is_empty() {
			ctx.sync_layers(None)?;
			return Err(format!("Only level/elevation numbers found on page {page}, no dimensions. Set the scale by hand: view a dimension, then set_scale with its two arrowhead points and value."));
		}
		// Stage B: pin each candidate's two endpoints on a zoom window around it;
		// candidates not resolved on the tight window get one wider look.
		let max_edge = safe_max_edge(&p.model, 1400);
		ctx.sync_layers(a.hidden_layers.as_deref())?;
		let prompt_b = |text: &str, seen: (u32, u32)| -> String {
			let scale = if dialect.is_grid() { "on the 0-1000 scale of THIS image".to_string() } else { format!("in absolute pixel coordinates of THIS {}x{}-pixel image (origin top-left, x right, y down)", seen.0, seen.1) };
			format!(
				"Near the center of this construction-drawing crop is a linear dimension whose text reads approximately \"{text}\". A dimension is drawn |<---->| : two thin EXTENSION LINES project out from the structure, and the dimension line runs BETWEEN them, terminated by an arrowhead (or tick slash) AT each extension line; the text sits above or beside the line and its width is NOT the span. Locate the two ENDPOINTS of the span this number measures — the exact points where the arrowheads/ticks touch the two extension lines (for a leader callout, the two feature points it labels). The endpoints are NEVER the ends of the text, and the true span is usually much wider than the text. Respond with ONLY JSON: {{\"p1\": {pair}, \"p2\": {pair}, \"text\": \"<the dimension text exactly as written>\"}} with coordinates {scale}. If both endpoints are NOT fully visible in this image, respond with null.",
				pair = dialect.pair_spec()
			)
		};
		// Width (page fractions) of the window each resolved dimension was read on.
		let mut windows_used: Vec<f64> = Vec::new();
		let mut done = vec![false; picked.len()];
		for mult in [1.0, 2.5] {
			let todo: Vec<usize> = (0..picked.len()).filter(|i| !done[*i]).collect();
			if todo.is_empty() {
				break;
			}
			let mut windows: Vec<(usize, FracRect, Vec<u8>, (u32, u32))> = Vec::new();
			for i in todo {
				let c = &picked[i];
				// Window side in page fractions: wide enough for the whole dimension.
				let side = (c.w.max(c.h * w_pt / h_pt) * 10.0 * mult).clamp(0.06, 0.6);
				let (fw, fh) = (side, (side * w_pt / h_pt).min(1.0));
				let r = FracRect { x: c.cx - fw / 2.0, y: c.cy - fh / 2.0, w: fw, h: fh };
				let rendered = ctx.drawing.render(page, 400.0, r, Some(max_edge)).map_err(|e| e.to_string())?;
				let mut img = rendered.image;
				let seen = image_fit(&p.model, img.width(), img.height());
				if seen != img.dimensions() {
					img = image::imageops::resize(&img, seen.0, seen.1, image::imageops::FilterType::Triangle);
				}
				windows.push((i, rendered.region, png(&img), seen));
			}
			let cancel = ctx.cancel.clone();
			let replies = parallel(&windows, concurrency(&p), &move || cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)), |(i, _, img, seen)| ask(&p, &prompt_b(&picked[*i].text, *seen), &[img]));
			for ((i, region, _, seen), r) in windows.iter().zip(replies) {
				let Some(Ok(text)) = r else { continue };
				let Some(obj) = first_object(&text) else { continue };
				let (Some(a1), Some(a2)) = (obj.get("p1").and_then(|v| dialect.pair_to_point(v)), obj.get("p2").and_then(|v| dialect.pair_to_point(v))) else { continue };
				let to_page = |(x, y): (f64, f64)| {
					let (fx, fy) = dialect.point_to_fractions(x, y, seen.0 as f64, seen.1 as f64);
					Point { x: region.x + fx * region.w, y: region.y + fy * region.h }
				};
				let (p1, p2) = (to_page(a1), to_page(a2));
				let c = &picked[*i];
				let span_pt = point_distance_px(p1, p2, w_pt, h_pt);
				let text_pt = c.w.max(c.h) * w_pt;
				if span_pt < text_pt * 1.1 || span_pt < 12.0 {
					continue; // the model gave the text ends, not the span
				}
				done[*i] = true;
				resolved.push(Resolved { c: DimCandidate { text: c.text.clone(), parsed: c.parsed.clone(), cx: c.cx, cy: c.cy, w: c.w, h: c.h }, p1, p2, span_pt });
				windows_used.push(region.w);
			}
		}
		// Stage C: re-read each endpoint on a close-up, then snap to the line work.
		refined = refine_endpoints(ctx, &p, dialect, page, &mut resolved, &windows_used)?;
		for r in resolved.iter_mut() {
			if let Some(idx) = snap.as_ref().filter(|i| !i.is_empty()) {
				let (pts, _) = takeoff_core::snap::fit_points(idx, &[r.p1, r.p2], 5.0);
				r.p1 = pts[0];
				r.p2 = pts[1];
			}
			r.span_pt = point_distance_px(r.p1, r.p2, w_pt, h_pt);
		}
		// Dimensions measured from the line work vote too.
		resolved.extend(measured);
	}
	ctx.sync_layers(None)?;
	if resolved.is_empty() {
		return Err(format!(
			"Found {} dimension text(s) on page {page} ({source}) but couldn't pin down their endpoints. View a dimension and set_scale by hand.",
			picked.len()
		));
	}
	// Pick the dimension most others agree with (units per paper point).
	let upp = |r: &Resolved| comparable(&r.c.parsed).map(|(fam, v)| (fam, v / r.span_pt));
	let (best, agree) = vote(&resolved, printed_scale).unwrap_or((0, 1));
	let chosen = &resolved[best];
	// Cross-check: another dimension of the same unit family, one that agrees when any does.
	let others: Vec<(String, f64)> = resolved
		.iter()
		.enumerate()
		.filter(|(i, o)| *i != best && upp(o).map(|x| x.0) == upp(chosen).map(|x| x.0))
		.map(|(_, o)| {
			let (u1, u2) = (upp(chosen).unwrap().1, upp(o).unwrap().1);
			(o.c.text.clone(), ((u2 - u1) / u1).abs() * 100.0)
		})
		.collect();
	let check = others.iter().find(|o| o.1 <= 3.0).or(others.first()).cloned();
	let scale = PageScale { page, p1: chosen.p1, p2: chosen.p2, distance: chosen.c.parsed.value, unit: chosen.c.parsed.unit.clone() };
	ctx.doc.lock().edit("AI: calibrate", |d| {
		d.page_scales.retain(|s| s.page != page);
		d.page_scales.push(scale);
	});
	ctx.emit(AgentEvent::DocChanged);
	let mut text = format!(
		"Calibrated page {page} from \"{}\" = {} {} ({source}; {} dimension(s) measured, {agree} agree on this scale{}).",
		chosen.c.text,
		chosen.c.parsed.value,
		chosen.c.parsed.unit,
		resolved.len(),
		if from_lines { String::new() } else { format!(", {refined} endpoint(s) refined on close-ups") }
	);
	match &check {
		Some((t, e)) if *e <= 3.0 => text.push_str(&format!(" Cross-check against \"{t}\": {e:.1}% — agrees.")),
		Some((t, e)) => text.push_str(&format!(" Cross-check against \"{t}\": {e:.1}% — DOES NOT AGREE; verify with check_scale before measuring.")),
		None => text.push_str(" No second dimension to cross-check: verify with check_scale on another printed dimension."),
	}
	if let (Some(printed), Some(ratio)) = (printed_scale, implied_ratio(chosen)) {
		let off = (ratio / printed - 1.0) * 100.0;
		if off.abs() <= 3.0 {
			text.push_str(&format!(" Matches the sheet's printed scale 1:{printed:.0} (measured 1:{ratio:.1})."));
		} else {
			text.push_str(&format!(" The sheet's main printed scale is 1:{printed:.0} but this measures 1:{ratio:.1} ({off:+.0}%): the dimension may belong to a detail at another scale, or be misread — verify with check_scale."));
		}
	}
	if !chosen.c.parsed.unit_known {
		text.push_str(&format!(" The dimension had no unit; assumed {} — correct it if wrong.", chosen.c.parsed.unit));
	}
	let mut out = ToolOutput::text(text);
	let probe = Measurement::new(new_id("probe"), page, MeasurementType::Length, vec![chosen.p1, chosen.p2]);
	let pid = probe.id.clone();
	ctx.doc.lock().data.measurements.push(probe);
	let img = evidence(ctx, page, std::slice::from_ref(&pid), "calibrate");
	ctx.doc.lock().data.measurements.retain(|m| m.id != pid);
	if let Some(img) = img {
		out.images.push(img);
	}
	Ok(out)
}

/// Long edge of a stage-C close-up. Small enough that a vision reader with a
/// low image-token cap (Strata's CPU reader: ~300 tokens ≈ 544 px) sees it whole.
const REFINE_PX: u32 = 512;
/// A close-up covers this share of the stage-B window's width (≈4× zoom).
const REFINE_SHARE: f64 = 0.25;

/// Stage C of calibrate: the stage-B answer comes from a whole window, often
/// downscaled again by the model's vision tower, so each endpoint is read once
/// more on a ~512 px close-up centred on it. A re-read replaces the first
/// answer only when it is inside the close-up and near its centre; otherwise
/// the first answer stands. Returns how many endpoints moved.
fn refine_endpoints(ctx: &mut ToolCtx, p: &ProviderConfig, dialect: Dialect, page: u32, resolved: &mut [Resolved], windows: &[f64]) -> Result<usize, String> {
	let (w_pt, h_pt) = ctx.doc.lock().page_size_pt(page);
	struct Job {
		ri: usize,
		end: usize,
		region: FracRect,
		png: Vec<u8>,
		seen: (u32, u32),
		prompt: String,
	}
	let mut jobs: Vec<Job> = Vec::new();
	for (ri, r) in resolved.iter().enumerate() {
		let side = (windows.get(ri).copied().unwrap_or(0.1) * REFINE_SHARE).max(0.004);
		let (fw, fh) = (side, (side * w_pt / h_pt).min(1.0));
		for end in 0..2 {
			let (pt, other) = if end == 0 { (r.p1, r.p2) } else { (r.p2, r.p1) };
			let (dx, dy) = ((other.x - pt.x) * w_pt, (other.y - pt.y) * h_pt);
			let toward = if dx.abs() >= dy.abs() { if dx > 0.0 { "right" } else { "left" } } else if dy > 0.0 { "bottom" } else { "top" };
			let want = FracRect { x: pt.x - fw / 2.0, y: pt.y - fh / 2.0, w: fw, h: fh };
			let Ok(rendered) = ctx.drawing.render(page, 1200.0, want, Some(REFINE_PX)) else { continue };
			let mut img = rendered.image;
			let seen = image_fit(&p.model, img.width(), img.height());
			if seen != img.dimensions() {
				img = image::imageops::resize(&img, seen.0, seen.1, image::imageops::FilterType::Triangle);
			}
			let scale = if dialect.is_grid() { "on the 0-1000 scale of THIS image".to_string() } else { format!("in absolute pixel coordinates of THIS {}x{}-pixel image (origin top-left, x right, y down)", seen.0, seen.1) };
			let prompt = format!(
				"This is a close-up of a construction drawing at ONE END of a linear dimension whose text reads approximately \"{text}\". The dimension line leaves this end toward the {toward} edge of the image. Find the exact point where the dimension line ends at this end: where its arrowhead tip or tick slash touches the extension line (the thin line crossing it). It is near the center of this image. Respond with ONLY JSON: {{\"p\": {pair}}} with coordinates {scale}. If that end point is not visible in this image, respond with null.",
				text = r.c.text,
				pair = dialect.pair_spec()
			);
			jobs.push(Job { ri, end, region: rendered.region, png: png(&img), seen, prompt });
		}
	}
	if jobs.is_empty() {
		return Ok(0);
	}
	ctx.emit(AgentEvent::Viewport { page, region: (jobs[0].region.x, jobs[0].region.y, jobs[0].region.w, jobs[0].region.h), label: "Pinning dimension ends".into(), drawing: None });
	let cancel = ctx.cancel.clone();
	let replies = parallel(&jobs, concurrency(p), &move || cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)), |j| ask(p, &j.prompt, &[&j.png]));
	let mut moved = 0;
	for (j, reply) in jobs.iter().zip(replies) {
		let Some(Ok(text)) = reply else { continue };
		let Some(obj) = first_object(&text) else { continue };
		let Some((x, y)) = obj.get("p").and_then(|v| dialect.pair_to_point(v)) else { continue };
		if !dialect.point_in_bounds(x, y, j.seen.0 as f64, j.seen.1 as f64) {
			continue;
		}
		let (fx, fy) = dialect.point_to_fractions(x, y, j.seen.0 as f64, j.seen.1 as f64);
		let new = Point { x: j.region.x + fx * j.region.w, y: j.region.y + fy * j.region.h };
		let r = &mut resolved[j.ri];
		let old = if j.end == 0 { r.p1 } else { r.p2 };
		// Near the centre the first answer put it at: a far jump is another feature.
		let reach = 0.4 * (j.region.w * w_pt).max(j.region.h * h_pt);
		if point_distance_px(old, new, w_pt, h_pt) > reach {
			continue;
		}
		if j.end == 0 {
			r.p1 = new;
		} else {
			r.p2 = new;
		}
		moved += 1;
	}
	Ok(moved)
}

fn first_object(raw: &str) -> Option<serde_json::Map<String, Value>> {
	let (s, e) = (raw.find('{')?, raw.rfind('}')?);
	if e <= s {
		return None;
	}
	serde_json::from_str::<Value>(&raw[s..=e]).ok()?.as_object().cloned()
}

// ── trace ──────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct TraceArgs {
	/// length | area
	pub kind: String,
	/// What to trace, in words ("curb line", "slab edge", "landscape area").
	pub target: String,
	pub category: Option<String>,
	pub page: Option<u32>,
	pub region: Option<RegionArg>,
	pub view: Option<String>,
	#[serde(rename = "box")]
	pub bbox: Option<Value>,
	pub hidden_layers: Option<Vec<String>>,
}

pub fn trace(ctx: &mut ToolCtx, a: TraceArgs) -> Result<ToolOutput, String> {
	let p = ctx.vision()?;
	let area = match a.kind.to_lowercase().as_str() {
		"area" | "polygon" => true,
		"length" | "linear" | "polyline" => false,
		o => return Err(format!("kind must be length or area, got {o}")),
	};
	let (page, scope) = scope_of(ctx, a.page, a.region.as_ref(), a.view.as_ref(), a.bbox.as_ref())?;
	ctx.sync_layers(a.hidden_layers.as_deref())?;
	ctx.emit(AgentEvent::Viewport { page, region: (scope.x, scope.y, scope.w, scope.h), label: format!("Tracing {}", a.target), drawing: None });
	let ts = tiles(ctx, page, scope, 150.0, 1600.0, 800.0, 24)?;
	if a.hidden_layers.is_some() {
		ctx.sync_layers(None)?;
	}
	let dialect = ctx.vision_dialect();
	let prompt = |seen: (u32, u32)| {
		let shape = if area {
			"For each one, give the ordered boundary vertices of its polygon, walking the outline once (do NOT repeat the first point)."
		} else {
			"For each one, give the ordered vertices of a polyline that follows it end to end."
		};
		let scale = if dialect.is_grid() { "on the 0-1000 scale of THIS image".to_string() } else { format!("in absolute pixel coordinates of THIS {}x{}-pixel image (origin top-left, x right, y down)", seen.0, seen.1) };
		format!(
			"The image is a section of a construction drawing. Find EVERY element matching: {}. {shape} Place vertices exactly on the corners — use as few vertices as capture each shape (a straight run is just 2 points). Respond with ONLY JSON: {{\"shapes\": [{{\"points\": [{}, ...]}}, ...]}} with all coordinates {scale}. Include a shape ONLY when you clearly see the element; if none match, respond {{\"shapes\": []}}. Never invent shapes.",
			a.target,
			dialect.pair_spec()
		)
	};
	let cancel = ctx.cancel.clone();
	let replies = parallel(&ts, concurrency(&p), &move || cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)), |t| ask(&p, &prompt(t.seen), &[&t.png]));
	let mut shapes: Vec<Vec<Point>> = Vec::new();
	for (t, r) in ts.iter().zip(replies) {
		let Some(Ok(text)) = r else { continue };
		let list: Vec<Value> = match first_object(&text) {
			Some(o) => o.get("shapes").and_then(Value::as_array).cloned().or_else(|| o.get("points").map(|p| vec![json!({"points": p})])).unwrap_or_default(),
			None => extract_array(&text),
		};
		for s in list {
			let pts_raw = s.get("points").cloned().unwrap_or(s);
			let Some(arr) = pts_raw.as_array() else { continue };
			let mut pts = Vec::new();
			for p in arr {
				if let Some((x, y)) = dialect.pair_to_point(p) {
					if dialect.point_in_bounds(x, y, t.seen.0 as f64, t.seen.1 as f64) {
						let (fx, fy) = dialect.point_to_fractions(x, y, t.seen.0 as f64, t.seen.1 as f64);
						pts.push(Point { x: (t.region.x + fx * t.region.w).clamp(0.0, 1.0), y: (t.region.y + fy * t.region.h).clamp(0.0, 1.0) });
					}
				}
			}
			pts.dedup_by(|a, b| (a.x - b.x).abs() < 1e-4 && (a.y - b.y).abs() < 1e-4);
			if pts.len() >= if area { 3 } else { 2 } && pts.len() <= 100 {
				shapes.push(pts);
			}
		}
	}
	// Tiles overlap 50%: the same element is often traced twice.
	shapes.sort_by_key(|s| std::cmp::Reverse(s.len()));
	let mut kept: Vec<Vec<Point>> = Vec::new();
	for s in shapes {
		let b = takeoff_core::geometry::bounds(&s).unwrap();
		let b = (b.0, b.1, b.2.max(0.002), b.3.max(0.002));
		if kept.iter().any(|k| {
			let kb = takeoff_core::geometry::bounds(k).unwrap();
			iou((kb.0, kb.1, kb.2.max(0.002), kb.3.max(0.002)), b) > 0.6
		}) {
			continue;
		}
		kept.push(s);
	}
	let cat = match &a.category {
		Some(c) => Some(resolve_category(ctx, c, if area { CategoryKind::Area } else { CategoryKind::Length }, true, Some(&a.target))?),
		None => None,
	};
	let mut ids = Vec::new();
	{
		let mut doc = ctx.doc.lock();
		let mut new = Vec::new();
		for s in kept {
			let mut m = Measurement::new(new_id("ms"), page, if area { MeasurementType::Area } else { MeasurementType::Length }, s);
			m.category_id = cat.clone();
			m.source = Some(Source::Ai);
			m.meta = ai_meta();
			ids.push(m.id.clone());
			new.push(m);
		}
		if !new.is_empty() {
			doc.edit(&format!("AI: trace {} shape(s)", new.len()), |d| d.measurements.extend(new));
		}
	}
	ctx.emit(AgentEvent::DocChanged);
	let total: f64 = {
		let doc = ctx.doc.lock();
		doc.data.measurements.iter().filter(|m| ids.contains(&m.id)).filter_map(|m| m.value).sum()
	};
	let unit = ctx.doc.lock().data.scale_for(page).map(|s| if area { format!("{}²", s.unit) } else { s.unit.clone() });
	let mut out = ToolOutput::text(format!(
		"Traced {} shape(s) over {} tile(s){}. Check the render: traced vertices are approximate — adjust or snap them before relying on the total.",
		ids.len(),
		ts.len(),
		unit.map(|u| format!(", total {total:.2} {u}")).unwrap_or_else(|| " (page has no scale — no values yet)".into())
	));
	if !ids.is_empty() {
		if let Some(img) = evidence(ctx, page, &ids, "trace") {
			out.images.push(img);
		}
	}
	Ok(out)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn swing_doors_go_by_the_items_name() {
		for name in ["Door", "Doors", "DOORS", "Single door", "Double door", "Interior door", "Swing door", "Hinged doors", "Pair of doors", "Door - 900 wide"] {
			assert!(is_swing_door(name), "{name}");
		}
		// Not doors, parts and devices on doors, doors drawn without a swing.
		for name in [
			"Outdoor unit", "Indoor unit", "Door bell", "Doorbell", "Magnetic door holder", "Door contact", "Swing check valve", "Exit sign above doors", "Door closers", "Door hardware", "Door frame", "Door tags", "Door number",
			"Card reader at door", "Door lock", "Door stops", "Door switch", "Unit doors", "Overhead door", "Sliding doors", "Roll-up door", "Bi-fold door", "Pocket door", "Revolving door", "Garage door", "Double acting door", "Swing", "Window",
		] {
			assert!(!is_swing_door(name), "{name}");
		}
		assert_eq!(swing_door("Door"), Some(DoorKind::Any));
		assert_eq!(swing_door("Single door"), Some(DoorKind::Single));
		assert_eq!(swing_door("Doors (single)"), Some(DoorKind::Single));
		assert_eq!(swing_door("Double doors"), Some(DoorKind::Double));
		assert_eq!(swing_door("Pair of doors"), Some(DoorKind::Double));
		assert_eq!(swing_door("Single and double doors"), Some(DoorKind::Any));
	}

	#[test]
	fn each_door_goes_to_one_target() {
		let door = |leaves| doors::Door { bbox: (0.0, 0.0, 1.0, 1.0), leaves, radius: 1.0 };
		let found = [door(1), door(2), door(1)];
		let (any, single, double) = (Some(DoorKind::Any), Some(DoorKind::Single), Some(DoorKind::Double));
		// One door item (beside one that is not a door) takes them all.
		assert_eq!(share_doors(&[None, any], &found), Some(vec![None, Some(vec![0, 1, 2])]));
		// Single and double: split by leaves, alone or together.
		assert_eq!(share_doors(&[single], &found), Some(vec![Some(vec![0, 2])]));
		assert_eq!(share_doors(&[double], &found), Some(vec![Some(vec![1])]));
		assert_eq!(share_doors(&[double, single], &found), Some(vec![Some(vec![1]), Some(vec![0, 2])]));
		// Two items that would both get a door: the line work cannot say.
		assert_eq!(share_doors(&[any, any], &found), None);
		assert_eq!(share_doors(&[any, single], &found), None);
		assert_eq!(share_doors(&[single, single, double], &found), None);
		// No pair on the sheet: "Door" and "Double door" do not collide.
		assert_eq!(share_doors(&[any, double], &[door(1)]), Some(vec![Some(vec![0]), Some(vec![])]));
	}

	#[test]
	fn slopes_are_not_plan_scales() {
		assert_eq!(plan_scale_callout("1 : 50"), Some(50.0));
		assert_eq!(plan_scale_callout("SCALE 1:100"), Some(100.0));
		assert_eq!(plan_scale_callout("1:20"), Some(20.0));
		assert_eq!(plan_scale_callout("SCALE: 1/4\" = 1'-0\""), Some(48.0));
		assert_eq!(plan_scale_callout("1\" = 1'-0\""), Some(12.0));
		// Ramp and grading slopes, and details far too large for a plan.
		for slope in ["1:5", "1:10", "1:12", "1 : 12", "RAMP 1:20 MAX", "SLOPE 1:50", "1:20 (5%)", "1:2", "1:5000"] {
			assert_eq!(plan_scale_callout(slope), None, "{slope}");
		}
	}

	#[test]
	fn scale_callouts() {
		assert_eq!(parse_scale_callout("1 : 50"), Some(50.0));
		assert_eq!(parse_scale_callout("SCALE 1:100"), Some(100.0));
		assert_eq!(parse_scale_callout("SCALE: 1/4\" = 1'-0\""), Some(48.0));
		assert_eq!(parse_scale_callout("1\" = 20'"), Some(240.0));
		assert_eq!(parse_scale_callout("Do Not Scale Drawings."), None);
		assert_eq!(parse_scale_callout("11:30"), None);
		assert_eq!(parse_scale_callout("A1:"), None);
		assert_eq!(parse_scale_callout("1:1A"), None);
	}

	fn dim(s: &str) -> ParsedDimension {
		parse_dimension_text(s).unwrap()
	}

	#[test]
	fn elevations_are_not_dimensions() {
		let b = (100.0, 100.0, 24.0, 8.0);
		// Over 100 m: a level's height in mm.
		assert!(looks_like_elevation(&dim("245475"), b, &[]));
		assert!(looks_like_elevation(&dim("237.8 m"), b, &[]));
		assert!(!looks_like_elevation(&dim("4750"), b, &[]));
		// A level word right beside it.
		for word in ["Level 2", "RL", "T.O.S.", "FFL", "EL."] {
			let runs = vec![("4750".to_string(), b), (word.to_string(), (100.0, 88.0, 30.0, 8.0))];
			assert!(looks_like_elevation(&dim("4750"), b, &runs), "{word}");
		}
		// Far away, or not a level word.
		let runs = vec![("Level 2".to_string(), (400.0, 400.0, 30.0, 8.0)), ("Steel Plate".to_string(), (100.0, 88.0, 40.0, 8.0))];
		assert!(!looks_like_elevation(&dim("4750"), b, &runs));
	}

	#[test]
	fn vector_evidence_of_a_dimension_line() {
		let text = (100.0, 90.0, 30.0, 8.0);
		let line = ((50.0, 100.0), (180.0, 100.0));
		let ext = [((50.0, 60.0), (50.0, 105.0)), ((180.0, 60.0), (180.0, 105.0))];
		assert_eq!(dimension_evidence(text, &[line, ext[0], ext[1]]), 3);
		assert_eq!(dimension_evidence(text, &[line]), 1);
		// Broken around the text.
		let broken = [((50.0, 100.0), (98.0, 100.0)), ((132.0, 100.0), (180.0, 100.0)), ext[0], ext[1]];
		assert_eq!(dimension_evidence(text, &broken), 3);
		// Tick slashes instead of extension lines.
		let ticks = [line, ((46.0, 104.0), (54.0, 96.0)), ((176.0, 104.0), (184.0, 96.0))];
		assert_eq!(dimension_evidence(text, &ticks), 3);
		// Nothing, a line no longer than the text, or a line far from it.
		assert_eq!(dimension_evidence(text, &[]), 0);
		assert_eq!(dimension_evidence(text, &[((98.0, 100.0), (130.0, 100.0))]), 0);
		assert_eq!(dimension_evidence(text, &[((50.0, 200.0), (180.0, 200.0))]), 0);
		// Vertical dimension (text rotated).
		let vt = (90.0, 100.0, 8.0, 30.0);
		let vl = [((100.0, 50.0), (100.0, 180.0)), ((60.0, 50.0), (105.0, 50.0)), ((60.0, 180.0), (105.0, 180.0))];
		assert_eq!(dimension_evidence(vt, &vl), 3);
	}

	#[test]
	fn stage_a_ranking() {
		// 1000 × 1000 pt page, so fractions × 1000 = points.
		let c = |text: &str, x: f64, y: f64| DimCandidate { text: text.into(), parsed: dim(text), cx: x, cy: y, w: 0.03, h: 0.008 };
		let rect = |cd: &DimCandidate| (cd.cx - cd.w / 2.0, cd.cy - cd.h / 2.0, cd.w, cd.h);
		let cands = vec![c("9000", 0.2, 0.2), c("2400", 0.6, 0.2), c("245475", 0.2, 0.6), c("3000", 0.6, 0.6), c("1200", 0.85, 0.85)];
		let mut runs: Vec<(String, (f64, f64, f64, f64))> = cands.iter().map(|x| (x.text.clone(), rect(x))).collect();
		// Two details at 1:50 (top row and bottom left), one at 1:20 (bottom right).
		runs.push(("1 : 50".into(), (0.4, 0.3, 0.03, 0.01)));
		runs.push(("1 : 50".into(), (0.2, 0.7, 0.03, 0.01)));
		runs.push(("1 : 20".into(), (0.7, 0.7, 0.03, 0.01)));
		// A dimension line under "2400" only.
		let segs = vec![((550.0, 206.0), (650.0, 206.0)), ((550.0, 180.0), (550.0, 210.0)), ((650.0, 180.0), (650.0, 210.0))];
		let (picked, main) = pick_candidates(cands, &runs, &segs, 1000.0, 1000.0, 8);
		let order: Vec<&str> = picked.iter().map(|p| p.text.as_str()).collect();
		assert_eq!(main, Some(50.0));
		// Elevation dropped; the main-scale details first, the one with a dimension line first of those.
		assert_eq!(order, ["2400", "9000", "3000", "1200"]);
		// At most `max`.
		let (two, _) = pick_candidates(vec![c("9000", 0.2, 0.2), c("2400", 0.6, 0.2), c("3000", 0.6, 0.6)], &[], &[], 1000.0, 1000.0, 2);
		assert_eq!(two.len(), 2);
	}

	#[test]
	fn chained_dimensions_split_at_extension_lines() {
		// One dimension line 0–300 pt cut by extension lines every 100 pt; the text over the middle bay.
		let mut segs = vec![((0.0, 100.0), (300.0, 100.0))];
		for x in [0.0, 100.0, 200.0, 300.0] {
			segs.push(((x, 70.0), (x, 104.0)));
		}
		let (a, b, score) = dimension_line((135.0, 90.0, 30.0, 8.0), &segs).unwrap();
		assert_eq!(score, 3);
		assert_eq!((a, b), ((100.0, 100.0), (200.0, 100.0)));
	}

	fn resolved(text: &str, span_pt: f64) -> Resolved {
		let c = DimCandidate { text: text.into(), parsed: dim(text), cx: 0.5, cy: 0.5, w: 0.01, h: 0.01 };
		Resolved { c, p1: Point { x: 0.0, y: 0.0 }, p2: Point { x: 0.0, y: 0.0 }, span_pt }
	}

	/// Span in points that `mm` covers at 1:`ratio`.
	fn span_at(mm: f64, ratio: f64) -> f64 {
		mm / ratio / 25.4 * 72.0
	}

	#[test]
	fn the_vote_finds_the_agreeing_scale() {
		// Four dimensions at 1:50 (one 2% off), two misreads.
		let rs = vec![
			resolved("2500", span_at(2500.0, 50.0)),
			resolved("4200", span_at(4200.0, 50.0)),
			resolved("1300", span_at(1300.0, 51.0)),
			resolved("3000", span_at(3000.0, 50.1)),
			resolved("6250", span_at(6250.0, 270.0)),
			resolved("900", span_at(900.0, 12.0)),
		];
		let (i, agree) = vote(&rs, None).unwrap();
		assert_eq!(agree, 4);
		// The longest span near the group's median, not the 2%-off one.
		assert_eq!(rs[i].c.text, "4200");
		assert!((implied_ratio(&rs[i]).unwrap() - 50.0).abs() < 0.01);
		assert!(lines_settle_it(&rs, None));
		assert!(lines_settle_it(&rs, Some(50.0)));
		// Two dimensions that disagree settle nothing; the printed scale breaks a tie.
		let split = vec![resolved("2500", span_at(2500.0, 50.0)), resolved("2500", span_at(2500.0, 100.0))];
		assert!(!lines_settle_it(&split, None));
		assert_eq!(vote(&split, Some(100.0)).map(|v| implied_ratio(&split[v.0]).unwrap().round()), Some(100.0));
		// Two that agree, nothing against: a small sheet.
		let pair = vec![resolved("12'-0\"", 216.0), resolved("20'-0\"", 360.0)];
		assert!(lines_settle_it(&pair, None));
		assert!(!lines_settle_it(&[], None));
	}

	#[test]
	fn dimension_texts() {
		let p = |s: &str| parse_dimension_text(s).map(|d| (d.value, d.unit, d.unit_known));
		assert_eq!(p("22'-6\""), Some((22.5, "ft".into(), true)));
		assert_eq!(p("22' 6 1/2\""), Some((22.5417, "ft".into(), true)));
		assert_eq!(p("3'"), Some((3.0, "ft".into(), true)));
		assert_eq!(p("6\""), Some((6.0, "in".into(), true)));
		assert_eq!(p("4 1/2\""), Some((4.5, "in".into(), true)));
		assert_eq!(p("3600 mm"), Some((3600.0, "mm".into(), true)));
		assert_eq!(p("3.6m"), Some((3.6, "m".into(), true)));
		assert_eq!(p("6015"), Some((6015.0, "mm".into(), false)));
		assert_eq!(p("24"), Some((24.0, "ft".into(), false)));
		assert_eq!(p("SITE PLAN"), None);
		// Two or three dimensions merged into one PDF text run.
		assert_eq!(p("1500 1300"), None);
		assert_eq!(p("979 164 865"), None);
		assert_eq!(p("12’-0”"), Some((12.0, "ft".into(), true)));
		// A multibyte character right before the number (page text is anything).
		assert_eq!(p("Ø12'-0\""), Some((12.0, "ft".into(), true)));
		assert_eq!(p("Ø100mm"), Some((100.0, "mm".into(), true)));
		assert_eq!(p("2×3.6 m"), Some((3.6, "m".into(), true)));
		assert!(is_pure_dimension("22'-6\""));
		assert!(is_pure_dimension("6015"));
		assert!(is_pure_dimension("3.6 m"));
		assert!(is_pure_dimension("4 1/2\""));
		assert!(!is_pure_dimension("20' AB @ 305 o/c"));
		assert!(!is_pure_dimension("SHEET 3"));
	}
}
