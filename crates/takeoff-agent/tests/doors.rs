//! detect for swing doors on a vector sheet: the swings (quarter arc + leaf)
//! are read from the line work, so wall corners, stairs, tags and light
//! fixtures are never marked, trimmed or Bézier arcs are still found, and
//! every box sits on its swing. No model is needed (none is configured here).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use pdfium_render::prelude::*;
use serde_json::json;
use takeoff_agent::tools::{self, ToolCtx};
use takeoff_agent::ProviderConfig;
use takeoff_core::geometry::iou;
use takeoff_core::{Document, PageScale, Point, TakeoffData, Viewport};

const W: f32 = 792.0;
const H: f32 = 612.0;
const R: f64 = 36.0;

fn at(hinge: (f64, f64), r: f64, deg: f64) -> (f64, f64) {
	let a = deg.to_radians();
	(hinge.0 + r * a.cos(), hinge.1 + r * a.sin())
}

/// Expected swing boxes (x0, y0, x1, y1 in points, top-down) and the decoys' centres.
struct Fixture {
	path: std::path::PathBuf,
	doors: Vec<(f64, f64, f64, f64)>,
	decoys: Vec<(f64, f64)>,
}

/// A swing as most CAD writes it: the arc as short chords (some trimmed away
/// where a wall crosses), the leaf as a thin rectangle. Returns its box.
fn chord_swing(line: &mut dyn FnMut((f64, f64), (f64, f64)), hinge: (f64, f64), from: f64, sweep: f64, skip: &[usize]) -> (f64, f64, f64, f64) {
	let n = 13;
	for k in 0..n {
		if !skip.contains(&k) {
			line(at(hinge, R, from + sweep * k as f64 / n as f64), at(hinge, R, from + sweep * (k + 1) as f64 / n as f64));
		}
	}
	let end = from + sweep;
	let off = at((0.0, 0.0), 1.5, end + 90.0);
	let e = at(hinge, R, end);
	line(hinge, e);
	line((hinge.0 + off.0, hinge.1 + off.1), (e.0 + off.0, e.1 + off.1));
	line(e, (e.0 + off.0, e.1 + off.1));
	let xs = [hinge.0, at(hinge, R, from).0, e.0];
	let ys = [hinge.1, at(hinge, R, from).1, e.1];
	(xs.iter().cloned().fold(f64::MAX, f64::min), ys.iter().cloned().fold(f64::MAX, f64::min), xs.iter().cloned().fold(f64::MIN, f64::max), ys.iter().cloned().fold(f64::MIN, f64::max))
}

