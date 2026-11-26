//! The drawing tab strip: with many long-named drawings open the menus stay put, the
//! tabs scroll sideways and show the part of the name that differs.
//! `cargo test -p takeoff-app --test tabs` (TABS_SNAP_DIR=dir saves a screenshot)

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Event, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use takeoff_app::app::TakeoffApp;
use takeoff_app::settings::Settings;

type H = Harness<'static, Option<TakeoffApp>>;

const SHEETS: [&str; 16] = [
	"S223-R1", "A055-R0", "A700-R1", "A116-R1", "A111-R1", "L2.00-R1", "A000-R1", "A120-R1", "A211-R1", "A222-R1", "A351-R1", "A701-R1", "A702-R1", "A703-R1",
	"A850-R1", "S221-R1",
];
const SRC: &str = "/Users/office/Documents/bird-demo-drawings/winnipeg-swrc";

fn harness(width: f32) -> H {
	Harness::builder().with_size(egui::vec2(width, 800.0)).with_pixels_per_point(1.0).with_step_dt(1.0 / 60.0).wgpu().build_ui_state(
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

/// Copies of the Winnipeg sheets (so the originals never get a sidecar), or None when absent.
fn copies(tag: &str, n: usize) -> Option<Vec<PathBuf>> {
	let dir = std::env::temp_dir().join(format!("takeoff-tabs-{tag}-{}", std::process::id()));
	std::fs::create_dir_all(&dir).unwrap();
	let mut out = Vec::new();
	for s in &SHEETS[..n] {
		let name = format!("63-2025B_Addendum_3-Drawing_{s}.pdf");
		let src = PathBuf::from(SRC).join(&name);
		if !src.exists() {
			eprintln!("{} missing; skipping", src.display());
			return None;
		}
		let dst = dir.join(&name);
		std::fs::copy(&src, &dst).unwrap();
		out.push(dst);
	}
	Some(out)
}

fn open_all(h: &mut H, files: &[PathBuf]) {
	let ctx = h.ctx.clone();
	for f in files {
		app(h).open(f.clone(), &ctx);
		pump(h, 2);
	}
	let t = Instant::now();
	while !app(h).debug_doc().is_some_and(|d| d.loaded || d.error.is_some()) && t.elapsed() < Duration::from_secs(20) {
		h.step();
		std::thread::sleep(Duration::from_millis(20));
	}
	pump(h, 30);
}

fn click(h: &mut H, pos: Pos2) {
	h.event(Event::PointerMoved(pos));
	h.step();
	h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
	h.step();
	h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
	pump(h, 10);
}

#[test]
fn many_long_tabs_keep_the_menus_and_scroll() {
	let Some(files) = copies("many", SHEETS.len()) else { return };
	let w = 1280.0;
	let mut h = harness(w);
	pump(&mut h, 2);
	let menus_on_screen = |h: &H| {
		let brand = h.get_by_label("Takeoff Desk").rect();
		assert!(brand.left() >= 0.0, "brand on screen: {brand:?}");
		for m in ["File", "Edit", "Document", "View", "Help"] {
			let r = h.get_by_label(m).rect();
			assert!(r.left() >= 0.0 && r.right() <= w, "{m} menu on screen: {r:?}");
		}
		let feedback = h.get_by_label_contains("Feedback").rect();
		assert!(feedback.right() <= w + 0.5, "Feedback on screen: {feedback:?}");
		(h.get_by_label("Help").rect().right(), feedback.left())
	};

	// Six long names: the menus stay whole and every tab shows its sheet number.
	open_all(&mut h, &files[..6]);
	let (menus_end, feedback_left) = menus_on_screen(&h);
	if let Ok(d) = std::env::var("TABS_SNAP_DIR") {
		h.render().expect("render").save(format!("{d}/tabs-six.png")).unwrap();
	}
	for s in &SHEETS[..6] {
		let r = h.get_by_label(&format!("…{s}")).rect();
		assert!(r.left() > menus_end && r.right() < feedback_left, "tab {s} visible: {r:?} (menus end {menus_end}, feedback {feedback_left})");
	}

	// Sixteen: still the same menus; the strip scrolls and the newly opened tab is in view.
	open_all(&mut h, &files[6..]);
	let (menus_end, feedback_left) = menus_on_screen(&h);
	let last = h.get_by_label(&format!("…{}", SHEETS[15])).rect();
	assert!(last.left() > menus_end && last.right() <= feedback_left, "active tab visible: {last:?}");
	let first = h.get_by_label("…S223-R1").rect();
	assert!(first.left() < menus_end, "the first tab is scrolled out of the strip: {first:?}");
	if let Ok(d) = std::env::var("TABS_SNAP_DIR") {
		h.render().expect("render").save(format!("{d}/tabs-sixteen-end.png")).unwrap();
	}

	// A vertical wheel over the strip scrolls it sideways back to the first tab.
	let strip = Pos2::new((menus_end + feedback_left) / 2.0, last.center().y);
	h.event(Event::PointerMoved(strip));
	h.step();
	for _ in 0..8 {
		h.event(Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, 400.0), phase: egui::TouchPhase::Move, modifiers: Modifiers::NONE });
		pump(&mut h, 3);
	}
	pump(&mut h, 30);
	let first = h.get_by_label("…S223-R1").rect();
	assert!(first.left() > menus_end, "wheel scrolled back to the first tab: {first:?} (menus end {menus_end})");
	if let Ok(d) = std::env::var("TABS_SNAP_DIR") {
		h.render().expect("render").save(format!("{d}/tabs-sixteen-start.png")).unwrap();
	}

	// Clicking it activates it; File still opens its menu.
	click(&mut h, first.center());
	assert_eq!(app(&mut h).debug_active_path().as_deref(), Some(files[0].as_path()));
	let file = h.get_by_label("File").rect().center();
	click(&mut h, file);
	assert!(h.query_by_label_contains("Open recent").is_some(), "File menu opens");
	let _ = std::fs::remove_dir_all(files[0].parent().unwrap());
}

