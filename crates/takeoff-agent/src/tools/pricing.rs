//! Pricing: read a spreadsheet the estimator has (Excel, ODS, CSV), import its
//! unit prices into the app-wide price book, search it, and price takeoff
//! items from it. The model maps the columns itself (`read_spreadsheet` shows
//! it the raw rows); the tools only parse, store and link.

use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::Value;
use takeoff_core::pricebook::{self, PriceBook, PriceRow};
use takeoff_core::Document;

use super::{ToolCtx, ToolOutput};
use crate::AgentEvent;

/// Rows `import_prices` takes per call; the model batches above this.
pub const MAX_IMPORT_ROWS: usize = 500;
const MAX_SHOW_ROWS: usize = 200;
const DEFAULT_SHOW_ROWS: usize = 100;
const MAX_CELL_CHARS: usize = 60;
const MAX_TABLE_CHARS: usize = 40_000;

/// Where the app keeps the price book: `<config dir>/Takeoff Desk/pricebook.json`,
/// the same folder as the app's settings.
pub fn default_price_book_path() -> PathBuf {
	pricebook::path_in(&dirs::config_dir().unwrap_or_else(std::env::temp_dir).join("Takeoff Desk"))
}

fn book_path(ctx: &ToolCtx) -> PathBuf {
	ctx.price_book.clone().unwrap_or_else(default_price_book_path)
}

fn load(path: &Path) -> Result<PriceBook, String> {
	pricebook::load(path).map_err(|e| format!("could not read the price book {}: {e}", path.display()))
}

/// A spreadsheet path the model gave: `~/…` is the home folder, relative ones
/// are in the workspace.
fn resolve(workspace: Option<&Path>, p: &str) -> Result<PathBuf, String> {
	let p = p.trim();
	let path = match p.strip_prefix("~/") {
		Some(rest) => dirs::home_dir().ok_or("no home folder")?.join(rest),
		None => PathBuf::from(p),
	};
	let path = if path.is_absolute() {
		path
	} else {
		workspace.ok_or_else(|| format!("'{p}' is relative and there is no workspace folder; give an absolute path"))?.join(path)
	};
	if !path.is_file() {
		return Err(format!("no file at {}", path.display()));
	}
	Ok(path)
}

// ── read_spreadsheet ───────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct ReadSpreadsheetArgs {
	pub path: String,
	pub sheet: Option<String>,
	pub offset: Option<usize>,
	pub limit: Option<usize>,
}

pub fn read_spreadsheet(ctx: &mut ToolCtx, a: ReadSpreadsheetArgs) -> Result<ToolOutput, String> {
	let path = resolve(ctx.workspace.as_deref(), &a.path)?;
	read_table(&path, a.sheet.as_deref(), a.offset.unwrap_or(0), a.limit.unwrap_or(DEFAULT_SHOW_ROWS)).map(ToolOutput::text)
}

/// One sheet's cells as text, row by row (trailing blanks dropped).
struct Grid {
	/// 0-based sheet row and column of `rows[0][0]`.
	first_row: usize,
	first_col: usize,
	rows: Vec<Vec<String>>,
}

pub(crate) fn read_table(path: &Path, sheet: Option<&str>, offset: usize, limit: usize) -> Result<String, String> {
	let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
	let (names, chosen, grid) = match ext.as_str() {
		"csv" | "tsv" | "txt" => {
			let bytes = std::fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
			let text = String::from_utf8_lossy(&bytes);
			let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
			let delim = if ext == "tsv" { '\t' } else { sniff_delimiter(text) };
			let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
			(vec![name.clone()], name, Grid { first_row: 0, first_col: 0, rows: parse_delimited(text, delim) })
		}
		"xlsx" | "xlsm" | "xlsb" | "xls" | "xla" | "xlam" | "ods" => read_workbook(path, sheet)?,
		_ => return Err(format!("{} is not a spreadsheet this reads (.xlsx, .xlsm, .xlsb, .xls, .ods, .csv, .tsv)", path.display())),
	};
	Ok(render_grid(&names, &chosen, &grid, offset, limit.clamp(1, MAX_SHOW_ROWS)))
}

fn read_workbook(path: &Path, sheet: Option<&str>) -> Result<(Vec<String>, String, Grid), String> {
	use calamine::Reader;
	let mut wb = calamine::open_workbook_auto(path).map_err(|e| format!("could not open {}: {e}", path.display()))?;
	let names = wb.sheet_names();
	if names.is_empty() {
		return Err("the workbook has no sheets".into());
	}
	let chosen = match sheet.map(str::trim).filter(|s| !s.is_empty()) {
		None => names[0].clone(),
		Some(s) => names
			.iter()
			.find(|n| n.as_str() == s)
			.or_else(|| names.iter().find(|n| n.eq_ignore_ascii_case(s)))
			.or_else(|| s.parse::<usize>().ok().filter(|k| (1..=names.len()).contains(k)).map(|k| &names[k - 1]))
			.cloned()
			.ok_or_else(|| format!("no sheet '{s}'. Sheets: {}", names.join(", ")))?,
	};
	let range = wb.worksheet_range(&chosen).map_err(|e| format!("could not read sheet '{chosen}': {e}"))?;
	let (first_row, first_col) = range.start().map(|(r, c)| (r as usize, c as usize)).unwrap_or((0, 0));
	let rows = range
		.rows()
		.map(|r| {
			let mut cells: Vec<String> = r.iter().map(cell_text).collect();
			while cells.last().is_some_and(String::is_empty) {
				cells.pop();
			}
			cells
		})
		.collect();
	Ok((names, chosen, Grid { first_row, first_col, rows }))
}

