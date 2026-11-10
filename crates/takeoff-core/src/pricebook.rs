//! The price book: one app-wide list of unit prices (imported from Excel/CSV)
//! that takeoff items are priced from.
//!
//! The core does no path discovery. The file lives in the app's config folder
//! (`~/Library/Application Support/Takeoff Desk/pricebook.json` on macOS); the
//! caller resolves that folder and passes [`path_in`]`(config_dir)` to
//! [`load`] / [`save`].
//!
//! Pricing a takeoff item links it to an entry: [`apply_to_category`] sets
//! `Category::unit_cost` to the entry's `total` and `Category::chest_item_id` to
//! the entry id, so the cost column (`unit_cost × total`) keeps working and a
//! later [`PriceBook::sync_category`] can refresh the price. Category changes
//! still go through `Document::edit`.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::{Category, CategoryKind};

pub const PRICEBOOK_VERSION: u32 = 1;
pub const FILE_NAME: &str = "pricebook.json";

/// `config_dir/pricebook.json`.
pub fn path_in(config_dir: &Path) -> PathBuf {
	config_dir.join(FILE_NAME)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PriceBook {
	pub version: u32,
	/// Entries that fail to parse are dropped on load rather than failing the book.
	#[serde(deserialize_with = "lenient_entries")]
	pub entries: Vec<PriceEntry>,
	/// ISO 8601 UTC of the last change; empty for a new book.
	pub updated: String,
}

impl Default for PriceBook {
	fn default() -> Self {
		Self { version: PRICEBOOK_VERSION, entries: Vec::new(), updated: String::new() }
	}
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PriceEntry {
	/// Stable id (`pb_…`); what `Category::chest_item_id` points at.
	pub id: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub code: Option<String>,
	pub description: String,
	/// As imported ("EA", "LF", "SF", "m²" …); see [`unit_dim`] / [`unit_fits`].
	pub unit: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub material: Option<f64>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub labor: Option<f64>,
	/// Unit cost used for estimating. A null or missing total loads as 0.
	#[serde(deserialize_with = "null_as_zero")]
	pub total: f64,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub supplier: Option<String>,
	/// Trade / category ("Electrical", "Div 09 Finishes" …).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub trade: Option<String>,
	/// File the row came from.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub source: Option<String>,
	/// ISO 8601 UTC of the import that added or last updated this entry.
	pub imported: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub notes: Option<String>,
}

/// One imported row, before validation. `total` may be left out: it is then
/// `material + labor` (whichever are given).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PriceRow {
	pub code: Option<String>,
	pub description: String,
	pub unit: String,
	pub material: Option<f64>,
	pub labor: Option<f64>,
	pub total: Option<f64>,
	pub supplier: Option<String>,
	pub trade: Option<String>,
	pub source: Option<String>,
	pub notes: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertReport {
	/// Ids of new entries.
	pub added: Vec<String>,
	/// Ids of existing entries that were updated. Fields the row leaves empty
	/// keep their old values.
	pub updated: Vec<String>,
	pub skipped: Vec<SkippedRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkippedRow {
	/// Index into the rows passed to `upsert`.
	pub row: usize,
	pub reason: String,
}

#[derive(Debug, thiserror::Error)]
pub enum PriceBookError {
	#[error("io: {0}")]
	Io(#[from] std::io::Error),
	#[error("bad price book file: {0}")]
	Json(#[from] serde_json::Error),
}

/// Loads the book, or an empty one when the file does not exist.
pub fn load(path: &Path) -> Result<PriceBook, PriceBookError> {
	match std::fs::read(path) {
		Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
		Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(PriceBook::default()),
		Err(e) => Err(e.into()),
	}
}

/// Atomic save (unique temp file beside the target, fsync, rename). Creates
/// the parent folder if needed. Takes no lock: to change the shared book, use
/// [`update`], or a concurrent writer's change can be lost.
pub fn save(path: &Path, book: &PriceBook) -> Result<(), PriceBookError> {
	use std::sync::atomic::{AtomicU64, Ordering};
	static COUNTER: AtomicU64 = AtomicU64::new(0);
	if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
		std::fs::create_dir_all(dir)?;
	}
	let json = serde_json::to_vec_pretty(book)?;
	let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
	name.push(format!(".{}.{}.tmp", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
	let tmp = path.with_file_name(name);
	let written = (|| {
		let mut f = std::fs::File::create(&tmp)?;
		f.write_all(&json)?;
		f.sync_all()?;
		std::fs::rename(&tmp, path)
	})();
	if written.is_err() {
		let _ = std::fs::remove_file(&tmp);
	}
	Ok(written?)
}

/// Load, change, save under an exclusive lock, so writers in other threads
/// and processes (app, agent chats, CLI) never lose each other's changes.
/// The lock is an OS advisory lock on `<path>.lock` (e.g.
/// `pricebook.json.lock`), released when `f` has run and the file is saved
/// (or on error). The book is saved even if `f` changes nothing.
pub fn update<R>(path: &Path, f: impl FnOnce(&mut PriceBook) -> R) -> Result<R, PriceBookError> {
	use fs4::fs_std::FileExt;
	if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
		std::fs::create_dir_all(dir)?;
	}
	let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
	name.push(".lock");
	let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path.with_file_name(name))?;
	lock.lock_exclusive()?;
	let result = (|| {
		let mut book = load(path)?;
		let r = f(&mut book);
		save(path, &book)?;
		Ok(r)
	})();
	let _ = FileExt::unlock(&lock);
	result
}

impl PriceBook {
	pub fn get(&self, id: &str) -> Option<&PriceEntry> {
		self.entries.iter().find(|e| e.id == id)
	}

	/// Removes an entry; categories linked to it keep their last price.
	pub fn remove(&mut self, id: &str) -> bool {
		let before = self.entries.len();
		self.entries.retain(|e| e.id != id);
		let removed = self.entries.len() != before;
		if removed {
			self.updated = crate::time::iso_now();
		}
		removed
	}

	/// Adds or updates entries. A row matches an existing entry by code
	/// (trimmed, case-insensitive); a row or entry without a code matches by
	/// description + unit (normalized). Rows without a description or a price
	/// are skipped. A matched entry keeps its id; its fields are replaced by the
	/// row's.
	pub fn upsert(&mut self, rows: Vec<PriceRow>) -> UpsertReport {
		let now = crate::time::iso_now();
		let mut report = UpsertReport::default();
		// Lowercased code → first row index with it in this batch.
		let mut seen_codes: Vec<(String, usize)> = Vec::new();
		for (i, row) in rows.into_iter().enumerate() {
			let description = collapse_ws(&row.description);
			if description.is_empty() {
				report.skipped.push(SkippedRow { row: i, reason: "no description".into() });
				continue;
			}
			if [row.material, row.labor, row.total].iter().flatten().any(|v| !v.is_finite()) {
				report.skipped.push(SkippedRow { row: i, reason: "price is not a finite number".into() });
				continue;
			}
			let (material, labor) = (row.material, row.labor);
			let total = match row.total {
				Some(t) => t,
				None if material.is_some() || labor.is_some() => material.unwrap_or(0.0) + labor.unwrap_or(0.0),
				None => {
					report.skipped.push(SkippedRow { row: i, reason: "no price".into() });
					continue;
				}
			};
			if !total.is_finite() {
				report.skipped.push(SkippedRow { row: i, reason: "price is not a finite number".into() });
				continue;
			}
			if total < 0.0 {
				report.skipped.push(SkippedRow { row: i, reason: format!("negative price {total}") });
				continue;
			}
			let code = trimmed(row.code);
			if let Some(c) = code.as_deref().map(str::to_lowercase) {
				if let Some((_, first)) = seen_codes.iter().find(|(s, _)| *s == c) {
					report.skipped.push(SkippedRow { row: i, reason: format!("duplicate code in this import (row {first})") });
					continue;
				}
				seen_codes.push((c, i));
			}
			let unit = row.unit.trim().to_string();
			let entry = PriceEntry {
				id: String::new(),
				code,
				description,
				unit,
				material,
				labor,
				total,
				supplier: trimmed(row.supplier),
				trade: trimmed(row.trade),
				source: trimmed(row.source),
				imported: now.clone(),
				notes: trimmed(row.notes),
			};
			match self.find_match(&entry) {
				Some(k) => {
					let old = &self.entries[k];
					let id = old.id.clone();
					// Material and labor go together: keep the old split only if
					// the row gives neither and it still adds up to the new total.
					let (material, labor) = if entry.material.is_some() || entry.labor.is_some() {
						(entry.material, entry.labor)
					} else if old.material.unwrap_or(0.0) + old.labor.unwrap_or(0.0) == entry.total {
						(old.material, old.labor)
					} else {
						(None, None)
					};
					let merged = PriceEntry {
						id: id.clone(),
						code: entry.code.or_else(|| old.code.clone()),
						material,
						labor,
						supplier: entry.supplier.or_else(|| old.supplier.clone()),
						trade: entry.trade.or_else(|| old.trade.clone()),
						source: entry.source.or_else(|| old.source.clone()),
						notes: entry.notes.or_else(|| old.notes.clone()),
						..entry
					};
					self.entries[k] = merged;
					if !report.updated.contains(&id) && !report.added.contains(&id) {
						report.updated.push(id);
					}
				}
				None => {
					let id = crate::model::new_id("pb");
					report.added.push(id.clone());
					self.entries.push(PriceEntry { id, ..entry });
				}
			}
		}
		if !report.added.is_empty() || !report.updated.is_empty() {
			self.updated = now;
		}
		report
	}

	fn find_match(&self, row: &PriceEntry) -> Option<usize> {
		if let Some(code) = row.code.as_deref().map(str::to_lowercase) {
			if let Some(k) = self.entries.iter().position(|e| e.code.as_deref().is_some_and(|c| c.to_lowercase() == code)) {
				return Some(k);
			}
		}
		let key = desc_unit_key(row);
		// Two different codes are two different items, even with the same wording.
		self.entries.iter().position(|e| (e.code.is_none() || row.code.is_none()) && desc_unit_key(e) == key)
	}

	/// Ranked text search over code, description, trade and supplier. Every
	/// query word must appear somewhere; an exact code hit ranks first. An empty
	/// query returns everything, sorted by description.
	pub fn find(&self, query: &str) -> Vec<&PriceEntry> {
		let q = query.trim().to_lowercase();
		let words: Vec<&str> = q.split_whitespace().collect();
		let mut hits: Vec<(i32, &PriceEntry)> = self
			.entries
			.iter()
			.filter_map(|e| {
				let code = e.code.as_deref().unwrap_or("").to_lowercase();
				let desc = e.description.to_lowercase();
				let trade = e.trade.as_deref().unwrap_or("").to_lowercase();
				let supplier = e.supplier.as_deref().unwrap_or("").to_lowercase();
				let mut score = 0;
				if !code.is_empty() && code == q {
					score += 1000;
				} else if !code.is_empty() && !q.is_empty() && code.starts_with(&q) {
					score += 200;
				}
				for w in &words {
					let mut s = 0;
					if desc.split(|c: char| !c.is_alphanumeric()).any(|t| t.starts_with(w)) {
						s += 15;
					} else if desc.contains(w) {
						s += 10;
					}
					if code.contains(w) {
						s += 8;
					}
					if trade.contains(w) {
						s += 4;
					}
					if supplier.contains(w) {
						s += 2;
					}
					if s == 0 && score < 200 {
						return None;
					}
					score += s;
				}
				Some((score, e))
			})
			.collect();
		hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.description.cmp(&b.1.description)));
		hits.into_iter().map(|(_, e)| e).collect()
	}

	/// Refreshes `unit_cost` from the entry the category links to
	/// (`chest_item_id`). Returns true if the price changed; false when it is
	/// unlinked, the entry is gone, or the price is already current.
	pub fn sync_category(&self, cat: &mut Category) -> bool {
		let Some(e) = cat.chest_item_id.as_deref().and_then(|id| self.get(id)) else {
			return false;
		};
		if cat.unit_cost == Some(e.total) {
			return false;
		}
		cat.unit_cost = Some(e.total);
		true
	}
}

/// Prices a takeoff item from an entry: `unit_cost = total`,
/// `chest_item_id = entry id`. Check [`fits_kind`] first if it matters.
pub fn apply_to_category(entry: &PriceEntry, cat: &mut Category) {
	cat.unit_cost = Some(entry.total);
	cat.chest_item_id = Some(entry.id.clone());
}

/// What a unit measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UnitDim {
	Count,
	Length,
	Area,
	Volume,
}

/// Canonical unit: "ea", "ft", "in", "yd", "m", "cm", "mm", "ft2", "yd2",
/// "m2", "ft3", "yd3", "m3"; anything unrecognized is `unit_key` of the input
/// (e.g. "ls"). Tolerates "LF", "SF", "EA", "each", "sq ft", "ft²", "CY" …
pub fn canonical_unit(unit: &str) -> String {
	let k = crate::geometry::unit_key(unit);
	let k = k.strip_suffix("^2").map(|r| format!("{r}2")).unwrap_or(k);
	let k = k.strip_suffix("^3").or(k.strip_suffix('³')).map(|r| format!("{r}3")).unwrap_or(k);
	let k = k.strip_prefix("cu").map(|r| format!("{r}3")).unwrap_or(k);
	let s = match k.as_str() {
		"ea" | "no" | "nr" | "pc" | "pcs" | "unit" | "units" | "count" | "ct" | "qty" | "item" | "items" => "ea",
		"ft" | "lf" | "lft" | "linft" | "feet" | "foot" | "'" => "ft",
		"in" | "inch" | "inches" | "\"" => "in",
		"yd" | "lyd" | "yard" | "yards" => "yd",
		"m" | "lm" | "meter" | "meters" | "metre" | "metres" => "m",
		"cm" => "cm",
		"mm" => "mm",
		"ft2" | "feet2" | "foot2" => "ft2",
		"yd2" | "sy" | "sqyd" => "yd2",
		"m2" => "m2",
		"ft3" | "cf" | "feet3" => "ft3",
		"yd3" | "cy" => "yd3",
		"m3" => "m3",
		_ => return k,
	};
	s.into()
}

/// `None` for units that are not a quantity (lump sum, hours, unknown).
pub fn unit_dim(unit: &str) -> Option<UnitDim> {
	Some(match canonical_unit(unit).as_str() {
		"ea" => UnitDim::Count,
		"ft" | "in" | "yd" | "m" | "cm" | "mm" => UnitDim::Length,
		"ft2" | "yd2" | "m2" => UnitDim::Area,
		"ft3" | "yd3" | "m3" => UnitDim::Volume,
		_ => return None,
	})
}

/// Whether a price per `unit` can price a takeoff item of this kind
/// (count ↔ ea, length ↔ ft/m/…, area ↔ ft²/m²/…). Ignores ft vs m; use
/// [`unit_fits`] when the takeoff's unit is known.
pub fn fits_kind(unit: &str, kind: CategoryKind) -> bool {
	matches!(
		(unit_dim(unit), kind),
		(Some(UnitDim::Count), CategoryKind::Count) | (Some(UnitDim::Length), CategoryKind::Length) | (Some(UnitDim::Area), CategoryKind::Area)
	)
}

/// Whether a price per `price_unit` multiplies a takeoff total in
/// `takeoff_unit` directly: same canonical unit ("LF" fits "ft", "SF" fits
/// "ft²", "each" fits "ea"; "m" does not fit "ft").
pub fn unit_fits(price_unit: &str, takeoff_unit: &str) -> bool {
	unit_dim(price_unit).is_some() && canonical_unit(price_unit) == canonical_unit(takeoff_unit)
}

fn lenient_entries<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<PriceEntry>, D::Error> {
	let raw: Option<Vec<serde_json::Value>> = Option::deserialize(d)?;
	Ok(raw.unwrap_or_default().into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect())
}

fn null_as_zero<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
	Ok(Option::<f64>::deserialize(d)?.filter(|v| v.is_finite()).unwrap_or(0.0))
}