/// One drawing in a narrow window: the label is shortened in the middle, nothing moves.
#[test]
fn one_tab_in_a_narrow_window() {
	let Some(files) = copies("one", 1) else { return };
	let w = 820.0;
	let mut h = harness(w);
	pump(&mut h, 2);
	open_all(&mut h, &files);
	let file = h.get_by_label("File").rect();
	assert!(file.left() >= 0.0, "File on screen: {file:?}");
	let tab = h.get_all_by_label_contains("S223-R1").map(|n| n.rect()).find(|r| r.center().y < 45.0).expect("the tab");
	assert!(tab.left() > 0.0, "{tab:?}");
	assert!(tab.left() > h.get_by_label("Help").rect().right(), "tab after the menus: {tab:?}");
	assert!(tab.right() <= w, "tab on screen: {tab:?}");
	let close = h
		.get_all_by_label(takeoff_app::icons::X)
		.map(|n| n.rect())
		.find(|r| (r.center().y - tab.center().y).abs() < 6.0)
		.expect("the tab's close button");
	assert!(close.right() <= w && close.left() > tab.right() - 1.0, "close × visible: {close:?}");
	if let Ok(d) = std::env::var("TABS_SNAP_DIR") {
		h.render().expect("render").save(format!("{d}/tabs-one-narrow.png")).unwrap();
	}
	click(&mut h, close.center());
	assert!(app(&mut h).debug_active_path().is_none(), "× closes the drawing");
	let _ = std::fs::remove_dir_all(files[0].parent().unwrap());
}

fn row(h: &H, y: f32) -> Vec<(String, egui::Rect)> {
	h.query_all_by_role(egui::accesskit::Role::Button)
		.map(|n| (n.accesskit_node().label().unwrap_or_default(), n.rect()))
		.filter(|(_, r)| (r.center().y - y).abs() < 8.0)
		.collect()
}