/// The sheet every test here reads: five single doors, one pair, and decoys.
/// `tag` keeps the file apart from the other tests' (they run side by side).
fn fixture(tag: &str) -> Fixture {
	let pdfium = takeoff_pdf::pdfium().unwrap();
	let mut doc = pdfium.create_new_pdf().unwrap();
	let mut page = doc.pages_mut().create_page_at_end(PdfPagePaperSize::Custom(PdfPoints::new(W), PdfPoints::new(H))).unwrap();
	let black = PdfColor::new(0, 0, 0, 255);
	let p = |v: f64| PdfPoints::new(v as f32);
	let mut line = |a: (f64, f64), b: (f64, f64)| {
		page.objects_mut().create_path_object_line(p(a.0), p(H as f64 - a.1), p(b.0), p(H as f64 - b.1), black, PdfPoints::new(0.5)).unwrap();
	};
	let mut doors = vec![
		chord_swing(&mut line, (100.0, 100.0), 0.0, 90.0, &[]),
		// Mirrored and rotated.
		chord_swing(&mut line, (400.0, 100.0), 180.0, -90.0, &[]),
		chord_swing(&mut line, (550.0, 150.0), 270.0, 90.0, &[]),
		// Trimmed where it passes behind a wall.
		chord_swing(&mut line, (300.0, 300.0), 90.0, 90.0, &[6, 7]),
	];
	// A pair: two leaves closing onto each other count as one door.
	let a = chord_swing(&mut line, (100.0, 300.0), 0.0, 90.0, &[]);
	let b = chord_swing(&mut line, (100.0 + 2.0 * R, 300.0), 180.0, -90.0, &[]);
	doors.push((a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)));
	// A Bézier arc (one cubic, as PDF writers draw a quarter circle).
	{
		let (hx, hy) = (250.0, 100.0);
		let k = 0.5523 * R;
		let mut path = PdfPagePathObject::new(&doc, p(hx + R), p(H as f64 - hy), Some(black), Some(PdfPoints::new(0.5)), None).unwrap();
		path.bezier_to(p(hx), p(H as f64 - (hy + R)), p(hx + R), p(H as f64 - (hy + k)), p(hx + k), p(H as f64 - (hy + R))).unwrap();
		path.line_to(p(hx), p(H as f64 - hy)).unwrap();
		let mut page = doc.pages().get(0).unwrap();
		page.objects_mut().add_path_object(path).unwrap();
		doors.push((hx, hy, hx + R, hy + R));
	}
	let mut page = doc.pages().get(0).unwrap();
	let mut decoys = Vec::new();
	// Light fixture: a circle (four Béziers) with a cross through it.
	let c = (460.0, 300.0);
	page.objects_mut().create_path_object_circle_at(p(c.0), p(H as f64 - c.1), p(R * 0.8), Some(black), Some(PdfPoints::new(0.5)), None).unwrap();
	let mut line = |a: (f64, f64), b: (f64, f64)| {
		page.objects_mut().create_path_object_line(p(a.0), p(H as f64 - a.1), p(b.0), p(H as f64 - b.1), black, PdfPoints::new(0.5)).unwrap();
	};
	line((c.0 - R, c.1), (c.0 + R, c.1));
	line((c.0, c.1 - R), (c.0, c.1 + R));
	decoys.push(c);
	// Wall corner.
	line((600.0, 260.0), (600.0, 340.0));
	line((600.0, 340.0), (680.0, 340.0));
	decoys.push((610.0, 330.0));
	// Stair: treads and a stringer.
	for k in 0..12 {
		line((80.0, 420.0 + 10.0 * k as f64), (160.0, 420.0 + 10.0 * k as f64));
	}
	line((80.0, 420.0), (80.0, 530.0));
	decoys.push((120.0, 470.0));
	// Hexagonal tag.
	let t = (300.0, 470.0);
	for k in 0..6 {
		line(at(t, 18.0, k as f64 * 60.0), at(t, 18.0, (k + 1) as f64 * 60.0));
	}
	decoys.push(t);
	// A quarter arc with no leaf (a fillet).
	let f = (460.0, 470.0);
	for k in 0..10 {
		line(at(f, R, 180.0 + k as f64 * 9.0), at(f, R, 180.0 + (k + 1) as f64 * 9.0));
	}
	decoys.push((f.0 - R / 2.0, f.1 - R / 2.0));
	// Ceiling grid, so the sheet reads as line work.
	for k in 0..40 {
		line((560.0 + 5.0 * k as f64, 420.0), (560.0 + 5.0 * k as f64, 580.0));
	}
	let path = std::env::temp_dir().join(format!("takeoff-doors-{tag}-{}.pdf", std::process::id()));
	doc.save_to_file(&path).unwrap();
	Fixture { path, doors, decoys }
}

/// A tool context on the fixture sheet, with `data` already in the takeoff.
fn context(fx: &Fixture, data: TakeoffData, llm: Option<ProviderConfig>) -> (Arc<Mutex<Document>>, ToolCtx) {
	let doc = Arc::new(Mutex::new(Document::new(data, vec![(W as f64, H as f64)], "AI")));
	let ctx = ToolCtx::new(doc.clone(), takeoff_pdf::Drawing::open(&fx.path).unwrap(), "test-model", llm);
	(doc, ctx)
}

