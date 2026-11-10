//! The price book in the app: a store that follows the file on disk (the AI
//! agent imports into it from its own thread or process), the read-only
//! Price book window, and the picker the item Cost field uses.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, RichText, ScrollArea};
use egui_extras::{Column, TableBuilder};
use takeoff_core::pricebook::{self, PriceBook, PriceEntry};
use takeoff_core::CategoryKind;

use crate::icons as i;
use crate::theme::{self, Palette};
use crate::widgets;

/// How often a visible view looks at the file's modification time.
pub const CHECK_EVERY: Duration = Duration::from_secs(1);

/// What identifies a version of the file without reading it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
	modified: Option<SystemTime>,
	len: u64,
}

/// `None` when the file does not exist (or can't be stat'ed).
pub fn file_stamp(path: &Path) -> Option<FileStamp> {
	let m = std::fs::metadata(path).ok()?;
	Some(FileStamp { modified: m.modified().ok(), len: m.len() })
}

/// The price book as last read from disk. Cheap to ask for every frame:
/// the disk is looked at no more than once per [`CHECK_EVERY`] unless forced,
/// and the file is only re-read when its stamp changed.
pub struct PriceBookStore {
	path: PathBuf,
	/// Stamp of what `book` was read from; `None` before the first read and
	/// when there is no file.
	stamp: Option<FileStamp>,
	read_once: bool,
	checked: Option<Instant>,
	book: PriceBook,
	/// Bumped whenever `book` changes, so views can cache searches.
	generation: u64,
	/// Why the last read failed (the previous book is kept).
	pub error: Option<String>,
}

impl Default for PriceBookStore {
	fn default() -> Self {
		Self::new(pricebook::path_in(&crate::settings::config_dir()))
	}
}

impl PriceBookStore {
	pub fn new(path: PathBuf) -> Self {
		Self { path, stamp: None, read_once: false, checked: None, book: PriceBook::default(), generation: 0, error: None }
	}

	pub fn path(&self) -> &Path {
		&self.path
	}

	pub fn book(&self) -> &PriceBook {
		&self.book
	}

	pub fn generation(&self) -> u64 {
		self.generation
	}

	/// Re-reads the file if it changed since the last read. Without `force`, the
	/// disk is checked at most once per [`CHECK_EVERY`]. True if the book was
	/// re-read.
	pub fn refresh(&mut self, force: bool) -> bool {
		let now = Instant::now();
		if !force && self.read_once && self.checked.is_some_and(|t| now.duration_since(t) < CHECK_EVERY) {
			return false;
		}
		self.checked = Some(now);
		let stamp = file_stamp(&self.path);
		if self.read_once && stamp == self.stamp {
			return false;
		}
		self.read_once = true;
		self.stamp = stamp;
		match pricebook::load(&self.path) {
			Ok(b) => {
				self.book = b;
				self.error = None;
			}
			// Keep showing the last good book; the next change is read again.
			Err(e) => self.error = Some(e.to_string()),
		}
		self.generation += 1;
		true
	}

	/// Deletes an entry from the file as it is on disk now, under the price
	/// book's file lock (so a concurrent import isn't undone), then re-reads it.
	pub fn delete(&mut self, id: &str) -> Result<(), String> {
		let r = pricebook::update(&self.path, |b| b.remove(id)).map(|_| ()).map_err(|e| e.to_string());
		self.refresh(true);
		r
	}
}

pub fn money(v: f64) -> String {
	format!("${}", takeoff_core::units::group_thousands(&format!("{v:.2}")))
}

fn opt_money(v: Option<f64>) -> String {
	v.map(money).unwrap_or_default()
}

/// "E-100 · Duplex receptacle" (or just the description).
pub fn entry_title(e: &PriceEntry) -> String {
	match e.code.as_deref() {
		Some(c) => format!("{c} · {}", e.description),
		None => e.description.clone(),
	}
}