fn cell_text(d: &calamine::Data) -> String {
	match d {
		// Spreadsheet floats carry binary noise (12.499999999); 10 significant digits is plenty for prices.
		calamine::Data::Float(f) => {
			let s = format!("{:.10}", f);
			let s = s.trim_end_matches('0').trim_end_matches('.');
			if s.is_empty() || s == "-" {
				"0".into()
			} else {
				s.to_string()
			}
		}
		calamine::Data::Error(e) => format!("#ERR {e}"),
		other => other.to_string().split_whitespace().collect::<Vec<_>>().join(" "),
	}
}

/// The delimiter that shows up most in the first lines, outside quotes.
fn sniff_delimiter(text: &str) -> char {
	let sample: String = text.lines().take(20).collect::<Vec<_>>().join("\n");
	let count = |d: char| {
		let mut quoted = false;
		sample
			.chars()
			.filter(|&c| {
				if c == '"' {
					quoted = !quoted;
				}
				!quoted && c == d
			})
			.count()
	};
	[',', ';', '\t', '|'].into_iter().max_by_key(|&d| (count(d), d == ',')).unwrap_or(',')
}

/// RFC 4180-ish: quoted fields, `""` escapes, line breaks inside quotes, CRLF.
fn parse_delimited(text: &str, delim: char) -> Vec<Vec<String>> {
	let mut rows = Vec::new();
	let mut row: Vec<String> = Vec::new();
	let mut field = String::new();
	let mut quoted = false;
	let mut chars = text.chars().peekable();
	let finish_row = |row: &mut Vec<String>, rows: &mut Vec<Vec<String>>| {
		let mut r: Vec<String> = std::mem::take(row).into_iter().map(|c| c.split_whitespace().collect::<Vec<_>>().join(" ")).collect();
		while r.last().is_some_and(String::is_empty) {
			r.pop();
		}
		rows.push(r);
	};
	while let Some(c) = chars.next() {
		if quoted {
			if c == '"' {
				if chars.peek() == Some(&'"') {
					chars.next();
					field.push('"');
				} else {
					quoted = false;
				}
			} else {
				field.push(c);
			}
		} else if c == '"' && field.trim().is_empty() {
			field.clear();
			quoted = true;
		} else if c == delim {
			row.push(std::mem::take(&mut field));
		} else if c == '\n' || c == '\r' {
			if c == '\r' && chars.peek() == Some(&'\n') {
				chars.next();
			}
			row.push(std::mem::take(&mut field));
			finish_row(&mut row, &mut rows);
		} else {
			field.push(c);
		}
	}
	if !field.is_empty() || !row.is_empty() {
		row.push(field);
		finish_row(&mut row, &mut rows);
	}
	rows
}

fn col_name(mut i: usize) -> String {
	let mut s = Vec::new();
	loop {
		s.push(b'A' + (i % 26) as u8);
		if i < 26 {
			break;
		}
		i = i / 26 - 1;
	}
	s.reverse();
	String::from_utf8(s).unwrap_or_default()
}

fn truncate(s: &str) -> String {
	if s.chars().count() <= MAX_CELL_CHARS {
		return s.replace('|', "/");
	}
	let t: String = s.chars().take(MAX_CELL_CHARS - 1).collect();
	format!("{}…", t.replace('|', "/"))
}