/// Marks of the item called `name`, as boxes in points (x, y, w, h).
fn marks_of(doc: &Arc<Mutex<Document>>, name: &str) -> Vec<(f64, f64, f64, f64)> {
	let doc = doc.lock();
	let Some(cat) = doc.data.categories.iter().find(|c| c.name == name) else { return Vec::new() };
	doc.data.marks.iter().filter(|m| m.category_id.as_deref() == Some(cat.id.as_str())).map(|m| (m.x * W as f64, m.y * H as f64, m.w * W as f64, m.h * H as f64)).collect()
}

/// A vision model that answers every tile with `reply`; counts its calls.
fn fake_vision(reply: &'static str) -> (ProviderConfig, Arc<AtomicUsize>) {
	let listener = TcpListener::bind("127.0.0.1:0").unwrap();
	let port = listener.local_addr().unwrap().port();
	let calls = Arc::new(AtomicUsize::new(0));
	let n = calls.clone();
	std::thread::spawn(move || {
		for conn in listener.incoming() {
			let Ok(mut s) = conn else { break };
			let n = n.clone();
			std::thread::spawn(move || {
				let mut reader = BufReader::new(s.try_clone().unwrap());
				let mut len = 0;
				loop {
					let mut line = String::new();
					if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
						break;
					}
					if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
						len = v.trim().parse().unwrap_or(0);
					}
				}
				let mut body = vec![0u8; len];
				if reader.read_exact(&mut body).is_err() {
					return;
				}
				n.fetch_add(1, Ordering::SeqCst);
				let out = json!({"choices": [{"message": {"role": "assistant", "content": reply}}], "usage": {"prompt_tokens": 1, "completion_tokens": 1}}).to_string();
				let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}", out.len()).as_bytes());
			});
		}
	});
	(ProviderConfig { base_url: format!("http://127.0.0.1:{port}/v1"), api_key: Some("k".into()), model: "test-model".into(), context_tokens: 32_768, vision: true }, calls)
}

#[test]
fn door_swings_come_from_the_line_work() {
	let fx = fixture("one");
	let (doc, mut ctx) = context(&fx, TakeoffData::default(), None);
	let out = tools::call(&mut ctx, "detect", json!({"category": "Door", "symbol_hint": "door swing (quarter arc + leaf)", "page": 1})).unwrap();
	println!("{}", out.text);
	assert!(out.text.contains("read from the drawing's own arcs + leaves"), "{}", out.text);
	// It says what it looked for (no scale here: sizes on paper) and what it did not.
	assert!(out.text.contains("door leaves drawn 8–150 pt wide on paper") && out.text.contains("NOT looked for"), "{}", out.text);
	let marks = doc.lock().data.marks.clone();
	let (w, h) = (W as f64, H as f64);
	let boxes: Vec<(f64, f64, f64, f64)> = marks.iter().map(|m| (m.x * w, m.y * h, m.w * w, m.h * h)).collect();
	assert_eq!(marks.len(), fx.doors.len(), "{boxes:?}");
	for d in &fx.doors {
		let want = (d.0, d.1, d.2 - d.0, d.3 - d.1);
		let best = boxes.iter().map(|b| iou(*b, want)).fold(0.0, f64::max);
		assert!(best > 0.8, "door {d:?} boxed loosely or missed (best IoU {best:.2}): {boxes:?}");
	}
	for c in &fx.decoys {
		assert!(!boxes.iter().any(|b| c.0 >= b.0 && c.0 <= b.0 + b.2 && c.1 >= b.1 && c.1 <= b.1 + b.3), "decoy at {c:?} marked: {boxes:?}");
	}
	assert_eq!(marks.iter().filter(|m| m.note.as_deref().is_some_and(|n| n.contains("pair"))).count(), 1);
	// Re-sweeping adds nothing.
	tools::call(&mut ctx, "detect", json!({"category": "Door", "symbol_hint": "door swing", "page": 1})).unwrap();
	assert_eq!(doc.lock().data.marks.len(), fx.doors.len());
	// Doors that are not swings still need the model (none here), and so does
	// anything that only has a door in its description. A call that cannot
	// run leaves no empty item behind.
	let e = tools::call(&mut ctx, "detect", json!({"category": "Overhead door", "symbol_hint": "overhead door, dashed rectangle", "page": 1})).unwrap_err();
	assert!(e.contains("model"), "{e}");
	let e = tools::call(&mut ctx, "detect", json!({"targets": [{"category": "Exit sign", "hint": "exit sign above doors"}, {"category": "Door closer", "hint": "closer on a swing door"}], "page": 1})).unwrap_err();
	assert!(e.contains("model"), "{e}");
	assert_eq!(doc.lock().data.categories.iter().map(|c| c.name.clone()).collect::<Vec<_>>(), ["Door"]);
	assert_eq!(doc.lock().data.marks.len(), fx.doors.len());
	std::fs::remove_file(&fx.path).ok();
}

