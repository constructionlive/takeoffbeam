//! The Markups list's toolbar stays one row at every window width, with and
//! without a selection: parts shrink to icons, dropdowns and the "⋯" menu
//! instead of wrapping, and every action stays reachable.
//! `cargo test -p takeoff-app --test markups_toolbar` (MARKUPS_SNAP_DIR=dir saves screenshots)

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, Rect};
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use takeoff_app::app::TakeoffApp;
use takeoff_app::settings::Settings;
use takeoff_core::*;

type H = Harness<'static, Option<TakeoffApp>>;

/// A one-page PDF with a frame and a few boxes.
fn make_pdf(path: &Path) {
	let c = "0 0 0 RG 1.5 w 18 18 756 576 re S 0.5 w 60 60 300 200 re S 400 300 300 200 re S\n";
	let objects = [
		"<< /Type /Catalog /Pages 2 0 R >>".to_string(),
		"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
		"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 792 612] /Contents 4 0 R >>".to_string(),
		format!("<< /Length {} >>\nstream\n{c}endstream", c.len()),
	];
	let mut out = String::from("%PDF-1.4\n");
	let mut offsets = Vec::new();
	for (k, o) in objects.iter().enumerate() {
		offsets.push(out.len());
		out.push_str(&format!("{} 0 obj\n{o}\nendobj\n", k + 1));
	}
	let xref = out.len();
	out.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1));
	for off in &offsets {
		out.push_str(&format!("{off:010} 00000 n \n"));
	}
	out.push_str(&format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1));
	std::fs::write(path, out).unwrap();
}

fn harness(width: f32) -> H {
	Harness::builder().with_size(egui::vec2(width, 820.0)).with_pixels_per_point(1.0).with_step_dt(1.0 / 60.0).wgpu().build_ui_state(
		|ui, state: &mut Option<TakeoffApp>| {
			let Some(app) = state.as_mut() else {
				*state = Some(TakeoffApp::new(ui.ctx(), Settings::default()));
				return;
			};
			app.frame(ui);
		},
		None,
	)
}

fn app(h: &mut H) -> &mut TakeoffApp {
	h.state_mut().as_mut().unwrap()
}

fn pump(h: &mut H, n: usize) {
	for _ in 0..n {
		h.step();
	}
}

fn click(h: &mut H, pos: Pos2) {
	h.event(Event::PointerMoved(pos));
	h.step();
	h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
	h.step();
	h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
	pump(h, 6);
}