/// "Mat $12.50 · Lab $30.00 · per EA".
pub fn entry_breakdown(e: &PriceEntry) -> String {
	let mut parts = Vec::new();
	if let Some(m) = e.material {
		parts.push(format!("Mat {}", money(m)));
	}
	if let Some(l) = e.labor {
		parts.push(format!("Lab {}", money(l)));
	}
	parts.push(if e.unit.is_empty() { "per unit".into() } else { format!("per {}", e.unit) });
	parts.join(" · ")
}

pub const EMPTY_HINT: &str = "Import unit prices from Excel or CSV by asking the AI (⌘J), e.g. “import prices from ~/Downloads/prices.xlsx”. You can also attach the spreadsheet to your message.";

// ── Window ──────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortBy {
	Relevance,
	Code,
	Description,
	Unit,
	Material,
	Labor,
	Total,
	Trade,
	Source,
	Imported,
}

/// The read-only Price book window (search, sort, delete).
pub struct PriceBookWindow {
	pub open: bool,
	just_opened: bool,
	query: String,
	sort: SortBy,
	ascending: bool,
	/// Indices into the book's entries, for (query, sort, generation).
	shown: Vec<usize>,
	shown_for: Option<(String, SortBy, bool, u64)>,
}

impl Default for PriceBookWindow {
	fn default() -> Self {
		Self { open: false, just_opened: false, query: String::new(), sort: SortBy::Relevance, ascending: true, shown: Vec::new(), shown_for: None }
	}
}

impl PriceBookWindow {
	pub fn show(&mut self) {
		self.open = true;
		self.just_opened = true;
	}

	fn update_shown(&mut self, store: &PriceBookStore) {
		let key = (self.query.clone(), self.sort, self.ascending, store.generation());
		if self.shown_for.as_ref() == Some(&key) {
			return;
		}
		let book = store.book();
		let index: HashMap<&str, usize> = book.entries.iter().enumerate().map(|(k, e)| (e.id.as_str(), k)).collect();
		let mut shown: Vec<usize> = book.find(&self.query).into_iter().filter_map(|e| index.get(e.id.as_str()).copied()).collect();
		let es = &book.entries;
		let text = |s: &Option<String>| s.as_deref().unwrap_or("").to_lowercase();
		let num = |v: Option<f64>| v.unwrap_or(f64::NEG_INFINITY);
		match self.sort {
			SortBy::Relevance => {}
			SortBy::Code => shown.sort_by_cached_key(|&k| text(&es[k].code)),
			SortBy::Description => shown.sort_by_cached_key(|&k| es[k].description.to_lowercase()),
			SortBy::Unit => shown.sort_by_cached_key(|&k| pricebook::canonical_unit(&es[k].unit)),
			SortBy::Trade => shown.sort_by_cached_key(|&k| text(&es[k].trade)),
			SortBy::Source => shown.sort_by_cached_key(|&k| text(&es[k].source)),
			SortBy::Imported => shown.sort_by(|&a, &b| es[a].imported.cmp(&es[b].imported)),
			SortBy::Material => shown.sort_by(|&a, &b| num(es[a].material).total_cmp(&num(es[b].material))),
			SortBy::Labor => shown.sort_by(|&a, &b| num(es[a].labor).total_cmp(&num(es[b].labor))),
			SortBy::Total => shown.sort_by(|&a, &b| es[a].total.total_cmp(&es[b].total)),
		}
		if !self.ascending && self.sort != SortBy::Relevance {
			shown.reverse();
		}
		self.shown = shown;
		self.shown_for = Some(key);
	}

