//! Waste and the estimate in the Takeoff panel: an item's order quantity, and
//! the footer's sell price with contingency, overhead, profit and tax.
//! `cargo test -p takeoff-app --test estimate`

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, accesskit::Role, Event, Key, Modifiers, PointerButton, Pos2};
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use takeoff_app::app::TakeoffApp;
use takeoff_app::settings::Settings;
use takeoff_core::*;

type H = Harness<'static, Option<TakeoffApp>>;

/// Settings and the price book go to a temp home, not the user's config folder.
fn temp_home() {
	static HOME: std::sync::OnceLock<()> = std::sync::OnceLock::new();
	HOME.get_or_init(|| {
		let home = std::env::temp_dir().join(format!("takeoff-est-home-{}", std::process::id()));
		std::fs::create_dir_all(&home).unwrap();
		std::env::set_var("HOME", &home);
		std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
		std::env::set_var("APPDATA", home.join("AppData"));
	});
}

fn temp_dir(tag: &str) -> PathBuf {
	let d = std::env::temp_dir().join(format!("takeoff-est-{tag}-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&d);
	std::fs::create_dir_all(&d).unwrap();
	d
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
	pump(h, 10);
}

fn key(h: &mut H, key: Key, modifiers: Modifiers) {
	h.event(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
	h.event(Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers });
	pump(h, 3);
}

/// Opens a copy of a drawing committed with the evals, with one count item:
/// 10 marks at $10 each.
fn open_with_item(dir: &std::path::Path) -> H {
	let copy = dir.join("plan.pdf");
	std::fs::copy(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../evals/drawings/symbols.pdf"), &copy).unwrap();
	let mut h = harness(dir.join("book"));
	pump(&mut h, 2);
	let ctx = h.ctx.clone();
	app(&mut h).open(copy, &ctx);
	let t = Instant::now();
	while !app(&mut h).debug_doc().is_some_and(|d| d.loaded) && t.elapsed() < Duration::from_secs(20) {
		h.step();
		std::thread::sleep(Duration::from_millis(20));
	}
	assert!(app(&mut h).debug_doc().is_some_and(|d| d.loaded), "fixture drawing opened");
	app(&mut h).debug_doc().unwrap().doc.lock().edit("t", |t| {
		let mut c = Category::new("c1", "Outlets", "#4CC2FF", CategoryKind::Count);
		c.unit_cost = Some(10.0);
		t.categories.push(c);
		for k in 0..10 {
			let (x, y) = (0.1 + k as f64 * 0.02, 0.2);
			t.marks.push(Mark {
				id: format!("m{k}"),
				category_id: Some("c1".into()),
				page: 1,
				x,
				y,
				w: 0.012,
				h: 0.016,
				source: Source::User,
				status: MarkStatus::Confirmed,
				tile: None,
				note: None,
				fields: None,
				meta: Default::default(),
			});
		}
	});
	app(&mut h).debug_right_tab(0);
	pump(&mut h, 4);
	h
}

fn data(h: &mut H) -> TakeoffData {
	app(h).debug_doc().unwrap().doc.lock().data.clone()
}

fn done(h: &mut H, dir: PathBuf) {
	if let Some(d) = app(h).debug_doc() {
		d.doc.lock().mark_saved();
	}
	std::fs::remove_dir_all(dir).ok();
}

#[test]
fn waste_shows_the_order_quantity_and_markups_the_sell_price() {
	let dir = temp_dir("sell");
	let mut h = open_with_item(&dir);
	assert!(h.query_by_label("Estimated cost").is_some(), "no markups: the plain cost");
	assert_eq!(h.query_all_by_label("$100.00").count(), 2, "item row and footer");
	assert!(h.query_by_label_contains("waste →").is_none(), "no waste line without waste");

	app(&mut h).debug_doc().unwrap().doc.lock().edit("Item waste", |t| t.categories[0].waste_pct = Some(10.0));
	pump(&mut h, 3);
	assert!(h.query_by_label("+10% waste → 11 ea").is_some(), "order quantity on the item row");
	assert_eq!(h.query_all_by_label("$110.00").count(), 2, "cost priced on the order quantity");

	app(&mut h).debug_doc().unwrap().doc.lock().edit("Estimate", |t| {
		t.estimate = EstimateSettings { contingency_pct: 5.0, overhead_pct: 10.0, profit_pct: 10.0, tax_pct: 8.0 };
	});
	pump(&mut h, 3);
	let undo_depth = |h: &mut H| app(h).debug_doc().unwrap().doc.lock().undo_label().map(String::from);
	let before = undo_depth(&mut h);
	// 110 → +5% 115.50 → +10% 127.05 → +10% 139.755 → +8% tax 150.94
	assert!(h.query_by_label("Sell price").is_some(), "collapsed footer shows the sell price");
	assert!(h.query_by_label("$150.94").is_some());
	assert!(h.query_by_label("Subtotal").is_none(), "collapsed");
	assert!(h.query_by_label("Estimated cost").is_none());

	let head = h.get_by_label("Sell price").rect().center();
	click(&mut h, head);
	assert!(h.query_by_label("Estimate").is_some(), "expanded");
	// Out-of-range values (from the AI or a hand-edited file) aren't rewritten by drawing the fields.
	app(&mut h).debug_doc().unwrap().doc.lock().edit("Estimate", |t| t.estimate.contingency_pct = 1500.0);
	pump(&mut h, 3);
	assert_eq!(data(&mut h).estimate.contingency_pct, 1500.0, "not clamped on display");
	assert!(!app(&mut h).debug_doc().unwrap().doc.lock().undo_label().is_some_and(|l| l.starts_with("Estimate ")), "no edit from drawing");
	app(&mut h).debug_doc().unwrap().doc.lock().undo();
	pump(&mut h, 3);
	assert_eq!(undo_depth(&mut h), before);
	for (label, amount) in
		[("Subtotal", "$110.00"), ("Contingency", "$5.50"), ("Overhead", "$11.55"), ("Profit", "$12.71"), ("Tax", "$11.18"), ("Sell price", "$150.94")]
	{
		assert!(h.query_by_label(label).is_some(), "{label} row");
		assert!(h.query_all_by_label(amount).count() >= 1, "{label} = {amount}");
	}
	let e = list::estimate(&app(&mut h).debug_doc().unwrap().doc.lock());
	let line = format!("Markup {:.1}% · Margin {:.1}%", e.markup_pct.unwrap(), e.margin_pct.unwrap());
	assert!(h.query_by_label(&line).is_some(), "{line}");
	assert!((e.markup_pct.unwrap() - 27.05).abs() < 0.01 && (e.margin_pct.unwrap() - 21.29).abs() < 0.01);

	// Edit Tax in the panel: type 0 into its % field. One undo step.
	let fields: Vec<Pos2> = h.query_all_by_role(Role::SpinButton).filter(|n| n.value().is_some_and(|v| v.ends_with('%'))).map(|n| n.rect().center()).collect();
	assert_eq!(fields.len(), 4, "contingency, overhead, profit and tax");
	let tax = *fields.iter().max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
	click(&mut h, tax);
	key(&mut h, Key::A, Modifiers::COMMAND);
	h.event(Event::Text("0".into()));
	pump(&mut h, 2);
	key(&mut h, Key::Enter, Modifiers::NONE);
	assert_eq!(data(&mut h).estimate.tax_pct, 0.0);
	assert_eq!(data(&mut h).estimate.profit_pct, 10.0, "others unchanged");
	// 139.755 in binary rounds to $139.75.
	let sell = format!("${:.2}", list::estimate(&app(&mut h).debug_doc().unwrap().doc.lock()).sell);
	assert!(sell.starts_with("$139.7"), "{sell}");
	assert!(h.query_by_label(&sell).is_some(), "sell without tax");
	assert_eq!(app(&mut h).debug_doc().unwrap().doc.lock().undo_label(), Some("Estimate tax"));
	app(&mut h).debug_doc().unwrap().doc.lock().undo();
	assert_eq!(data(&mut h).estimate.tax_pct, 8.0, "typing is one undo step");
	app(&mut h).debug_doc().unwrap().doc.lock().redo();
	pump(&mut h, 3);

	// Collapsing keeps the sell price in the footer.
	let head = h.get_by_label("Estimate").rect().center();
	click(&mut h, head);
	assert!(h.query_by_label("Subtotal").is_none());
	assert!(h.query_by_label("Sell price").is_some() && h.query_by_label(&sell).is_some());
	done(&mut h, dir);
}

#[test]
fn waste_is_set_in_the_item_menu() {
	let dir = temp_dir("waste");
	let mut h = open_with_item(&dir);
	let dots = h.get_by_label(takeoff_app::icons::ELLIPSIS).rect().center();
	click(&mut h, dots);
	assert!(h.query_by_label("Waste").is_some(), "Waste next to Cost");
	// The menu's fields: Cost, then Waste, top to bottom.
	let mut fields: Vec<Pos2> = h.query_all_by_role(Role::SpinButton).map(|n| n.rect().center()).collect();
	fields.sort_by(|a, b| a.y.total_cmp(&b.y));
	let waste = h.get_by_label("Waste").rect().center();
	let field = *fields.iter().find(|f| (f.y - waste.y).abs() < 6.0).expect("a % field on the Waste row");
	click(&mut h, field);
	key(&mut h, Key::A, Modifiers::COMMAND);
	h.event(Event::Text("15".into()));
	pump(&mut h, 2);
	key(&mut h, Key::Enter, Modifiers::NONE);
	let d = data(&mut h);
	assert_eq!(d.categories[0].waste_pct, Some(15.0));
	assert_eq!(d.categories[0].unit_cost, Some(10.0), "cost untouched");
	assert_eq!(app(&mut h).debug_doc().unwrap().doc.lock().undo_label(), Some("Item waste"));
	app(&mut h).debug_doc().unwrap().doc.lock().undo();
	assert_eq!(data(&mut h).categories[0].waste_pct, None, "typing \"15\" is one undo step, not 1 then 15");
	app(&mut h).debug_doc().unwrap().doc.lock().redo();
	pump(&mut h, 3);
	assert!(h.query_by_label("order 12 ea").is_some(), "order qty beside the field");
	key(&mut h, Key::Escape, Modifiers::NONE);
	pump(&mut h, 3);
	assert!(h.query_by_label("+15% waste → 12 ea").is_some(), "order qty on the item row");
	done(&mut h, dir);
}