fn render_grid(names: &[String], chosen: &str, g: &Grid, offset: usize, limit: usize) -> String {
	let height = g.rows.len();
	let width = g.rows.iter().map(Vec::len).max().unwrap_or(0);
	let mut out = String::new();
	if names.len() > 1 {
		out.push_str(&format!("Sheets: {}\n", names.iter().map(|n| format!("'{n}'")).collect::<Vec<_>>().join(", ")));
	}
	if height == 0 || width == 0 {
		out.push_str(&format!("Sheet '{chosen}' is empty."));
		return out;
	}
	let row_no = |i: usize| g.first_row + i + 1;
	out.push_str(&format!(
		"Sheet '{chosen}': {height} rows ({}-{}) x {width} columns ({}-{}).\n",
		row_no(0),
		row_no(height - 1),
		col_name(g.first_col),
		col_name(g.first_col + width - 1)
	));
	if offset >= height {
		out.push_str(&format!("offset {offset} is past the last row."));
		return out;
	}
	let end = (offset + limit).min(height);
	out.push_str(&format!("row | {}\n", (0..width).map(|c| col_name(g.first_col + c)).collect::<Vec<_>>().join(" | ")));
	let mut blank = 0;
	let mut shown_to = offset;
	for i in offset..end {
		let r = &g.rows[i];
		shown_to = i + 1;
		if r.iter().all(String::is_empty) {
			blank += 1;
			continue;
		}
		let line = format!("{} | {}\n", row_no(i), r.iter().map(|c| truncate(c)).collect::<Vec<_>>().join(" | "));
		if out.len() + line.len() > MAX_TABLE_CHARS {
			shown_to = i;
			break;
		}
		out.push_str(&line);
	}
	if blank > 0 {
		out.push_str(&format!("({blank} blank row(s) left out)\n"));
	}
	if shown_to < height {
		out.push_str(&format!("Showing rows {}-{} of {}. More: offset {shown_to}.", row_no(offset), row_no(shown_to.max(offset + 1) - 1), row_no(height - 1)));
	} else {
		out.push_str("End of sheet.");
	}
	out
}

// ── import_prices ──────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct ImportPricesArgs {
	pub source: String,
	pub rows: Vec<ImportRow>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct ImportRow {
	pub code: Option<Value>,
	pub description: String,
	pub unit: String,
	pub material: Option<Value>,
	pub labor: Option<Value>,
	pub total: Option<Value>,
	pub supplier: Option<String>,
	pub trade: Option<String>,
	pub notes: Option<String>,
}

/// A price as the model sent it: a number, or text like "$1,234.50" or
/// "1.234,50 €".
fn money(v: Option<&Value>) -> Option<f64> {
	match v? {
		Value::Number(n) => n.as_f64(),
		Value::String(s) => parse_money(s),
		_ => None,
	}
}

/// Locale-aware: with both '.' and ',' the last one is the decimal point; a
/// lone ',' is decimal before 1-2 final digits ("3,50") and a thousands
/// separator before groups of 3 ("1,250"); several '.' are thousands
/// ("1.234.567"). Anything else with a ',' is ambiguous: None.
fn parse_money(s: &str) -> Option<f64> {
	let t: String = s.chars().filter(|c| !matches!(c, '$' | '€' | '£' | ' ' | '\'' | '\u{a0}' | '\u{202f}')).collect();
	let groups_of_3 = |t: &str, sep: char| t.split(sep).skip(1).all(|g| g.len() == 3 && g.chars().all(|c| c.is_ascii_digit()));
	let plain = match (t.rfind('.'), t.rfind(',')) {
		(Some(d), Some(c)) => {
			let (dec, thou) = if d > c { ('.', ',') } else { (',', '.') };
			let (int, frac) = t.rsplit_once(dec)?;
			if int.contains(dec) || !groups_of_3(int, thou) {
				return None;
			}
			format!("{}.{frac}", int.replace(thou, ""))
		}
		(None, Some(_)) => {
			let (int, frac) = t.rsplit_once(',')?;
			if !int.contains(',') && (1..=2).contains(&frac.len()) && frac.chars().all(|c| c.is_ascii_digit()) {
				format!("{int}.{frac}")
			} else if groups_of_3(&t, ',') {
				t.replace(',', "")
			} else {
				return None;
			}
		}
		(Some(_), None) if t.matches('.').count() > 1 => {
			if !groups_of_3(&t, '.') {
				return None;
			}
			t.replace('.', "")
		}
		_ => t,
	};
	plain.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn text(v: Option<&Value>) -> Option<String> {
	match v? {
		Value::String(s) => Some(s.clone()),
		Value::Number(n) => Some(n.to_string()),
		_ => None,
	}
}

pub fn import_prices(ctx: &mut ToolCtx, a: ImportPricesArgs) -> Result<ToolOutput, String> {
	import_into(&book_path(ctx), a).map(ToolOutput::text)
}

pub(crate) fn import_into(path: &Path, a: ImportPricesArgs) -> Result<String, String> {
	if a.rows.is_empty() {
		return Err("rows is empty".into());
	}
	if a.rows.len() > MAX_IMPORT_ROWS {
		return Err(format!("{} rows is more than {MAX_IMPORT_ROWS} per call; send them in batches", a.rows.len()));
	}
	// The file name, even when the model passed the whole path.
	let source = Path::new(a.source.trim()).file_name().map(|n| n.to_string_lossy().into_owned()).filter(|s| !s.is_empty());
	let mut unpriced = Vec::new();
	let rows: Vec<PriceRow> = a
		.rows
		.into_iter()
		.enumerate()
		.map(|(i, r)| {
			let (material, labor, total) = (money(r.material.as_ref()), money(r.labor.as_ref()), money(r.total.as_ref()));
			let given = |v: &Option<Value>| v.as_ref().is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()));
			if (given(&r.material) && material.is_none()) || (given(&r.labor) && labor.is_none()) || (given(&r.total) && total.is_none()) {
				unpriced.push(i);
			}
			PriceRow {
				code: text(r.code.as_ref()),
				description: r.description,
				unit: r.unit,
				material,
				labor,
				total,
				supplier: r.supplier,
				trade: r.trade,
				source: source.clone(),
				notes: r.notes,
			}
		})
		.collect();
	// Under the book's file lock, so a concurrent import (another chat, the app) is never lost.
	let (report, no_unit, size) = pricebook::update(path, |book| {
		let report = book.upsert(rows);
		let no_unit = book.entries.iter().filter(|e| report.added.contains(&e.id) && pricebook::unit_dim(&e.unit).is_none()).count();
		(report, no_unit, book.entries.len())
	})
	.map_err(|e| format!("could not update the price book {}: {e}", path.display()))?;
	let mut t = format!("Price book: {} added, {} updated, {} skipped.", report.added.len(), report.updated.len(), report.skipped.len());
	if !report.skipped.is_empty() {
		let shown: Vec<String> = report.skipped.iter().take(25).map(|s| format!("row {} ({})", s.row, s.reason)).collect();
		t.push_str(&format!(" Skipped (index into rows): {}{}.", shown.join(", "), if report.skipped.len() > 25 { ", …" } else { "" }));
	}
	if !unpriced.is_empty() {
		t.push_str(&format!(" A price that was not a number was left out on rows {:?}.", unpriced.iter().take(25).collect::<Vec<_>>()));
	}
	if no_unit > 0 {
		t.push_str(&format!(
			" {no_unit} new {} a unit that is not a count, length, area or volume (e.g. LS, HR), so cannot price takeoff items.",
			if no_unit == 1 { "entry has" } else { "entries have" }
		));
	}
	t.push_str(&format!(" The book now has {} entries ({}).", size, path.display()));
	Ok(t)
}