/// Escape closes a menu (and clears the selection on the canvas, so it comes back).
fn escape(h: &mut H) {
	let selection = app(h).debug_doc().map(|d| d.selection.clone()).unwrap_or_default();
	h.event(Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
	h.event(Event::Key { key: Key::Escape, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE });
	pump(h, 4);
	app(h).debug_doc().unwrap().selection = selection;
	pump(h, 3);
}

/// Open the copy of the drawing and give it a takeoff: counts (some pending) with a
/// note, a space and a custom column.
fn open(h: &mut H, pdf: &Path) {
	pump(h, 2);
	let ctx = h.ctx.clone();
	app(h).open(pdf.to_path_buf(), &ctx);
	let t = Instant::now();
	while !app(h).debug_doc().is_some_and(|d| d.loaded || d.error.is_some()) && t.elapsed() < Duration::from_secs(20) {
		h.step();
		std::thread::sleep(Duration::from_millis(20));
	}
	let d = app(h).debug_doc().expect("the drawing opens");
	d.doc.lock().edit("sample", |t| {
		t.categories.push(Category::new("c1", "Shore post 3m", "#F87171", CategoryKind::Count));
		for k in 0..8 {
			let status = if k >= 5 { MarkStatus::Pending } else { MarkStatus::Confirmed };
			t.marks.push(Mark { id: format!("m{k}"), category_id: Some("c1".into()), page: 1, x: 0.1 + k as f64 * 0.03, y: 0.2, w: 0.012, h: 0.016, source: Source::User, status, tile: None, note: Some("Check spacing on site".into()), fields: None, meta: Default::default() });
		}
		let p = |x: f64, y: f64| Point { x, y };
		t.spaces.push(Space { id: "s1".into(), page: 1, name: "Level 1".into(), color: "#4CC2FF".into(), points: vec![p(0.05, 0.05), p(0.95, 0.05), p(0.95, 0.95), p(0.05, 0.95)], hidden: false, meta: Default::default() });
		t.custom_fields.push(FieldDef { id: "f1".into(), name: "Phase".into() });
	});
	pump(h, 8);
}

/// The toolbar row: every button and text field level with Columns, up to the
/// panel's right edge (the side panel next to it is level with it too).
fn toolbar(h: &H) -> Vec<(String, Rect)> {
	let columns = h.get_by_label("Columns").rect();
	let (y, right) = (columns.center().y, columns.right());
	let mut items: Vec<(String, Rect)> = h.query_all_by_role(egui::accesskit::Role::Button).chain(h.query_all_by_role(egui::accesskit::Role::TextInput)).map(|n| (n.accesskit_node().label().unwrap_or_else(|| "text field".into()), n.rect())).filter(|(_, r)| (r.center().y - y).abs() < 8.0 && r.center().x < right + 40.0).collect();
	items.sort_by(|a, b| a.1.left().total_cmp(&b.1.left()));
	items
}

fn in_row(row: &[(String, Rect)], name: &str) -> Option<Rect> {
	row.iter().find(|(l, _)| l.contains(name)).map(|(_, r)| *r)
}

/// Whether `name` is in the row, or in one of the row's menus (more of it shows once
/// the menu is open: the table may have the same text). "text field" is the filter.
fn reachable(h: &mut H, name: &str) -> bool {
	let row = toolbar(h);
	if in_row(&row, name).is_some() {
		return true;
	}
	let count = |h: &H| if name == "text field" { h.query_all_by_role(egui::accesskit::Role::TextInput).count() } else { h.query_all_by_label_contains(name).count() };
	for opener in ["More", "Export", "Show", "Space", "Filter"] {
		let Some(r) = in_row(&row, opener) else { continue };
		let before = count(h);
		click(h, r.center());
		let found = count(h) > before;
		escape(h);
		if found {
			return true;
		}
	}
	false
}

fn snap(h: &mut H, name: &str) {
	if let Ok(dir) = std::env::var("MARKUPS_SNAP_DIR") {
		pump(h, 3);
		let path = format!("{dir}/{name}.png");
		h.render().expect("render").save(&path).unwrap();
		println!("wrote {path}");
	}
}

#[test]
fn markups_toolbar_is_one_row_at_every_width() {
	let dir = std::env::temp_dir().join(format!("takeoff-markups-toolbar-{}", std::process::id()));
	std::fs::create_dir_all(&dir).unwrap();
	let pdf: PathBuf = dir.join("plan.pdf");
	make_pdf(&pdf);
	for (w, tag) in [(1600.0, "wide"), (1200.0, "medium"), (960.0, "narrow")] {
		for selecting in [false, true] {
			let state = if selecting { "selected" } else { "none" };
			let _ = std::fs::remove_file(takeoff_core::sidecar::sidecar_path(&pdf));
			let mut h = harness(w);
			open(&mut h, &pdf);
			if selecting {
				app(&mut h).debug_doc().unwrap().selection = ["m4", "m5", "m6"].iter().map(|s| s.to_string()).collect();
				pump(&mut h, 6);
			}
			snap(&mut h, &format!("markups-{tag}-{state}"));
			let panel = app(&mut h).debug_doc().unwrap().canvas_rect;
			let row = toolbar(&h);
			let at = format!("{tag} ({w}) {state}");
			// One row, inside the panel, nothing on top of anything else.
			for (k, (a, ra)) in row.iter().enumerate() {
				assert!(ra.left() >= panel.left() - 0.5 && ra.right() <= panel.right() + 0.5, "{at}: '{a}' {ra:?} outside the panel {panel:?}");
				for (b, rb) in &row[k + 1..] {
					assert!(!ra.shrink(0.5).intersects(rb.shrink(0.5)), "{at}: '{a}' {ra:?} overlaps '{b}' {rb:?}");
				}
			}
			assert!(in_row(&row, "Select all (").is_some(), "{at}: Select all in the row: {row:?}");
			// Nothing else of the toolbar sits on a second line under it.
			let columns = in_row(&row, "Columns").unwrap();
			let header = h.get_all_by_label_contains("Page").map(|n| n.rect()).filter(|r| r.top() > columns.bottom() && r.left() < panel.left() + 60.0).fold(f32::INFINITY, |a, r| a.min(r.top()));
			assert!(header - columns.bottom() < 16.0, "{at}: the table starts right under the toolbar ({header} vs {columns:?})");
			if selecting {
				assert!(h.query_all_by_label("3 selected").any(|n| (n.rect().center().y - columns.center().y).abs() < 8.0 && n.rect().left() >= panel.left()), "{at}: the count of selected rows in the row");
				for name in ["Confirm 2", "Delete 3", "Clear selection"] {
					assert!(in_row(&row, name).is_some(), "{at}: '{name}' in the row: {row:?}");
				}
			}
			for name in ["All pages", "This page", "To review", "Level 1", "Summary CSV", "Export CSV", "Excel", "text field"] {
				assert!(reachable(&mut h, name), "{at}: '{name}' reachable");
			}
			// The Columns menu still adds and removes columns.
			click(&mut h, columns.center());
			assert!(h.query_all_by_label("Phase").count() >= 2, "{at}: the custom column in the Columns menu");
			escape(&mut h);
			if w == 960.0 {
				for (opener, name) in [("More", "more"), ("Filter", "filter")] {
					if let Some(r) = in_row(&toolbar(&h), opener) {
						click(&mut h, r.center());
						snap(&mut h, &format!("markups-{tag}-{state}-{name}"));
						escape(&mut h);
					}
				}
				// The actions still act, even when they're icons.
				if selecting {
					let r = in_row(&toolbar(&h), "Confirm 2").unwrap();
					click(&mut h, r.center());
					let pending = app(&mut h).debug_doc().unwrap().doc.lock().data.marks.iter().filter(|m| m.status == MarkStatus::Pending).count();
					assert_eq!(pending, 1, "{at}: Confirm confirms the selected pending marks");
					let row = toolbar(&h);
					let r = in_row(&row, "Clear selection").unwrap_or_else(|| panic!("{at}: Clear after Confirm: {row:?} {:?}", app(&mut h).debug_doc().unwrap().selection));
					click(&mut h, r.center());
					assert!(app(&mut h).debug_doc().unwrap().selection.is_empty(), "{at}: Clear empties the selection");
				}
				let r = in_row(&toolbar(&h), "Select all (").unwrap();
				click(&mut h, r.center());
				assert_eq!(app(&mut h).debug_doc().unwrap().selection.len(), 8, "{at}: Select all takes every row");
				let r = in_row(&toolbar(&h), "Delete 8").expect("Delete in the row");
				click(&mut h, r.center());
				assert!(app(&mut h).debug_doc().unwrap().doc.lock().data.marks.is_empty(), "{at}: Delete removes them");
			}
			if let Some(d) = app(&mut h).debug_doc() {
				d.doc.lock().mark_saved();
			}
		}
	}
	let _ = std::fs::remove_dir_all(&dir);
}