	/// The window, when open. Returns an error message to show, if any.
	pub fn ui(&mut self, ctx: &egui::Context, store: &mut PriceBookStore, p: &Palette) -> Option<String> {
		if !self.open {
			return None;
		}
		// Just opened: look at the file now, not up to a second later.
		store.refresh(std::mem::take(&mut self.just_opened));
		// Keep looking at the file while the window is up, even without input.
		ctx.request_repaint_after(CHECK_EVERY);
		self.update_shown(store);
		let mut open = self.open;
		let mut delete = None;
		egui::Window::new(RichText::new(format!("{}  Price book", i::BOOK_OPEN)).font(theme::semibold(14.0)))
			.id(egui::Id::new("pricebook-window"))
			.open(&mut open)
			.default_size([960.0, 560.0])
			.min_width(560.0)
			.min_height(260.0)
			.resizable(true)
			.collapsible(false)
			.show(ctx, |ui| {
				let total = store.book().entries.len();
				ui.horizontal(|ui| {
					ui.label(RichText::new(i::SEARCH).font(theme::icon_font(14.0)).color(p.text2));
					ui.add(
						egui::TextEdit::singleline(&mut self.query)
							.hint_text("Search code, description, trade, supplier")
							.desired_width(320.0)
							.id(egui::Id::new("pricebook-search")),
					);
					let n = self.shown.len();
					widgets::hint(ui, p, &if n == total { format!("{total} entries") } else { format!("{n} of {total} entries") });
					ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
						if widgets::icon_button(ui, p, i::FOLDER_OPEN, "Show the price book file", false).clicked() {
							let dir = store.path().parent().map(Path::to_path_buf).unwrap_or_default();
							let _ = open::that(dir);
						}
						if !store.book().updated.is_empty() {
							widgets::hint(ui, p, &format!("Updated {}", short_date(&store.book().updated)));
						}
					});
				});
				if let Some(e) = &store.error {
					ui.label(RichText::new(format!("{}  Couldn't read the price book: {e}", i::CIRCLE_ALERT)).size(12.0).color(p.danger));
				}
				ui.add_space(4.0);
				if total == 0 {
					widgets::empty_state(ui, p, i::BOOK_OPEN, "The price book is empty", EMPTY_HINT);
					return;
				}
				if self.shown.is_empty() {
					widgets::hint(ui, p, "No entries match.");
					return;
				}
				delete = self.table(ui, store.book(), p);
			});
		self.open = open;
		delete.and_then(|id| store.delete(&id).err()).map(|e| format!("Couldn't delete the entry: {e}"))
	}

	fn table(&mut self, ui: &mut egui::Ui, book: &PriceBook, p: &Palette) -> Option<String> {
		let mut delete = None;
		let (mut sort, mut ascending) = (self.sort, self.ascending);
		let mut sort_header = |ui: &mut egui::Ui, label: &str, by: SortBy| {
			let arrow = if sort == by {
				if ascending {
					format!(" {}", i::ARROW_UP)
				} else {
					format!(" {}", i::ARROW_DOWN)
				}
			} else {
				String::new()
			};
			if ui.add(egui::Button::new(RichText::new(format!("{label}{arrow}")).font(theme::semibold(11.5)).color(p.text2)).frame(false)).clicked() {
				if sort == by {
					ascending = !ascending;
				} else {
					sort = by;
					ascending = true;
				}
			}
		};
		ui.style_mut().interaction.selectable_labels = false;
		let right = egui::Layout::right_to_left(egui::Align::Center);
		TableBuilder::new(ui)
			.striped(true)
			.resizable(true)
			.sense(egui::Sense::click())
			.cell_layout(egui::Layout::left_to_right(egui::Align::Center))
			.column(Column::initial(90.0).at_least(40.0))
			.column(Column::initial(280.0).at_least(100.0))
			.column(Column::initial(50.0).at_least(36.0))
			.columns(Column::initial(80.0).at_least(50.0), 3)
			.column(Column::initial(110.0).at_least(50.0))
			.column(Column::initial(120.0).at_least(50.0))
			.column(Column::remainder().at_least(80.0))
			.min_scrolled_height(0.0)
			.header(22.0, |mut h| {
				h.col(|ui| sort_header(ui, "Code", SortBy::Code));
				h.col(|ui| sort_header(ui, "Description", SortBy::Description));
				h.col(|ui| sort_header(ui, "Unit", SortBy::Unit));
				h.col(|ui| sort_header(ui, "Material", SortBy::Material));
				h.col(|ui| sort_header(ui, "Labor", SortBy::Labor));
				h.col(|ui| sort_header(ui, "Total", SortBy::Total));
				h.col(|ui| sort_header(ui, "Trade", SortBy::Trade));
				h.col(|ui| sort_header(ui, "Source", SortBy::Source));
				h.col(|ui| sort_header(ui, "Imported", SortBy::Imported));
			})
			.body(|body| {
				body.rows(24.0, self.shown.len(), |mut row| {
					let e = &book.entries[self.shown[row.index()]];
					let cell = |s: &str| RichText::new(s.to_string()).size(12.0);
					row.col(|ui| {
						ui.add(egui::Label::new(cell(e.code.as_deref().unwrap_or("")).color(p.text2)).truncate());
					});
					row.col(|ui| {
						ui.add(egui::Label::new(cell(&e.description).color(p.text)).truncate());
					});
					row.col(|ui| {
						ui.label(cell(&e.unit).color(p.text2));
					});
					row.col(|ui| {
						ui.with_layout(right, |ui| ui.label(cell(&opt_money(e.material)).color(p.text2)));
					});
					row.col(|ui| {
						ui.with_layout(right, |ui| ui.label(cell(&opt_money(e.labor)).color(p.text2)));
					});
					row.col(|ui| {
						ui.with_layout(right, |ui| ui.label(RichText::new(money(e.total)).font(theme::semibold(12.0)).color(p.text)));
					});
					row.col(|ui| {
						ui.add(egui::Label::new(cell(e.trade.as_deref().unwrap_or("")).color(p.text2)).truncate());
					});
					row.col(|ui| {
						ui.add(egui::Label::new(cell(e.source.as_deref().unwrap_or("")).color(p.text2)).truncate());
					});
					row.col(|ui| {
						ui.label(cell(&short_date(&e.imported)).color(p.text2));
					});
					let mut tip = entry_title(e);
					for (k, v) in [("Supplier", &e.supplier), ("Notes", &e.notes)] {
						if let Some(v) = v {
							tip.push_str(&format!("\n{k}: {v}"));
						}
					}
					row.response().on_hover_text(tip).context_menu(|ui| {
						if ui.button(RichText::new(format!("{}  Delete", i::TRASH_2)).color(p.danger)).clicked() {
							delete = Some(e.id.clone());
							ui.close();
						}
					});
				});
			});
		self.sort = sort;
		self.ascending = ascending;
		delete
	}
}