// ── find_prices ────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct FindPricesArgs {
	#[serde(default)]
	pub query: String,
	pub limit: Option<usize>,
}

pub fn find_prices(ctx: &mut ToolCtx, a: FindPricesArgs) -> Result<ToolOutput, String> {
	find_in(&book_path(ctx), &a.query, a.limit.unwrap_or(20)).map(ToolOutput::text)
}

fn num(v: f64) -> String {
	format!("{v:.2}")
}

pub(crate) fn find_in(path: &Path, query: &str, limit: usize) -> Result<String, String> {
	let book = load(path)?;
	if book.entries.is_empty() {
		return Ok("The price book is empty. Import prices from a spreadsheet first (read_spreadsheet, then import_prices).".into());
	}
	let hits = book.find(query);
	if hits.is_empty() {
		return Ok(format!("No price matches '{query}' ({} entries in the book). Try fewer or other words.", book.entries.len()));
	}
	let limit = limit.clamp(1, 100);
	let mut t =
		format!("{} match(es) of {} entries{}:\n", hits.len(), book.entries.len(), if hits.len() > limit { format!(", first {limit}") } else { String::new() });
	for e in hits.iter().take(limit) {
		let mut parts = vec![e.id.clone(), e.code.clone().unwrap_or_else(|| "-".into()), e.description.clone(), e.unit.clone()];
		let mut price = String::new();
		if let Some(m) = e.material {
			price.push_str(&format!("mat {} ", num(m)));
		}
		if let Some(l) = e.labor {
			price.push_str(&format!("lab {} ", num(l)));
		}
		price.push_str(&format!("total {}", num(e.total)));
		parts.push(price);
		parts.push(e.trade.clone().unwrap_or_else(|| "-".into()));
		parts.push(e.source.clone().unwrap_or_else(|| "-".into()));
		t.push_str(&parts.join(" | "));
		t.push('\n');
	}
	t.push_str("(id | code | description | unit | prices | trade | source)");
	Ok(t)
}

// ── apply_prices ───────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct ApplyPricesArgs {
	#[serde(default)]
	pub assignments: Vec<Assignment>,
	#[serde(default)]
	pub sync: bool,
}

#[derive(Deserialize)]
pub struct Assignment {
	/// Category id or name.
	pub category_id: String,
	pub price_id: String,
}

pub fn apply_prices(ctx: &mut ToolCtx, a: ApplyPricesArgs) -> Result<ToolOutput, String> {
	let (text, changed) = apply_in(&book_path(ctx), &ctx.doc, a)?;
	if changed {
		ctx.emit(AgentEvent::DocChanged);
	}
	Ok(ToolOutput::text(text))
}

fn price_text(v: Option<f64>) -> String {
	v.map(num).unwrap_or_else(|| "none".into())
}

