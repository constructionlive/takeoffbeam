//! Several drawings open and render at once (one render worker per tab, plus
//! the AI's own copy) must not break pdfium for the rest of the process.
//!
//! Regression: pdfium-render 0.9.4's `thread_safe` feature left ~190 calls
//! unlocked (page size, render, text, labels, bookmarks…). Two workers reading
//! page sizes while a third loaded a file corrupted pdfium's global state, and
//! every later load failed with `FormatError` until restart.
//! `TAKEOFF_REAL_PDF=… cargo test -p takeoff-pdf --test concurrent_open` also
//! runs it on a large real drawing.

use std::path::{Path, PathBuf};

use pdfium_render::prelude::*;
use takeoff_pdf::{pdfium, Drawing, FracRect};

fn fixture() -> PathBuf {
	PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../evals/drawings/symbols.pdf")
}

/// A many-page PDF, so page sizes and renders make pdfium parse objects
/// from the file lazily (where the race showed).
fn many_pages(path: &Path) {
	let mut doc = pdfium().unwrap().create_new_pdf().unwrap();
	let font = doc.fonts_mut().helvetica();
	for i in 0..300 {
		let mut page = doc.pages_mut().create_page_at_end(PdfPagePaperSize::a3().landscape()).unwrap();
		let text = PdfPageTextObject::new(&doc, format!("Sheet A-{i:03}"), font, PdfPoints::new(24.0)).unwrap();
		page.objects_mut().add_text_object(text).unwrap();
		let mut path = PdfPagePathObject::new(&doc, PdfPoints::new(50.0), PdfPoints::new(50.0), Some(PdfColor::BLACK), Some(PdfPoints::new(1.0)), None).unwrap();
		for k in 0..40 {
			path.line_to(PdfPoints::new(50.0 + 20.0 * k as f32), PdfPoints::new(400.0 + if k % 2 == 0 { 100.0 } else { 0.0 })).unwrap();
		}
		page.objects_mut().add_path_object(path).unwrap();
	}
	doc.save_to_file(path).unwrap();
}

/// What a render worker does right after opening: describe, then render.
fn work(path: PathBuf) -> Result<(), String> {
	let d = Drawing::open(&path).map_err(|e| e.to_string())?;
	let n = d.page_count();
	for p in 1..=n {
		d.page_size_pt(p).map_err(|e| format!("page {p} size: {e}"))?;
	}
	for p in 1..=n.min(4) {
		let _ = d.page_label(p);
	}
	let _ = d.outline();
	for p in 1..=n.min(4) {
		d.render(p, 30.0, FracRect::FULL, Some(256)).map_err(|e| e.to_string())?;
	}
	Ok(())
}

fn check(src: &Path, dir: &Path, tag: &str) {
	let copies: Vec<PathBuf> = (0..4)
		.map(|i| {
			let p = dir.join(format!("{tag}-{i}.pdf"));
			std::fs::copy(src, &p).unwrap();
			p
		})
		.collect();
	for round in 0..5 {
		let threads: Vec<_> = copies.iter().map(|p| {
			let p = p.clone();
			std::thread::spawn(move || work(p))
		}).collect();
		for t in threads {
			t.join().unwrap().unwrap_or_else(|e| panic!("{tag} round {round}: {e}"));
		}
		// Everything above is closed now; pdfium must still open files.
		Drawing::open(fixture()).unwrap_or_else(|e| panic!("{tag} round {round}: fresh open after concurrent work: {e}"));
	}
}

#[test]
fn concurrent_workers_leave_pdfium_usable() {
	let dir = std::env::temp_dir().join(format!("takeoff-concurrent-{}", std::process::id()));
	std::fs::create_dir_all(&dir).unwrap();
	let big = dir.join("many.pdf");
	many_pages(&big);
	check(&big, &dir, "many");
	check(&fixture(), &dir, "fixture");
	if let Some(real) = std::env::var_os("TAKEOFF_REAL_PDF").map(PathBuf::from).filter(|p| p.exists()) {
		check(&real, &dir, "real");
	}
	let _ = std::fs::remove_dir_all(&dir);
}