/// "2026-11-10T09:30:00Z" → "2026-11-10".
fn short_date(iso: &str) -> String {
	iso.get(..10).unwrap_or(iso).to_string()
}

// ── Picker (item Cost) ──────────────────────────────────────────────────

/// A search box and list of entries; entries priced in a unit that fits
/// `kind` come first. Returns the entry clicked.
pub fn picker(ui: &mut egui::Ui, store: &mut PriceBookStore, query: &mut String, kind: CategoryKind, p: &Palette) -> Option<PriceEntry> {
	store.refresh(false);
	ui.ctx().request_repaint_after(CHECK_EVERY);
	ui.set_min_width(340.0);
	ui.set_max_width(420.0);
	let book = store.book();
	if book.entries.is_empty() {
		ui.label(RichText::new("The price book is empty").font(theme::semibold(12.5)));
		ui.add(egui::Label::new(RichText::new(EMPTY_HINT).size(12.0).color(p.text2)).wrap());
		return None;
	}
	ui.add(egui::TextEdit::singleline(query).hint_text("Search the price book").desired_width(f32::INFINITY).id(egui::Id::new("pricebook-pick-search")));
	let hits = book.find(query);
	let (fit, other): (Vec<&PriceEntry>, Vec<&PriceEntry>) = hits.into_iter().partition(|e| pricebook::fits_kind(&e.unit, kind));
	let mut picked = None;
	const MAX: usize = 300;
	ScrollArea::vertical().max_height(320.0).auto_shrink([false, true]).show(ui, |ui| {
		if fit.is_empty() && other.is_empty() {
			widgets::hint(ui, p, "No entries match.");
		}
		let mut row = |ui: &mut egui::Ui, e: &PriceEntry, fits: bool| {
			let r = ui.add(
				egui::Button::new(RichText::new(entry_title(e)).size(12.5).color(if fits { p.text } else { p.text2 }))
					.frame(false)
					.truncate()
					.min_size(egui::vec2(ui.available_width(), 0.0))
					.right_text(RichText::new(format!("{} / {}", money(e.total), e.unit)).size(12.0).color(p.text2)),
			);
			if r.on_hover_text(entry_breakdown(e)).clicked() {
				picked = Some(e.clone());
			}
		};
		for e in fit.iter().take(MAX) {
			row(ui, e, true);
		}
		if !other.is_empty() {
			ui.add_space(4.0);
			widgets::section_label(ui, p, "Other units");
			for e in other.iter().take(MAX.saturating_sub(fit.len()).max(20)) {
				row(ui, e, false);
			}
		}
		if fit.len() + other.len() > MAX {
			widgets::hint(ui, p, "Type to narrow the list.");
		}
	});
	picked
}

