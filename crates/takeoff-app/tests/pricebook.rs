//! The price book in the UI: the window follows the file the AI writes, and an
//! item is priced from it through its Cost field.
//! `cargo test -p takeoff-app --test pricebook`

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{self, Event, Modifiers, PointerButton, Pos2};
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use takeoff_app::app::TakeoffApp;
use takeoff_app::settings::Settings;
use takeoff_core::pricebook::{self, PriceBook, PriceRow};
use takeoff_core::*;

type H = Harness<'static, Option<TakeoffApp>>;

/// Settings, chats and the sidecar's neighbours go to a temp home, not the
/// user's config folder (same for every test in this process).
fn temp_home() {
	static HOME: std::sync::OnceLock<()> = std::sync::OnceLock::new();
	HOME.get_or_init(|| {
		let home = std::env::temp_dir().join(format!("takeoff-pb-home-{}", std::process::id()));
		std::fs::create_dir_all(&home).unwrap();
		std::env::set_var("HOME", &home);
		std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
		std::env::set_var("APPDATA", home.join("AppData"));
	});
}

/// A small drawing committed with the evals.
fn fixture_pdf() -> PathBuf {
	PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../evals/drawings/symbols.pdf")
}

fn harness(book: PathBuf) -> H {
	temp_home();
	Harness::builder().with_size(egui::vec2(1440.0, 900.0)).with_step_dt(1.0 / 60.0).build_ui_state(
		move |ui, state: &mut Option<TakeoffApp>| {
			let Some(app) = state.as_mut() else {
				let mut a = TakeoffApp::new(ui.ctx(), Settings::default());
				a.debug_pricebook_path(book.clone());
				*state = Some(a);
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
	h.step();
	pump(h, 25);
}

fn row(code: &str, desc: &str, unit: &str, mat: f64, lab: f64) -> PriceRow {
	PriceRow {
		code: Some(code.into()),
		description: desc.into(),
		unit: unit.into(),
		material: Some(mat),
		labor: Some(lab),
		trade: Some("Electrical".into()),
		source: Some("prices.xlsx".into()),
		..Default::default()
	}
}

fn temp_dir(tag: &str) -> PathBuf {
	let d = std::env::temp_dir().join(format!("takeoff-pb-{tag}-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&d);
	std::fs::create_dir_all(&d).unwrap();
	d
}

/// Steps (in real time, the store looks at the file once a second) until `cond`.
fn wait_for(h: &mut H, max: Duration, cond: impl Fn(&H) -> bool) -> bool {
	let t = Instant::now();
	while t.elapsed() < max {
		h.step();
		if cond(h) {
			return true;
		}
		std::thread::sleep(Duration::from_millis(30));
	}
	false
}

fn import(path: &Path, rows: Vec<PriceRow>) -> PriceBook {
	let mut b = pricebook::load(path).unwrap();
	b.upsert(rows);
	pricebook::save(path, &b).unwrap();
	b
}

#[test]
fn window_opens_from_the_file_menu_and_follows_the_file() {
	let dir = temp_dir("window");
	let path = pricebook::path_in(&dir);
	let mut h = harness(path.clone());
	pump(&mut h, 4);

	let file = h.get_by_label("File").rect().center();
	click(&mut h, file);
	let item = h.get_by_label_contains("Price book…").rect().center();
	click(&mut h, item);
	pump(&mut h, 4);
	assert!(h.query_by_label_contains("The price book is empty").is_some(), "empty state");
	assert!(h.query_by_label_contains("Drop a price list here").is_some(), "empty state says how to import");
	assert_eq!(h.query_all_by_label_contains("Import from file…").count(), 2, "import button in the header and the empty state");

	// The AI imports while the window is open.
	import(&path, vec![row("E-100", "Duplex receptacle", "EA", 12.5, 30.0), row("E-200", "EMT conduit 3/4", "LF", 2.0, 4.0)]);
	assert!(wait_for(&mut h, Duration::from_secs(5), |h| h.query_by_label("Duplex receptacle").is_some()), "reloaded after the file changed");
	assert!(h.query_by_label("$42.50").is_some(), "total column");
	assert!(h.query_by_label_contains("2 entries").is_some());

	// Search narrows the list.
	h.ctx.memory_mut(|m| m.request_focus(egui::Id::new("pricebook-search")));
	pump(&mut h, 2);
	h.event(Event::Text("conduit".into()));
	pump(&mut h, 4);
	assert!(h.query_by_label("Duplex receptacle").is_none());
	assert!(h.query_by_label("EMT conduit 3/4").is_some());
	assert!(h.query_by_label_contains("1 of 2 entries").is_some());
	std::fs::remove_dir_all(dir).ok();
}

#[test]
fn item_cost_is_picked_from_the_book_and_updated() {
	let pdf = fixture_pdf();
	let dir = temp_dir("pick");
	let path = pricebook::path_in(&dir);
	import(&path, vec![row("E-100", "Duplex receptacle", "EA", 12.5, 30.0), row("F-1", "Carpet tile", "SF", 3.0, 1.0)]);
	let copy = dir.join("plan.pdf");
	std::fs::copy(&pdf, &copy).unwrap();
	let mut h = harness(path.clone());
	pump(&mut h, 2);
	let ctx = h.ctx.clone();
	app(&mut h).open(copy.clone(), &ctx);
	let t = Instant::now();
	while !app(&mut h).debug_doc().is_some_and(|d| d.loaded) && t.elapsed() < Duration::from_secs(20) {
		h.step();
		std::thread::sleep(Duration::from_millis(20));
	}
	assert!(app(&mut h).debug_doc().is_some_and(|d| d.loaded), "fixture drawing opened");
	app(&mut h).debug_doc().unwrap().doc.lock().edit("t", |t| t.categories.push(Category::new("c9", "Outlets", "#4CC2FF", CategoryKind::Count)));
	app(&mut h).debug_right_tab(0);
	pump(&mut h, 4);

	let dots = h.get_by_label(takeoff_app::icons::ELLIPSIS).rect().center();
	click(&mut h, dots);
	let from = h.get_by_label_contains("From price book…").rect().center();
	click(&mut h, from);
	// A count item: the EA entry first, the SF one under "Other units".
	assert!(h.query_by_label_contains("OTHER UNITS").is_some());
	let pick = h.get_by_label_contains("E-100 · Duplex receptacle").rect().center();
	click(&mut h, pick);
	let cat = |h: &mut H| app(h).debug_doc().unwrap().doc.lock().data.category("c9").cloned().unwrap();
	let c = cat(&mut h);
	let id = pricebook::load(&path).unwrap().entries[0].id.clone();
	assert_eq!(c.unit_cost, Some(42.5));
	assert_eq!(c.chest_item_id.as_deref(), Some(id.as_str()));

	// The book's price changes: the linked item offers to update.
	import(&path, vec![PriceRow { total: Some(50.0), ..row("E-100", "Duplex receptacle", "EA", 12.5, 30.0) }]);
	if h.query_by_label_contains("Mat $12.50").is_none() {
		let dots = h.get_by_label(takeoff_app::icons::ELLIPSIS).rect().center();
		click(&mut h, dots);
	}
	assert!(wait_for(&mut h, Duration::from_secs(5), |h| h.query_by_label_contains("Update to $50.00").is_some()), "update offered");
	let up = h.get_by_label_contains("Update to $50.00").rect().center();
	click(&mut h, up);
	assert_eq!(cat(&mut h).unit_cost, Some(50.0));
	// A click in the menu closes it, like its other buttons.
	if h.query_by_label_contains("Unlink").is_none() {
		let dots = h.get_by_label(takeoff_app::icons::ELLIPSIS).rect().center();
		click(&mut h, dots);
	}
	assert!(h.query_by_label_contains("Update to").is_none(), "price is current");
	let unlink = h.get_by_label_contains("Unlink").rect().center();
	click(&mut h, unlink);
	let c = cat(&mut h);
	assert_eq!((c.unit_cost, c.chest_item_id), (Some(50.0), None));

	// The takeoff list's header opens the price book.
	let book = h.get_by_label("Price book (⇧⌘B)").rect().center();
	click(&mut h, book);
	assert!(h.query_by_label_contains("2 entries").is_some(), "window opened from the Takeoff panel");
	if let Some(d) = app(&mut h).debug_doc() {
		d.doc.lock().mark_saved();
	}
	std::fs::remove_dir_all(dir).ok();
}

#[test]
fn dropped_files_go_to_the_ai_or_the_window_says_why_not() {
	use takeoff_app::pricebook_view::ImportBlocked;
	let dir = temp_dir("seed");
	let path = pricebook::path_in(&dir);
	let list = dir.join("supplier quote.pdf");
	std::fs::write(&list, b"%PDF-1.4").unwrap();
	let mut h = harness(path);
	pump(&mut h, 2);
	// ⇧⌘B opens the window.
	h.event(Event::Key { key: egui::Key::B, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND | Modifiers::SHIFT });
	pump(&mut h, 3);
	assert!(h.query_by_label_contains("The price book is empty").is_some(), "⇧⌘B opens the price book");

	// No drawing open: the chat has nowhere to run, and the window says so.
	app(&mut h).debug_drop_on_pricebook(vec![list.clone()]);
	pump(&mut h, 3);
	assert_eq!(app(&mut h).debug_pricebook_blocked(), Some(ImportBlocked::NoDrawing));
	assert!(h.query_all_by_label_contains("Open a drawing").count() >= 1, "notice in the window");
	assert!(h.query_by_label_contains("Try again").is_some());

	// A drawing, but no model chosen: it says so and offers the AI settings.
	let copy = dir.join("plan.pdf");
	std::fs::copy(fixture_pdf(), &copy).unwrap();
	let ctx = h.ctx.clone();
	app(&mut h).open(copy, &ctx);
	let t = Instant::now();
	while !app(&mut h).debug_doc().is_some_and(|d| d.loaded) && t.elapsed() < Duration::from_secs(20) {
		h.step();
		std::thread::sleep(Duration::from_millis(20));
	}
	app(&mut h).debug_open_pricebook();
	pump(&mut h, 2);
	let again = h.get_by_label_contains("Try again").rect().center();
	click(&mut h, again);
	assert_eq!(app(&mut h).debug_pricebook_blocked(), Some(ImportBlocked::NoModel));
	assert!(h.query_by_label_contains("AI settings…").is_some());
	std::fs::remove_dir_all(dir).ok();
}