#[test]
fn single_and_double_doors_are_told_apart_by_their_leaves() {
	let fx = fixture("split");
	let (doc, mut ctx) = context(&fx, TakeoffData::default(), None);
	let out = tools::call(&mut ctx, "detect", json!({"targets": [{"category": "Single door", "hint": "door swing, one leaf"}, {"category": "Double door", "hint": "pair of door swings"}], "page": 1})).unwrap();
	println!("{}", out.text);
	let (single, double) = (marks_of(&doc, "Single door"), marks_of(&doc, "Double door"));
	assert_eq!((single.len(), double.len()), (fx.doors.len() - 1, 1), "{}", out.text);
	// Every door once: no box is in both items.
	assert_eq!(doc.lock().data.marks.len(), fx.doors.len());
	for d in &double {
		assert!(d.2 > 1.9 * R && !single.iter().any(|s| iou(*s, *d) > 0.3), "{d:?} {single:?}");
	}
	// One of the two alone still takes only its own kind, and says what it left.
	let (doc, mut ctx) = context(&fx, TakeoffData::default(), None);
	let out = tools::call(&mut ctx, "detect", json!({"category": "Double doors", "symbol_hint": "pair of door swings", "page": 1})).unwrap();
	assert_eq!(doc.lock().data.marks.len(), 1, "{}", out.text);
	assert!(out.text.contains("1 pair(s) of swing doors") && out.text.contains(&format!("{} more swing door(s)", fx.doors.len() - 1)), "{}", out.text);
	std::fs::remove_file(&fx.path).ok();
}