#[cfg(test)]
mod tests {
	use super::*;
	use takeoff_core::pricebook::PriceRow;

	fn row(code: &str, desc: &str, total: f64) -> PriceRow {
		PriceRow { code: Some(code.into()), description: desc.into(), unit: "EA".into(), total: Some(total), ..Default::default() }
	}

	#[test]
	fn store_follows_the_file() {
		let dir = std::env::temp_dir().join(format!("takeoff-pbstore-{}", takeoff_core::model::new_id("t")));
		let path = pricebook::path_in(&dir);
		let mut s = PriceBookStore::new(path.clone());
		// No file yet: an empty book, read once.
		assert!(s.refresh(false));
		assert!(s.book().entries.is_empty());
		assert!(!s.refresh(true), "nothing changed");

		// Another process writes the file.
		let mut b = PriceBook::default();
		b.upsert(vec![row("A", "Thing", 1.0)]);
		pricebook::save(&path, &b).unwrap();
		// Throttled: not looked at again within CHECK_EVERY…
		assert!(!s.refresh(false));
		// …but a forced check (window just opened) sees it.
		let g = s.generation();
		assert!(s.refresh(true));
		assert_eq!(s.book().entries.len(), 1);
		assert!(s.generation() > g);
		assert!(!s.refresh(true), "same stamp: not re-read");

		// A change in content (and length) is picked up.
		b.upsert(vec![row("B", "Other thing", 2.0)]);
		pricebook::save(&path, &b).unwrap();
		assert!(s.refresh(true));
		assert_eq!(s.book().entries.len(), 2);

		// A broken file keeps the last good book and says why.
		std::fs::write(&path, "{ not json").unwrap();
		assert!(s.refresh(true));
		assert_eq!(s.book().entries.len(), 2);
		assert!(s.error.is_some());

		// Deleting goes to what is on disk now.
		pricebook::save(&path, &b).unwrap();
		let id = b.entries[0].id.clone();
		s.delete(&id).unwrap();
		assert!(s.error.is_none());
		assert_eq!(s.book().entries.len(), 1);
		assert_eq!(pricebook::load(&path).unwrap().entries.len(), 1);

		// The file going away empties the book.
		std::fs::remove_file(&path).unwrap();
		assert!(s.refresh(true));
		assert!(s.book().entries.is_empty());
		std::fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn stamp_changes_with_length() {
		let dir = std::env::temp_dir().join(format!("takeoff-pbstamp-{}", takeoff_core::model::new_id("t")));
		std::fs::create_dir_all(&dir).unwrap();
		let f = dir.join("x");
		assert_eq!(file_stamp(&f), None);
		std::fs::write(&f, "a").unwrap();
		let a = file_stamp(&f).unwrap();
		std::fs::write(&f, "ab").unwrap();
		assert_ne!(Some(a), file_stamp(&f));
		std::fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn labels() {
		let e = PriceEntry {
			code: Some("E-1".into()),
			description: "Receptacle".into(),
			unit: "EA".into(),
			material: Some(12.5),
			labor: Some(1030.0),
			total: 1042.5,
			..Default::default()
		};
		assert_eq!(entry_title(&e), "E-1 · Receptacle");
		assert_eq!(entry_breakdown(&e), "Mat $12.50 · Lab $1,030.00 · per EA");
		assert_eq!(short_date("2026-11-10T09:30:00Z"), "2026-11-10");
	}
}