/// The unit each item's quantity is summarized in (category id → unit): its
/// measured total's unit, else, for an item with nothing measured yet, the
/// drawing's scale unit when every page agrees. None when it cannot be told
/// (mixed units, no scale).
fn takeoff_units(doc: &Document) -> std::collections::HashMap<String, String> {
	let scale_unit = {
		let mut keys = doc.data.page_scales.iter().map(|s| s.unit.clone());
		let first = keys.next();
		first.filter(|u| doc.data.page_scales.iter().all(|s| takeoff_core::geometry::unit_key(&s.unit) == takeoff_core::geometry::unit_key(u)))
	};
	let mut out = std::collections::HashMap::new();
	for line in takeoff_core::list::summary(doc) {
		let Some(id) = line.category_id else { continue };
		let mixed = line.warning.as_deref() == Some("mixed units");
		let unit = match line.kind {
			_ if mixed => None,
			takeoff_core::CategoryKind::Count => Some("ea".to_string()),
			_ if !line.unit.is_empty() => Some(line.unit),
			takeoff_core::CategoryKind::Length => scale_unit.clone(),
			takeoff_core::CategoryKind::Area => scale_unit.as_ref().map(|u| format!("{u}²")),
		};
		if let Some(u) = unit {
			out.insert(id, u);
		}
	}
	out
}

/// A warning when a price per `price_unit` does not multiply a total in the
/// item's unit directly (per m on an item measured in ft). The price is never
/// converted: `unit_cost` stays the book's total so a later sync agrees.
fn unit_warning(units: &std::collections::HashMap<String, String>, cat_id: &str, price_unit: &str) -> Option<String> {
	let tu = units.get(cat_id)?;
	(!pricebook::unit_fits(price_unit, tu)).then(|| {
		format!("  ⚠ price is per {price_unit}, item measured in {tu} — unit cost not converted; the cost column is wrong until the estimator fixes the unit")
	})
}

/// Returns the report and whether the takeoff changed.
pub(crate) fn apply_in(path: &Path, doc: &Mutex<Document>, a: ApplyPricesArgs) -> Result<(String, bool), String> {
	if a.assignments.is_empty() && !a.sync {
		return Err("give assignments, or sync: true to refresh linked items".into());
	}
	let book = load(path)?;
	let mut doc = doc.lock();
	let units = takeoff_units(&doc);
	let mut lines = Vec::new();
	let mut problems = Vec::new();
	// (category index, entry) to apply.
	let mut todo: Vec<(usize, &pricebook::PriceEntry)> = Vec::new();
	for asg in &a.assignments {
		let key = asg.category_id.trim();
		let Some(ci) =
			doc.data.categories.iter().position(|c| c.id == key).or_else(|| doc.data.categories.iter().position(|c| c.name.eq_ignore_ascii_case(key)))
		else {
			problems.push(format!("no takeoff item '{key}'"));
			continue;
		};
		let Some(entry) = book.get(asg.price_id.trim()) else {
			problems.push(format!("no price '{}' in the book (find_prices gives ids)", asg.price_id));
			continue;
		};
		let cat = &doc.data.categories[ci];
		if !pricebook::fits_kind(&entry.unit, cat.kind()) {
			problems.push(format!(
				"'{}' is a {} item; price {} '{}' is per {}, which does not fit it. Not applied",
				cat.name,
				format!("{:?}", cat.kind()).to_lowercase(),
				entry.id,
				entry.description,
				if entry.unit.is_empty() { "(no unit)" } else { &entry.unit }
			));
			continue;
		}
		todo.retain(|(i, _)| *i != ci);
		todo.push((ci, entry));
	}
	let mut sync_changes: Vec<(usize, &pricebook::PriceEntry)> = Vec::new();
	let mut orphans = Vec::new();
	let mut sync_warnings = Vec::new();
	if a.sync {
		for (ci, c) in doc.data.categories.iter().enumerate() {
			// Only pb_ ids are price-book links; others are platform links, left alone.
			let Some(id) = c.chest_item_id.as_deref().filter(|id| id.starts_with("pb_")) else { continue };
			if todo.iter().any(|(i, _)| *i == ci) {
				continue;
			}
			match book.get(id) {
				Some(e) if c.unit_cost != Some(e.total) => sync_changes.push((ci, e)),
				Some(e) => {
					if let Some(w) = unit_warning(&units, &c.id, &e.unit) {
						sync_warnings.push(format!("{}:\n{w}", c.name));
					}
				}
				None => orphans.push(c.name.clone()),
			}
		}
	}
	for (ci, e) in &todo {
		let c = &doc.data.categories[*ci];
		lines.push(format!("{}: {} → {} per {} ({} '{}')", c.name, price_text(c.unit_cost), num(e.total), e.unit, e.id, e.description));
		lines.extend(unit_warning(&units, &c.id, &e.unit));
	}
	for (ci, e) in &sync_changes {
		let c = &doc.data.categories[*ci];
		lines.push(format!("{}: {} → {} per {} (re-synced)", c.name, price_text(c.unit_cost), num(e.total), e.unit));
		lines.extend(unit_warning(&units, &c.id, &e.unit));
	}
	let changed = !todo.is_empty() || !sync_changes.is_empty();
	let priced = lines.iter().filter(|l| !l.starts_with("  ⚠")).count();
	if changed {
		let n = todo.len() + sync_changes.len();
		let ids: Vec<(String, pricebook::PriceEntry)> = todo.iter().map(|(ci, e)| (doc.data.categories[*ci].id.clone(), (*e).clone())).collect();
		let sync_ids: Vec<String> = sync_changes.iter().map(|(ci, _)| doc.data.categories[*ci].id.clone()).collect();
		doc.edit(&format!("AI: price {n} item(s)"), |d| {
			for (id, e) in &ids {
				if let Some(c) = d.categories.iter_mut().find(|c| &c.id == id) {
					pricebook::apply_to_category(e, c);
				}
			}
			for id in &sync_ids {
				if let Some(c) = d.categories.iter_mut().find(|c| &c.id == id) {
					book.sync_category(c);
				}
			}
		});
	}
	let mut t = if changed { format!("Priced {priced} item(s):\n{}", lines.join("\n")) } else { "No prices changed.".to_string() };
	if a.sync && sync_changes.is_empty() && orphans.is_empty() {
		t.push_str("\nLinked items are already at their price-book price.");
	}
	if !sync_warnings.is_empty() {
		t.push_str(&format!("\nLinked items whose unit differs from their price:\n{}", sync_warnings.join("\n")));
	}
	if !orphans.is_empty() {
		t.push_str(&format!("\nLinked to an entry no longer in the price book (kept their price): {}.", orphans.join(", ")));
	}
	if !problems.is_empty() {
		t.push_str(&format!("\nSkipped:\n- {}", problems.join("\n- ")));
	}
	Ok((t, changed))
}

