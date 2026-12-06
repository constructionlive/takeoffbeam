//! The markups table scrolls sideways when its columns are wider than the panel.
//! Renders PNGs for visual review:
//! `SNAP_DIR=/tmp/snaps SNAP_PDF=plan.pdf cargo test -p takeoff-app --test markups_scroll -- --ignored --nocapture`

use std::time::{Duration, Instant};

use eframe::egui;
use egui_kittest::Harness;
use takeoff_app::app::TakeoffApp;
use takeoff_app::settings::Settings;
use takeoff_core::*;

fn save(h: &mut Harness<'static, Option<TakeoffApp>>, name: &str) {
	let dir = std::env::var("SNAP_DIR").unwrap_or_else(|_| std::env::temp_dir().display().to_string());
	let img = h.render().expect("render");
	let path = format!("{dir}/{name}.png");
	img.save(&path).unwrap();
	println!("wrote {path}");
}

#[test]
#[ignore]
fn markups_table_scrolls_sideways() {
	let pdf = std::env::var("SNAP_PDF").unwrap_or_else(|_| "/Users/office/Downloads/drawing.pdf".into());
	let mut h = Harness::builder().with_size(egui::vec2(1100.0, 960.0)).with_pixels_per_point(1.0).wgpu().build_ui_state(
		move |ui, state: &mut Option<TakeoffApp>| {
			let Some(app) = state.as_mut() else {
				*state = Some(TakeoffApp::new(ui.ctx(), Settings::default()));
				return;
			};
			app.frame(ui);
		},
		None,
	);
	h.run_steps(4);
	let ctx = h.ctx.clone();
	h.state_mut().as_mut().unwrap().open(pdf.into(), &ctx);
	let t = Instant::now();
	while !h.state_mut().as_mut().unwrap().debug_doc().is_some_and(|d| d.loaded && d.base.contains_key(&d.page)) && t.elapsed() < Duration::from_secs(20) {
		h.step();
		std::thread::sleep(Duration::from_millis(30));
	}
	if let Some(d) = h.state_mut().as_mut().unwrap().debug_doc() {
		let _ = std::fs::remove_file(takeoff_core::sidecar::sidecar_path(&d.path));
		d.doc.lock().edit("sample", |t| {
			t.categories.push(Category::new("c1", "Shore post 3m", "#F87171", CategoryKind::Count));
			for k in 0..12 {
				t.marks.push(Mark { id: format!("m{k}"), category_id: Some("c1".into()), page: 1, x: 0.1 + k as f64 * 0.02, y: 0.1, w: 0.012, h: 0.016, source: Source::User, status: MarkStatus::Confirmed, tile: None, note: Some("Check spacing on site".into()), fields: None, meta: Default::default() });
			}
			t.custom_fields.push(FieldDef { id: "f1".into(), name: "Phase".into() });
		});
	}
	h.run_steps(6);
	save(&mut h, "markups-scroll-left");
	// Shift + wheel over the table scrolls it sideways.
	let at = egui::pos2(500.0, 880.0);
	h.event(egui::Event::PointerMoved(at));
	for _ in 0..20 {
		h.event(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(-80.0, 0.0), modifiers: egui::Modifiers::NONE, phase: egui::TouchPhase::Move });
		h.step();
	}
	h.run_steps(10);
	save(&mut h, "markups-scroll-right");
	if let Some(d) = h.state_mut().as_mut().unwrap().debug_doc() {
		let _ = std::fs::remove_file(takeoff_core::sidecar::sidecar_path(&d.path));
		d.doc.lock().mark_saved();
	}
}