fn no_overlaps(what: &str, w: f32, items: &[(String, egui::Rect)]) {
	for (i, (a, ra)) in items.iter().enumerate() {
		assert!(ra.left() >= -0.5 && ra.right() <= w + 0.5, "{what} at {w}: '{a}' off screen: {ra:?}");
		for (b, rb) in &items[i + 1..] {
			assert!(!ra.shrink(0.5).intersects(rb.shrink(0.5)), "{what} at {w}: '{a}' {ra:?} overlaps '{b}' {rb:?}");
		}
	}
}

/// The window chrome at common widths: menus, tools, Page/Graph, AI, both side panels and
/// the status bar all fit the window and nothing overlaps.
#[test]
fn chrome_fits_common_widths() {
	let Some(files) = copies("widths", 1) else { return };
	for w in [820.0, 1024.0, 1280.0, 1440.0] {
		let mut h = harness(w);
		pump(&mut h, 2);
		open_all(&mut h, &files);
		let file = h.get_by_label("File").rect();
		assert!(file.left() >= 0.0 && file.right() <= w, "File at {w}: {file:?}");
		let ai = h.get_all_by_label_contains("AI").map(|n| n.rect()).find(|r| r.top() < 100.0).expect("AI button");
		let tools = row(&h, ai.center().y);
		assert!(tools.iter().any(|(l, _)| l.contains("Page")), "Page in the tools row at {w}");
		assert!(tools.iter().any(|(l, _)| l.contains("Select")), "Select in the tools row at {w}");
		assert!(tools.len() >= 10, "tools row at {w}: {tools:?}");
		no_overlaps("tools row", w, &tools);
		let last_tool = tools.iter().filter(|(l, _)| !l.contains("AI") && !l.contains("Page") && !l.contains("Graph")).map(|(_, r)| *r).fold(egui::Rect::NOTHING, |a, b| if b.right() > a.right() { b } else { a });
		let page = tools.iter().find(|(l, _)| l.contains("Page")).unwrap().1;
		assert!(last_tool.right() < page.left(), "last tool {last_tool:?} left of Page {page:?} at {w}");
		let takeoff = h.get_all_by_label_contains("Takeoff").map(|n| n.rect()).find(|r| r.top() > 90.0 && r.left() > w / 2.0).expect("right panel's Takeoff tab");
		let tabs = row(&h, takeoff.center().y);
		no_overlaps("right panel tabs", w, &tabs);
		let calibrate = h.get_all_by_label_contains("Calibrate").map(|n| n.rect()).find(|r| r.top() > 100.0).expect("Calibrate in the right panel");
		assert!(calibrate.right() <= w, "right panel inside the window at {w}: {calibrate:?}");
		let status = row(&h, 800.0 - 15.0);
		no_overlaps("status bar", w, &status);
		// The page counts may drop out in a narrow window, but never overlap.
		if let Some(counts) = h.query_all_by_label_contains(" · ").map(|n| n.rect()).find(|r| r.center().y > 800.0 - 30.0) {
			assert!(counts.right() <= w, "counts at {w}: {counts:?}");
			for (l, r) in &status {
				assert!(!r.intersects(counts.shrink(0.5)), "status '{l}' {r:?} overlaps the counts {counts:?} at {w}");
			}
		} else {
			assert!(w < 1000.0, "page counts shown at {w}");
		}
		// The overflow menu, when there is one, opens and picks a tool.
		if let Some((_, more)) = tools.iter().find(|(l, _)| l == "More tools") {
			click(&mut h, more.center());
			let item = h.get_by_label_contains("Cloud").rect();
			click(&mut h, item.center());
			assert_eq!(app(&mut h).debug_canvas().tool.label(), "Cloud", "picked from More tools at {w}");
		}
		if let Ok(d) = std::env::var("TABS_SNAP_DIR") {
			pump(&mut h, 3);
			h.render().expect("render").save(format!("{d}/chrome-{w}.png")).unwrap();
		}
	}
	let _ = std::fs::remove_dir_all(files[0].parent().unwrap());
}