#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::json;
	use takeoff_core::{Category, CategoryKind, TakeoffData};

	fn temp_dir() -> PathBuf {
		let d = std::env::temp_dir().join(format!("takeoff-pricing-{}", takeoff_core::new_id("t")));
		std::fs::create_dir_all(&d).unwrap();
		d
	}

	#[test]
	fn reads_an_xlsx_with_a_title_above_the_header() {
		let dir = temp_dir();
		let path = dir.join("prices.xlsx");
		let mut wb = rust_xlsxwriter::Workbook::new();
		let ws = wb.add_worksheet().set_name("Electrical").unwrap();
		ws.write(0, 0, "ACME price list 2026").unwrap();
		for (c, h) in ["Code", "Description", "Unit", "Material", "Labor"].iter().enumerate() {
			ws.write(2, c as u16, *h).unwrap();
		}
		ws.write(3, 0, "E-100").unwrap();
		ws.write(3, 1, "Duplex receptacle | 20A").unwrap();
		ws.write(3, 2, "EA").unwrap();
		ws.write(3, 3, 12.5).unwrap();
		ws.write(3, 4, 0.1 + 0.2).unwrap();
		wb.add_worksheet().set_name("Plumbing").unwrap().write(0, 0, "x").unwrap();
		wb.save(&path).unwrap();

		let t = read_table(&path, None, 0, 100).unwrap();
		assert!(t.contains("Sheets: 'Electrical', 'Plumbing'"), "{t}");
		assert!(t.contains("4 rows (1-4) x 5 columns (A-E)"), "{t}");
		assert!(t.contains("row | A | B | C | D | E"), "{t}");
		assert!(t.contains("3 | Code | Description | Unit | Material | Labor"), "{t}");
		assert!(t.contains("4 | E-100 | Duplex receptacle / 20A | EA | 12.5 | 0.3"), "{t}");
		assert!(t.contains("(1 blank row(s) left out)"), "{t}");
		assert!(t.ends_with("End of sheet."), "{t}");

		let t = read_table(&path, Some("plumbing"), 0, 100).unwrap();
		assert!(t.contains("Sheet 'Plumbing'"), "{t}");
		assert!(read_table(&path, Some("HVAC"), 0, 100).unwrap_err().contains("Electrical, Plumbing"));

		let t = read_table(&path, None, 2, 1).unwrap();
		assert!(t.contains("3 | Code") && !t.contains("4 | E-100"), "{t}");
		assert!(t.contains("More: offset 3."), "{t}");
		std::fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn reads_csv_with_quotes_and_semicolons() {
		let dir = temp_dir();
		let path = dir.join("prices.csv");
		std::fs::write(
			&path,
			"\u{feff}Code,Description,Unit,Total\r\nP-1,\"Lavatory, wall hung\",EA,\"$1,250.00\"\r\nP-2,\"Pipe \"\"copper\"\"\nType L\",LF,8\r\n",
		)
		.unwrap();
		let t = read_table(&path, None, 0, 100).unwrap();
		assert!(t.contains("1 | Code | Description | Unit | Total"), "{t}");
		assert!(t.contains("2 | P-1 | Lavatory, wall hung | EA | $1,250.00"), "{t}");
		assert!(t.contains("3 | P-2 | Pipe \"copper\" Type L | LF | 8"), "{t}");

		std::fs::write(&path, "Code;Desc;Unit;Price\nA;Thing, big;EA;3,50\n").unwrap();
		let t = read_table(&path, None, 0, 100).unwrap();
		assert!(t.contains("2 | A | Thing, big | EA | 3,50"), "{t}");
		std::fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn imports_into_the_book_and_finds_it() {
		let dir = temp_dir();
		let path = pricebook::path_in(&dir.join("cfg"));
		let args: ImportPricesArgs = serde_json::from_value(json!({
			"source": "/Users/x/Downloads/ACME prices.xlsx",
			"rows": [
				{"code": "E-100", "description": "Duplex receptacle", "unit": "EA", "material": "$12.50", "labor": 30},
				{"code": 200, "description": "EMT conduit 3/4\"", "unit": "LF", "total": 4.25, "trade": "Electrical"},
				{"description": "Mobilization", "unit": "LS", "total": 5000},
				{"description": "", "unit": "EA", "total": 1},
				{"description": "Mystery", "unit": "EA", "total": "call"}
			]
		}))
		.unwrap();
		let t = import_into(&path, args).unwrap();
		assert!(t.starts_with("Price book: 3 added, 0 updated, 2 skipped."), "{t}");
		assert!(t.contains("row 3 (no description)") && t.contains("row 4 (no price)"), "{t}");
		assert!(t.contains("not a number was left out on rows [4]"), "{t}");
		assert!(t.contains("1 new entry has a unit"), "{t}");

		let book = pricebook::load(&path).unwrap();
		assert_eq!(book.entries.len(), 3);
		let rec = &book.entries[0];
		assert_eq!((rec.total, rec.source.as_deref()), (42.5, Some("ACME prices.xlsx")));
		assert_eq!(book.entries[1].code.as_deref(), Some("200"));

		// Re-import updates by code.
		let args: ImportPricesArgs =
			serde_json::from_value(json!({"source": "b.csv", "rows": [{"code": "e-100", "description": "Duplex receptacle 20A", "unit": "EA", "total": 45}]}))
				.unwrap();
		assert!(import_into(&path, args).unwrap().starts_with("Price book: 0 added, 1 updated"));

		let f = find_in(&path, "receptacle", 20).unwrap();
		assert!(f.contains(&format!("{} | e-100 | Duplex receptacle 20A | EA | total 45.00 | - | b.csv", rec.id)), "{f}");
		assert!(find_in(&path, "toilet", 20).unwrap().starts_with("No price matches"));

		let too_many = ImportPricesArgs { source: "x".into(), rows: (0..=MAX_IMPORT_ROWS).map(|_| ImportRow::default()).collect() };
		assert!(import_into(&path, too_many).unwrap_err().contains("batches"));
		std::fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn apply_refuses_a_unit_that_does_not_fit_and_syncs_links() {
		let dir = temp_dir();
		let path = pricebook::path_in(&dir);
		let mut book = PriceBook::default();
		book.upsert(vec![
			PriceRow { code: Some("F-1".into()), description: "Carpet".into(), unit: "SF".into(), total: Some(4.5), ..Default::default() },
			PriceRow { code: Some("D-1".into()), description: "Door".into(), unit: "EA".into(), total: Some(900.0), ..Default::default() },
		]);
		pricebook::save(&path, &book).unwrap();
		let (carpet, door) = (book.entries[0].id.clone(), book.entries[1].id.clone());

		let mut data = TakeoffData::default();
		data.categories.push(Category::new("c_doors", "Doors", "#fff", CategoryKind::Count));
		data.categories.push(Category::new("c_floor", "Flooring", "#fff", CategoryKind::Area));
		// Linked to the platform, not the price book: sync leaves it alone.
		let mut platform = Category::new("c_plat", "Platform", "#fff", CategoryKind::Count);
		platform.chest_item_id = Some("ci_123".into());
		data.categories.push(platform);
		let doc = Mutex::new(Document::new(data, vec![(612.0, 792.0)], "t"));

		let args = ApplyPricesArgs {
			assignments: vec![
				Assignment { category_id: "Doors".into(), price_id: carpet.clone() },
				Assignment { category_id: "c_floor".into(), price_id: carpet.clone() },
				Assignment { category_id: "c_nope".into(), price_id: door.clone() },
			],
			sync: false,
		};
		let (t, changed) = apply_in(&path, &doc, args).unwrap();
		assert!(changed);
		assert!(t.contains("Flooring: none → 4.50 per SF"), "{t}");
		assert!(t.contains("'Doors' is a count item") && t.contains("Not applied"), "{t}");
		assert!(t.contains("no takeoff item 'c_nope'"), "{t}");
		{
			let d = doc.lock();
			assert_eq!(d.data.categories[0].unit_cost, None);
			assert_eq!(d.data.categories[1].unit_cost, Some(4.5));
			assert_eq!(d.data.categories[1].chest_item_id.as_deref(), Some(carpet.as_str()));
		}

		// The book changes; sync carries it to the linked item.
		book.upsert(vec![PriceRow { code: Some("F-1".into()), description: "Carpet".into(), unit: "SF".into(), total: Some(5.0), ..Default::default() }]);
		pricebook::save(&path, &book).unwrap();
		let (t, changed) = apply_in(&path, &doc, ApplyPricesArgs { assignments: vec![], sync: true }).unwrap();
		assert!(changed && t.contains("Flooring: 4.50 → 5.00 per SF (re-synced)"), "{t}");
		assert!(!t.contains("no longer in the price book"), "{t}");
		assert_eq!(doc.lock().data.categories[1].unit_cost, Some(5.0));
		let (t, changed) = apply_in(&path, &doc, ApplyPricesArgs { assignments: vec![], sync: true }).unwrap();
		assert!(!changed && t.contains("already at their price-book price"), "{t}");
		std::fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn apply_warns_when_the_price_unit_differs_from_the_measured_unit() {
		use takeoff_core::{Measurement, MeasurementType, PageScale, Point};
		let dir = temp_dir();
		let path = pricebook::path_in(&dir);
		let mut book = PriceBook::default();
		book.upsert(vec![
			PriceRow { code: Some("P-1".into()), description: "Pipe".into(), unit: "m".into(), total: Some(30.0), ..Default::default() },
			PriceRow { code: Some("P-2".into()), description: "Pipe".into(), unit: "LF".into(), total: Some(9.0), ..Default::default() },
			PriceRow { code: Some("S-1".into()), description: "Slab".into(), unit: "m²".into(), total: Some(80.0), ..Default::default() },
		]);
		pricebook::save(&path, &book).unwrap();
		let (per_m, per_lf, per_m2) = (book.entries[0].id.clone(), book.entries[1].id.clone(), book.entries[2].id.clone());

		let mut data = TakeoffData::default();
		data.page_scales.push(PageScale { page: 1, p1: Point { x: 0.0, y: 0.0 }, p2: Point { x: 0.5, y: 0.0 }, distance: 50.0, unit: "ft".into() });
		data.categories.push(Category::new("c_pipe", "Pipe", "#fff", CategoryKind::Length));
		data.categories.push(Category::new("c_pipe2", "Pipe 2", "#fff", CategoryKind::Length));
		data.categories.push(Category::new("c_slab", "Slab", "#fff", CategoryKind::Area));
		let mut m = Measurement::new("m_1", 1, MeasurementType::Length, vec![Point { x: 0.1, y: 0.1 }, Point { x: 0.4, y: 0.1 }]);
		m.category_id = Some("c_pipe".into());
		data.measurements.push(m);
		let doc = Mutex::new(Document::new(data, vec![(612.0, 792.0)], "t"));

		let asg = |c: &str, p: &str| Assignment { category_id: c.into(), price_id: p.into() };
		let args = ApplyPricesArgs { assignments: vec![asg("c_pipe", &per_m), asg("c_pipe2", &per_lf), asg("c_slab", &per_m2)], sync: false };
		let (t, changed) = apply_in(&path, &doc, args).unwrap();
		assert!(changed && t.starts_with("Priced 3 item(s)"), "{t}");
		// Measured in ft (from its measurement); ft² for the unmeasured area (the page scale).
		assert!(t.contains("⚠ price is per m, item measured in ft — unit cost not converted"), "{t}");
		assert!(t.contains("⚠ price is per m², item measured in ft² — unit cost not converted"), "{t}");
		assert_eq!(t.matches('⚠').count(), 2, "{t}");
		// Never converted: the book's price stays, so a sync agrees with it.
		assert_eq!(doc.lock().data.categories[0].unit_cost, Some(30.0));

		let (t, changed) = apply_in(&path, &doc, ApplyPricesArgs { assignments: vec![], sync: true }).unwrap();
		assert!(!changed, "{t}");
		assert!(t.contains("Linked items whose unit differs from their price:\nPipe:\n  ⚠ price is per m, item measured in ft"), "{t}");
		assert!(t.contains("Slab:\n  ⚠ price is per m²"), "{t}");
		std::fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn money_reads_either_decimal_separator() {
		let cases: &[(&str, Option<f64>)] = &[
			("12.5", Some(12.5)),
			("$1,250.00", Some(1250.0)),
			("1,250", Some(1250.0)),
			("1,234,567", Some(1234567.0)),
			("3,50", Some(3.5)),
			("1,25", Some(1.25)),
			("1,5 €", Some(1.5)),
			("1.234,50", Some(1234.5)),
			("1.234.567,8", Some(1234567.8)),
			("1.234.567", Some(1234567.0)),
			("1'234.50", Some(1234.5)),
			("-4,00", Some(-4.0)),
			("1,2345", None),
			("12,34,5", None),
			("1.2.3", None),
			("1,23.4", None),
			("call", None),
		];
		for (s, want) in cases {
			assert_eq!(parse_money(s), *want, "{s}");
		}
	}

	#[test]
	fn column_names() {
		assert_eq!([0, 25, 26, 27, 701, 702].map(col_name), ["A", "Z", "AA", "AB", "ZZ", "AAA"]);
	}
}