#[test]
fn door_items_the_line_work_cannot_tell_apart_go_to_the_model() {
	let fx = fixture("alike");
	// No model: nothing is marked twice, nothing is made, and the error says why.
	let (doc, mut ctx) = context(&fx, TakeoffData::default(), None);
	for (a, b) in [("Door", "Single door"), ("Interior door", "Exterior door")] {
		let e = tools::call(&mut ctx, "detect", json!({"targets": [{"category": a, "hint": "door swing"}, {"category": b, "hint": "door swing"}], "page": 1})).unwrap_err();
		assert!(e.contains("model") && e.contains("cannot tell") && e.contains(a) && e.contains(b), "{e}");
	}
	assert!(doc.lock().data.marks.is_empty() && doc.lock().data.categories.is_empty());
	// With a model, every door item of the call is swept by it (as before the
	// line work was read): one box a tile here, all called interior doors.
	let (llm, calls) = fake_vision(r#"[{"box": [100, 100, 160, 160], "label": "Interior door"}]"#);
	let (doc, mut ctx) = context(&fx, TakeoffData::default(), Some(llm));
	let out = tools::call(&mut ctx, "detect", json!({"targets": [{"category": "Interior door", "hint": "door swing inside the building"}, {"category": "Exterior door", "hint": "door swing in an outside wall"}], "page": 1})).unwrap();
	println!("{}", out.text);
	let tiles = calls.load(Ordering::SeqCst);
	assert!(tiles > 0 && out.text.contains("cannot tell") && !out.text.contains("read from the drawing's own arcs"), "{}", out.text);
	let (inside, outside) = (marks_of(&doc, "Interior door"), marks_of(&doc, "Exterior door"));
	assert_eq!((inside.len(), outside.len()), (tiles, 0), "{}", out.text);
	// The model's boxes only: no door of the sheet was boxed from its swing, and none twice.
	for (i, m) in inside.iter().enumerate() {
		assert!(!fx.doors.iter().any(|d| iou(*m, (d.0, d.1, d.2 - d.0, d.3 - d.1)) > 0.8), "{m:?}");
		assert!(!inside[..i].iter().any(|o| iou(*o, *m) > 0.3), "{inside:?}");
	}
	std::fs::remove_file(&fx.path).ok();
}

#[test]
fn hidden_layers_send_doors_to_the_model() {
	let fx = fixture("layers");
	// Hidden for this sweep, or in the takeoff: the line work has no layers
	// to hide, so its swings are not counted.
	let (doc, mut ctx) = context(&fx, TakeoffData::default(), None);
	let e = tools::call(&mut ctx, "detect", json!({"category": "Door", "symbol_hint": "door swing", "page": 1, "hidden_layers": ["A-DOOR"]})).unwrap_err();
	assert!(e.contains("model") && e.contains("layer"), "{e}");
	assert!(doc.lock().data.marks.is_empty() && doc.lock().data.categories.is_empty());
	let (doc, mut ctx) = context(&fx, TakeoffData { hidden_layers: vec!["A-DOOR".into()], ..Default::default() }, None);
	let e = tools::call(&mut ctx, "detect", json!({"category": "Door", "symbol_hint": "door swing", "page": 1})).unwrap_err();
	assert!(e.contains("model") && e.contains("layer"), "{e}");
	assert!(doc.lock().data.marks.is_empty());
	std::fs::remove_file(&fx.path).ok();
}

#[test]
fn each_swing_is_held_to_the_scale_it_is_drawn_at() {
	let fx = fixture("scales");
	let scale = |pt_per_m: f64| PageScale { page: 1, p1: Point { x: 0.0, y: 0.0 }, p2: Point { x: 10.0 * pt_per_m / W as f64, y: 0.0 }, distance: 10.0, unit: "m".into() };
	// The sheet's doors are 36 pt: 0.9 m at 40 pt/m, 1.8 m (no door) at 20 pt/m.
	let mut data = TakeoffData::default();
	data.page_scales.push(scale(40.0));
	let (doc, mut ctx) = context(&fx, data, None);
	let out = tools::call(&mut ctx, "detect", json!({"category": "Door", "symbol_hint": "door swing", "page": 1})).unwrap();
	assert_eq!(doc.lock().data.marks.len(), fx.doors.len(), "{}", out.text);
	assert!(out.text.contains("door leaves 0.35–1.5 m wide"), "{}", out.text);
	// The page at 20 pt/m with a detail at 40 pt/m around the first door:
	// that door is found although the middle of the page is at the other scale.
	let mut data = TakeoffData::default();
	data.page_scales.push(scale(20.0));
	data.viewports.push(Viewport { id: "vp1".into(), page: 1, name: "Detail".into(), x: 80.0 / W as f64, y: 80.0 / H as f64, w: 80.0 / W as f64, h: 80.0 / H as f64, scale: scale(40.0) });
	let (doc, mut ctx) = context(&fx, data, None);
	let out = tools::call(&mut ctx, "detect", json!({"category": "Door", "symbol_hint": "door swing", "page": 1})).unwrap();
	let found = marks_of(&doc, "Door");
	assert_eq!(found.len(), 1, "{}", out.text);
	assert!(iou(found[0], (100.0, 100.0, R, R)) > 0.8, "{found:?}");
	std::fs::remove_file(&fx.path).ok();
}

#[test]
fn two_doors_whose_swings_overlap_are_two_doors() {
	// Two leaves hung 8 pt apart swing over the same floor: their boxes
	// overlap by more than half, and both are doors.
	let pdfium = takeoff_pdf::pdfium().unwrap();
	let mut pdf = pdfium.create_new_pdf().unwrap();
	let mut page = pdf.pages_mut().create_page_at_end(PdfPagePaperSize::Custom(PdfPoints::new(W), PdfPoints::new(H))).unwrap();
	let p = |v: f64| PdfPoints::new(v as f32);
	let mut line = |a: (f64, f64), b: (f64, f64)| {
		page.objects_mut().create_path_object_line(p(a.0), p(H as f64 - a.1), p(b.0), p(H as f64 - b.1), PdfColor::new(0, 0, 0, 255), PdfPoints::new(0.5)).unwrap();
	};
	let boxes = [chord_swing(&mut line, (100.0, 100.0), 0.0, 90.0, &[]), chord_swing(&mut line, (106.0, 106.0), 0.0, 90.0, &[])];
	for k in 0..60 {
		line((400.0 + 5.0 * k as f64, 300.0), (400.0 + 5.0 * k as f64, 500.0));
	}
	let path = std::env::temp_dir().join(format!("takeoff-doors-overlap-{}.pdf", std::process::id()));
	pdf.save_to_file(&path).unwrap();
	let fx = Fixture { path, doors: boxes.to_vec(), decoys: Vec::new() };
	let (doc, mut ctx) = context(&fx, TakeoffData::default(), None);
	let out = tools::call(&mut ctx, "detect", json!({"category": "Door", "symbol_hint": "door swing", "page": 1})).unwrap();
	let found = marks_of(&doc, "Door");
	assert_eq!(found.len(), 2, "{} {found:?}", out.text);
	assert!(iou(found[0], found[1]) > 0.3, "{found:?}");
	std::fs::remove_file(&fx.path).ok();
}

/// The user's sheet (page 7 of the Winnipeg SWRC merged set, a level-2 RCP
/// at 1:50): 18 swing doors in the washroom / Wellness Room / stair area.
/// TAKEOFF_DOOR_PDF=… [TAKEOFF_DOOR_SIDECAR=… TAKEOFF_DOOR_OUT=dir] cargo test -p takeoff-agent --test doors -- --ignored --nocapture
#[test]
#[ignore]
fn real_sheet_swings() {
	let Ok(pdf) = std::env::var("TAKEOFF_DOOR_PDF") else { return };
	let page = 7;
	let region = (0.2, 0.05, 0.5, 0.4);
	let d = takeoff_pdf::Drawing::open(&pdf).unwrap();
	let sizes: Vec<(f64, f64)> = (1..=d.page_count()).map(|p| d.page_size_pt(p).map(|(w, h)| (w as f64, h as f64)).unwrap()).collect();
	let doc = Arc::new(Mutex::new(Document::new(TakeoffData::default(), sizes, "AI")));
	let mut ctx = ToolCtx::new(doc.clone(), d, "test-model", None);
	let t = std::time::Instant::now();
	let out = tools::call(&mut ctx, "detect", json!({"category": "Door", "symbol_hint": "door swing", "page": page, "region": {"x": region.0, "y": region.1, "w": region.2, "h": region.3}})).unwrap();
	println!("{}\n({:?})", out.text, t.elapsed());
	let found: Vec<(f64, f64, f64, f64)> = doc.lock().data.marks.iter().map(|m| (m.x, m.y, m.w, m.h)).collect();
	let inside = |b: &(f64, f64, f64, f64), p: (f64, f64)| p.0 >= b.0 && p.0 <= b.0 + b.2 && p.1 >= b.1 && p.1 <= b.1 + b.3;
	// Hinges checked by eye on a render, including the Wellness Room door the vision sweep missed.
	let hinges = [
		(0.3463, 0.2366), (0.5194, 0.0793), (0.5194, 0.2333), (0.2313, 0.3346), (0.5655, 0.2441), (0.5190, 0.2446), (0.2355, 0.1794), (0.5680, 0.2293), (0.6119, 0.1931),
		(0.4614, 0.1183), (0.4464, 0.1182), (0.4315, 0.1182), (0.4166, 0.1183), (0.4016, 0.1182), (0.3867, 0.1182), (0.3833, 0.0786), (0.3844, 0.1962), (0.3826, 0.2341),
	];
	assert_eq!(found.len(), hinges.len(), "{found:?}");
	for h in hinges {
		assert!(found.iter().any(|b| (b.0 - h.0).abs() < 0.003 || (b.0 + b.2 - h.0).abs() < 0.003), "hinge {h:?} not marked");
	}
	// Where the vision sweep put false marks: stair/wall, a light fixture, the ACT1 tag.
	for p in [(0.268, 0.174), (0.2596, 0.2815), (0.50, 0.127)] {
		assert!(!found.iter().any(|b| inside(b, p)), "{p:?} marked");
	}
	let Ok(dir) = std::env::var("TAKEOFF_DOOR_OUT") else { return };
	// Before (the vision sweep's marks, red) vs after (green), and the scores.
	let before: Vec<(f64, f64, f64, f64)> = std::env::var("TAKEOFF_DOOR_SIDECAR")
		.ok()
		.map(|s| serde_json::from_str::<TakeoffData>(&std::fs::read_to_string(s).unwrap()).unwrap())
		.map(|d| d.marks.iter().filter(|m| m.page == page).map(|m| (m.x, m.y, m.w, m.h)).collect())
		.unwrap_or_default();
	let score = |marks: &[(f64, f64, f64, f64)]| {
		let mut hit = vec![false; found.len()];
		let mut fp = 0;
		for m in marks {
			match (0..found.len()).filter(|&i| !hit[i]).max_by(|&a, &b| iou(*m, found[a]).total_cmp(&iou(*m, found[b]))) {
				Some(i) if iou(*m, found[i]) >= 0.3 => hit[i] = true,
				_ => fp += 1,
			}
		}
		let tp = hit.iter().filter(|h| **h).count();
		(tp, fp, found.len() - tp)
	};
	println!("before (tp, fp, missed): {:?} of {} marks · after: {:?}", score(&before), before.len(), score(&found));
	let r = ctx_render(&pdf, page, region);
	let mut img = r.image;
	let (iw, ih) = (img.width() as f64, img.height() as f64);
	let px = |b: &(f64, f64, f64, f64)| ((b.0 - r.region.x) / r.region.w * iw, (b.1 - r.region.y) / r.region.h * ih, (b.0 + b.2 - r.region.x) / r.region.w * iw, (b.1 + b.3 - r.region.y) / r.region.h * ih);
	for b in &before {
		rect(&mut img, px(b), [230, 50, 40, 255], 2);
	}
	for b in &found {
		rect(&mut img, px(b), [20, 160, 60, 255], 3);
	}
	img.save(format!("{dir}/doors-before-after.png")).unwrap();
}

fn ctx_render(pdf: &str, page: u32, r: (f64, f64, f64, f64)) -> takeoff_pdf::Render {
	takeoff_pdf::Drawing::open(pdf).unwrap().render(page, 100.0, takeoff_pdf::FracRect { x: r.0, y: r.1, w: r.2, h: r.3 }, None).unwrap()
}

fn rect(img: &mut image::RgbaImage, b: (f64, f64, f64, f64), c: [u8; 4], t: i64) {
	let (w, h) = (img.width() as i64, img.height() as i64);
	let mut put = |x: i64, y: i64| {
		if x >= 0 && y >= 0 && x < w && y < h {
			img.put_pixel(x as u32, y as u32, image::Rgba(c));
		}
	};
	let (x0, y0, x1, y1) = (b.0 as i64, b.1 as i64, b.2 as i64, b.3 as i64);
	for k in 0..t {
		for x in x0..=x1 {
			put(x, y0 - k);
			put(x, y1 + k);
		}
		for y in y0..=y1 {
			put(x0 - k, y);
			put(x1 + k, y);
		}
	}
}