fn trimmed(s: Option<String>) -> Option<String> {
	s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn collapse_ws(s: &str) -> String {
	s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn desc_unit_key(e: &PriceEntry) -> (String, String) {
	(collapse_ws(&e.description).to_lowercase(), canonical_unit(&e.unit))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn row(code: Option<&str>, desc: &str, unit: &str, mat: Option<f64>, lab: Option<f64>, total: Option<f64>) -> PriceRow {
		PriceRow { code: code.map(Into::into), description: desc.into(), unit: unit.into(), material: mat, labor: lab, total, ..Default::default() }
	}

	#[test]
	fn total_comes_from_material_and_labor_unless_given() {
		let mut b = PriceBook::default();
		let r = b.upsert(vec![
			row(None, "Duplex receptacle", "EA", Some(12.5), Some(30.0), None),
			row(None, "Conduit 3/4\" EMT", "LF", Some(2.0), None, None),
			row(None, "Gyp board", "SF", Some(1.0), Some(1.0), Some(2.75)),
		]);
		assert_eq!(r.added.len(), 3);
		let totals: Vec<f64> = b.entries.iter().map(|e| e.total).collect();
		assert_eq!(totals, vec![42.5, 2.0, 2.75]);
	}

	#[test]
	fn rows_without_description_or_price_are_skipped() {
		let mut b = PriceBook::default();
		let r = b.upsert(vec![
			row(Some("A1"), "  ", "EA", None, None, Some(1.0)),
			row(Some("A2"), "Thing", "EA", None, None, None),
			row(Some("A3"), "Thing", "EA", None, None, Some(f64::NAN)),
			row(Some("A4"), "Ok", "EA", None, None, Some(0.0)),
		]);
		assert_eq!(r.added.len(), 1);
		assert_eq!(
			r.skipped.iter().map(|s| (s.row, s.reason.as_str())).collect::<Vec<_>>(),
			vec![(0, "no description"), (1, "no price"), (2, "price is not a finite number")]
		);
	}

	#[test]
	fn upsert_matches_by_code_then_description_and_unit() {
		let mut b = PriceBook::default();
		b.upsert(vec![row(Some("E-100"), "Receptacle", "EA", None, None, Some(40.0)), row(None, "Base  Cabinet", "LF", None, None, Some(300.0))]);
		let (rid, cid) = (b.entries[0].id.clone(), b.entries[1].id.clone());

		let r = b.upsert(vec![
			// Code match despite case, padding and a new description.
			row(Some(" e-100 "), "Duplex receptacle 20A", "ea", None, None, Some(45.0)),
			// Description + unit match despite case, spacing and unit spelling.
			row(None, "base cabinet", "lin ft", None, None, Some(320.0)),
			// Same wording, other unit: a new item.
			row(None, "Base cabinet", "EA", None, None, Some(900.0)),
		]);
		assert_eq!(r.updated, vec![rid.clone(), cid.clone()]);
		assert_eq!(r.added.len(), 1);
		assert_eq!(b.get(&rid).unwrap().total, 45.0);
		assert_eq!(b.get(&rid).unwrap().description, "Duplex receptacle 20A");
		assert_eq!(b.get(&cid).unwrap().total, 320.0);

		// Different codes never merge on wording.
		let r = b.upsert(vec![row(Some("E-200"), "Duplex receptacle 20A", "EA", None, None, Some(50.0))]);
		assert_eq!(r.added.len(), 1);
		assert_eq!(b.entries.len(), 4);
	}

	#[test]
	fn unit_compatibility() {
		for u in ["EA", "each", "ea.", "No.", "pcs"] {
			assert!(fits_kind(u, CategoryKind::Count), "{u}");
			assert!(unit_fits(u, "ea"), "{u}");
		}
		for u in ["LF", "lin ft", "ft", "feet", "m", "LM"] {
			assert!(fits_kind(u, CategoryKind::Length), "{u}");
		}
		for u in ["SF", "sq ft", "ft²", "Sq. Ft", "m²", "m2", "SY"] {
			assert!(fits_kind(u, CategoryKind::Area), "{u}");
		}
		assert!(unit_fits("LF", "ft"));
		assert!(unit_fits("SF", "ft²"));
		assert!(unit_fits("sq m", "m²"));
		assert!(!unit_fits("m", "ft"));
		assert!(!unit_fits("SF", "ft"));
		assert!(!fits_kind("LS", CategoryKind::Count));
		assert!(!unit_fits("LS", "ls"));
		assert_eq!(unit_dim("CY"), Some(UnitDim::Volume));
		assert!(!fits_kind("EA", CategoryKind::Area));
	}

	#[test]
	fn find_ranks_code_then_words() {
		let mut b = PriceBook::default();
		b.upsert(vec![
			PriceRow { trade: Some("Electrical".into()), ..row(Some("E-100"), "Duplex receptacle", "EA", None, None, Some(40.0)) },
			row(Some("E-101"), "GFCI receptacle", "EA", None, None, Some(60.0)),
			row(Some("P-1"), "Lavatory", "EA", None, None, Some(400.0)),
		]);
		let codes = |q: &str| b.find(q).iter().map(|e| e.code.clone().unwrap()).collect::<Vec<_>>();
		assert_eq!(codes("e-101")[0], "E-101");
		assert_eq!(codes("receptacle"), vec!["E-100", "E-101"]);
		assert_eq!(codes("gfci recep"), vec!["E-101"]);
		assert_eq!(codes("electrical"), vec!["E-100"]);
		assert!(codes("toilet").is_empty());
		assert_eq!(b.find("").len(), 3);
	}

	#[test]
	fn apply_and_sync_category() {
		let mut b = PriceBook::default();
		b.upsert(vec![row(Some("C1"), "Carpet", "SF", Some(3.0), Some(1.5), None)]);
		let mut cat = Category::new("c_1", "Carpet", "#fff", CategoryKind::Area);
		apply_to_category(&b.entries[0], &mut cat);
		assert_eq!(cat.unit_cost, Some(4.5));
		assert_eq!(cat.chest_item_id.as_deref(), Some(b.entries[0].id.as_str()));
		assert!(!b.sync_category(&mut cat));
		b.upsert(vec![row(Some("c1"), "Carpet", "SF", None, None, Some(5.0))]);
		assert!(b.sync_category(&mut cat));
		assert_eq!(cat.unit_cost, Some(5.0));
		let mut unlinked = Category::new("c_2", "X", "#fff", CategoryKind::Count);
		assert!(!b.sync_category(&mut unlinked));
	}

	#[test]
	fn load_save_round_trip_and_missing_file() {
		let dir = std::env::temp_dir().join(format!("takeoff-pricebook-{}", crate::model::new_id("t")));
		let path = path_in(&dir);
		assert_eq!(load(&path).unwrap(), PriceBook::default());
		let mut b = PriceBook::default();
		b.upsert(vec![PriceRow { source: Some("prices.xlsx".into()), ..row(Some("A"), "Thing", "EA", Some(1.0), None, None) }]);
		save(&path, &b).unwrap();
		assert_eq!(load(&path).unwrap(), b);
		// Unknown fields are ignored and missing ones default.
		std::fs::write(&path, r#"{"entries":[{"id":"pb_1","description":"X","total":2,"future":true}]}"#).unwrap();
		let b = load(&path).unwrap();
		assert_eq!(b.version, PRICEBOOK_VERSION);
		assert_eq!(b.entries[0].total, 2.0);
		std::fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn overflowing_prices_are_rejected_and_bad_entries_load() {
		let mut b = PriceBook::default();
		let r =
			b.upsert(vec![row(None, "Huge", "EA", Some(f64::MAX), Some(f64::MAX), None), row(None, "Inf labor", "EA", None, Some(f64::INFINITY), Some(1.0))]);
		assert!(r.added.is_empty());
		assert!(r.skipped.iter().all(|s| s.reason == "price is not a finite number"), "{r:?}");
		let b: PriceBook = serde_json::from_str(
			r#"{"entries":[{"id":"a","description":"X","total":null},{"id":"b","description":7},{"id":"c","description":"Y","total":3}]}"#,
		)
		.unwrap();
		assert_eq!(b.entries.iter().map(|e| (e.id.as_str(), e.total)).collect::<Vec<_>>(), vec![("a", 0.0), ("c", 3.0)]);
	}

	#[test]
	fn duplicate_codes_in_one_import_are_reported() {
		let mut b = PriceBook::default();
		let r = b.upsert(vec![row(Some("A1"), "First", "EA", None, None, Some(1.0)), row(Some(" a1"), "Second", "EA", None, None, Some(2.0))]);
		assert_eq!(r.added.len(), 1);
		assert_eq!(r.skipped, vec![SkippedRow { row: 1, reason: "duplicate code in this import (row 0)".into() }]);
		assert_eq!(b.entries[0].description, "First");
	}

	#[test]
	fn rows_without_optional_fields_keep_the_old_ones() {
		let mut b = PriceBook::default();
		b.upsert(vec![PriceRow { supplier: Some("Acme".into()), ..row(Some("W-1"), "Wall base", "LF", Some(1.0), Some(2.0), None) }]);
		let r = b.upsert(vec![row(None, "wall base", "lf", None, None, Some(3.0))]);
		assert_eq!(r.updated.len(), 1);
		let e = &b.entries[0];
		assert_eq!((e.code.as_deref(), e.supplier.as_deref(), e.material, e.labor), (Some("W-1"), Some("Acme"), Some(1.0), Some(2.0)));
		// A new total that no longer matches the split drops it.
		b.upsert(vec![row(Some("W-1"), "Wall base", "LF", None, None, Some(4.0))]);
		assert_eq!((b.entries[0].material, b.entries[0].labor, b.entries[0].total), (None, None, 4.0));
	}

	#[test]
	fn concurrent_updates_lose_nothing() {
		let dir = std::env::temp_dir().join(format!("takeoff-pricebook-{}", crate::model::new_id("c")));
		let path = path_in(&dir);
		let threads: Vec<_> = (0..8)
			.map(|t| {
				let path = path.clone();
				std::thread::spawn(move || {
					for n in 0..10 {
						update(&path, |b| b.upsert(vec![row(Some(&format!("T{t}-{n}")), "Item", "EA", None, None, Some(1.0))])).unwrap();
					}
				})
			})
			.collect();
		for h in threads {
			h.join().unwrap();
		}
		assert_eq!(load(&path).unwrap().entries.len(), 80);
		let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().ends_with(".tmp")).collect();
		assert!(leftovers.is_empty());
		std::fs::remove_dir_all(&dir).unwrap();
	}
}
