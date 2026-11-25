//! The Markups List: one row per item with Bluebeam-style columns, plus the
//! per-item summary (counts, totals, cost) and CSV and Excel export of both.

use std::collections::BTreeMap;

use crate::doc::{Document, ItemRef};
use crate::model::*;
use crate::time::date_from_ms;
use crate::units::{format_quantity, group_thousands};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RowKind {
	Count,
	Length,
	Perimeter,
	Area,
	Angle,
	Annotation(AnnotationKindKey),
}

/// `AnnotationKind` with an order, for sorting rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AnnotationKindKey(pub u8);

impl RowKind {
	pub fn label(self) -> &'static str {
		match self {
			RowKind::Count => "Count",
			RowKind::Length => "Length",
			RowKind::Perimeter => "Perimeter",
			RowKind::Area => "Area",
			RowKind::Angle => "Angle",
			RowKind::Annotation(k) => AnnotationKind::ALL[k.0 as usize].label(),
		}
	}
}

#[derive(Debug, Clone, PartialEq)]
pub struct MarkupRow {
	pub item: ItemRef,
	pub kind: RowKind,
	pub page: u32,
	/// Category name, or the annotation's subject.
	pub subject: String,
	pub category_id: Option<String>,
	pub color: String,
	/// Badge number within the category (marks and measurements).
	pub number: Option<u32>,
	pub label: String,
	pub value: Option<f64>,
	pub unit: String,
	pub quantity: String,
	/// Areas: perimeter; with depth: volume.
	pub extra: String,
	pub author: String,
	pub date: String,
	pub modified_ms: i64,
	/// Pending/Confirmed for AI marks, else the review status.
	pub status: String,
	pub layer: String,
	pub note: String,
	pub source: &'static str,
	pub fields: BTreeMap<String, String>,
	pub locked: bool,
	pub hidden: bool,
	/// The deepest space it is in, and that space's full path ("Level 2 › Unit 204").
	pub space_id: Option<String>,
	pub space: String,
}

const UNGROUPED_COLOR: &str = "#22D3EE";

pub fn rows(doc: &Document) -> Vec<MarkupRow> {
	let d = &doc.data;
	let disp = &d.display;
	let mark_seq = crate::numbering::mark_seq(&d.marks);
	let meas_seq = crate::numbering::measurement_seq(&d.measurements);
	let cat = |id: &Option<String>| id.as_deref().and_then(|i| d.category(i));
	let spaces = crate::spaces::Spaces::new(d);
	let names: std::collections::HashMap<&str, String> = d.spaces.iter().map(|s| (s.id.as_str(), spaces.path_name(&s.id))).collect();
	let space_of = |s: Option<&Space>| (s.map(|s| s.id.clone()), s.and_then(|s| names.get(s.id.as_str()).cloned()).unwrap_or_default());
	let mut out = Vec::with_capacity(d.marks.len() + d.measurements.len() + d.annotations.len());

	for m in &d.marks {
		let c = cat(&m.category_id);
		let (space_id, space) = space_of(spaces.of_mark(m));
		out.push(MarkupRow {
			item: ItemRef::Mark(m.id.clone()),
			kind: RowKind::Count,
			page: m.page,
			subject: c.map(|c| c.name.clone()).unwrap_or_else(|| "Count".into()),
			category_id: m.category_id.clone(),
			color: c.map(|c| c.color.clone()).unwrap_or_else(|| UNGROUPED_COLOR.into()),
			number: mark_seq.get(&m.id).copied(),
			label: String::new(),
			value: Some(1.0),
			unit: "ea".into(),
			quantity: "1 ea".into(),
			extra: String::new(),
			author: m.meta.author.clone().unwrap_or_else(|| if m.source == Source::Ai { "AI".into() } else { String::new() }),
			date: m.meta.created_at.map(date_from_ms).unwrap_or_default(),
			modified_ms: m.meta.modified_at.unwrap_or(0),
			status: m.meta.review.clone().unwrap_or_else(|| match m.status {
				MarkStatus::Pending => "Pending".into(),
				MarkStatus::Confirmed => "Confirmed".into(),
			}),
			layer: m.meta.layer.clone().unwrap_or_default(),
			note: m.note.clone().unwrap_or_default(),
			source: if m.source == Source::Ai { "AI" } else { "User" },
			fields: m.fields.clone().unwrap_or_default(),
			locked: m.meta.locked,
			hidden: c.is_some_and(|c| c.hidden),
			space_id,
			space,
		});
	}
	// `probe_*` are the agent's transient check shapes, not takeoff items.
	for m in d.measurements.iter().filter(|m| !m.id.starts_with("probe_")) {
		let c = cat(&m.category_id);
		let q = doc.quantity(m);
		let (space_id, space) = space_of(spaces.of_measurement(m));
		let kind = match m.kind {
			MeasurementType::Length if m.closed => RowKind::Perimeter,
			MeasurementType::Length => RowKind::Length,
			MeasurementType::Area => RowKind::Area,
			MeasurementType::Angle => RowKind::Angle,
		};
		let extra = q
			.as_ref()
			.map(|q| {
				let mut parts = vec![];
				if let Some(p) = q.perimeter {
					parts.push(format!("P {}", format_quantity(p, &q.base_unit, disp)));
				}
				if let Some(v) = q.volume {
					parts.push(format!("V {}", format_quantity(v, &format!("{}³", q.base_unit), disp)));
				}
				parts.join(" · ")
			})
			.unwrap_or_default();
		out.push(MarkupRow {
			item: ItemRef::Measurement(m.id.clone()),
			kind,
			page: m.page,
			subject: c.map(|c| c.name.clone()).unwrap_or_else(|| kind.label().into()),
			category_id: m.category_id.clone(),
			color: m.color.clone().or_else(|| c.map(|c| c.color.clone())).unwrap_or_else(|| UNGROUPED_COLOR.into()),
			number: meas_seq.get(&m.id).copied(),
			label: m.label.clone().unwrap_or_default(),
			value: q.as_ref().map(|q| q.value),
			unit: q.as_ref().map(|q| q.unit.clone()).unwrap_or_default(),
			quantity: q.as_ref().map(|q| format_quantity(q.value, &q.unit, disp)).unwrap_or_else(|| "no scale".into()),
			extra,
			author: m.meta.author.clone().unwrap_or_else(|| if m.source == Some(Source::Ai) { "AI".into() } else { String::new() }),
			date: m.meta.created_at.map(date_from_ms).unwrap_or_default(),
			modified_ms: m.meta.modified_at.unwrap_or(0),
			status: m.meta.review.clone().unwrap_or_default(),
			layer: m.meta.layer.clone().unwrap_or_default(),
			note: m.note.clone().unwrap_or_default(),
			source: if m.source == Some(Source::Ai) { "AI" } else { "User" },
			fields: m.fields.clone().unwrap_or_default(),
			locked: m.meta.locked,
			hidden: c.is_some_and(|c| c.hidden),
			space_id,
			space,
		});
	}
	for a in &d.annotations {
		let k = AnnotationKind::ALL.iter().position(|k| *k == a.kind).unwrap_or(0) as u8;
		let (space_id, space) = space_of(spaces.of_annotation(a));
		out.push(MarkupRow {
			item: ItemRef::Annotation(a.id.clone()),
			kind: RowKind::Annotation(AnnotationKindKey(k)),
			page: a.page,
			subject: a.subject.clone().unwrap_or_else(|| a.kind.label().into()),
			category_id: None,
			color: a.style.stroke.clone(),
			number: None,
			label: a.text.clone().unwrap_or_default(),
			value: None,
			unit: String::new(),
			quantity: String::new(),
			extra: String::new(),
			author: a.meta.author.clone().unwrap_or_else(|| if a.source == Some(Source::Ai) { "AI".into() } else { String::new() }),
			date: a.meta.created_at.map(date_from_ms).unwrap_or_default(),
			modified_ms: a.meta.modified_at.unwrap_or(0),
			status: a.meta.review.clone().unwrap_or_default(),
			layer: a.meta.layer.clone().unwrap_or_default(),
			note: a.note.clone().unwrap_or_default(),
			source: if a.source == Some(Source::Ai) { "AI" } else { "User" },
			fields: BTreeMap::new(),
			locked: a.meta.locked,
			hidden: false,
			space_id,
			space,
		});
	}
	out
}

/// One line of the takeoff summary: everything in one item (category).
#[derive(Debug, Clone, PartialEq)]
pub struct SummaryLine {
	pub category_id: Option<String>,
	pub name: String,
	pub color: String,
	pub kind: CategoryKind,
	pub items: usize,
	pub pending: usize,
	/// Count for count items, summed value for length/area.
	pub total: f64,
	pub unit: String,
	pub total_text: String,
	/// Areas: summed volume when depths are set.
	pub volume: Option<f64>,
	/// The item's waste allowance in percent (10.0 = 10%), when set and valid.
	pub waste_pct: Option<f64>,
	/// What to order, in `unit`: `total × (1 + waste_pct/100)`; equals `total` without waste.
	/// In the whole-drawing [`summary`] a count item's order is rounded up to whole pieces
	/// (you can't order 61.2 doors). Partial summaries ([`summary_where`], each space of
	/// [`summary_by_space`]) carry the unrounded share instead, because the order is placed
	/// once for the drawing: 5 rooms × 1 door at 10% is 6 doors, not 5 × 2.
	pub order_qty: f64,
	pub unit_cost: Option<f64>,
	/// `unit_cost × order_qty` (waste included).
	pub cost: Option<f64>,
	/// Mixed units or unscaled pages → the total is partial.
	pub warning: Option<String>,
}

/// The whole drawing's summary: what gets ordered, count orders rounded up to whole pieces.
pub fn summary(doc: &Document) -> Vec<SummaryLine> {
	summary_lines(doc, |_, _| true, true)
}

/// The summary of only the marks and measurements `keep(id, page)` lets through: a share
/// of the drawing, so count orders are NOT rounded up (the order is placed once, in
/// [`summary`]); the shares add up to the whole drawing's unrounded order.
pub fn summary_where(doc: &Document, keep: impl Fn(&str, u32) -> bool) -> Vec<SummaryLine> {
	summary_lines(doc, keep, false)
}

/// `whole`: round count orders up (the whole drawing); otherwise the unrounded share.
fn summary_lines(doc: &Document, keep: impl Fn(&str, u32) -> bool, whole: bool) -> Vec<SummaryLine> {
	let d = &doc.data;
	let disp = &d.display;
	let mut out: Vec<SummaryLine> = Vec::new();
	let mut keys: Vec<Option<&Category>> = d.categories.iter().map(Some).collect();
	keys.push(None);
	for c in keys {
		let cid = c.map(|c| c.id.clone());
		let marks: Vec<&Mark> = d.marks.iter().filter(|m| m.category_id == cid && keep(&m.id, m.page)).collect();
		let meas: Vec<&Measurement> =
			d.measurements.iter().filter(|m| m.category_id == cid && m.kind != MeasurementType::Angle && keep(&m.id, m.page)).collect();
		if c.is_none() && marks.is_empty() && meas.is_empty() {
			continue;
		}
		let kind = c.map(|c| c.kind()).unwrap_or(if marks.is_empty() { CategoryKind::Length } else { CategoryKind::Count });
		let (mut total, mut unit, mut warning, mut volume) = (0.0, String::new(), None, None::<f64>);
		if kind == CategoryKind::Count {
			total = marks.len() as f64;
			unit = "ea".into();
		} else {
			let mut unscaled = 0;
			for m in &meas {
				match doc.quantity(m) {
					Some(q) => {
						if unit.is_empty() {
							unit = q.unit.clone();
						}
						if crate::geometry::unit_key(&q.unit) != crate::geometry::unit_key(&unit) {
							warning = Some("mixed units".into());
							continue;
						}
						total += q.value;
						if let Some(v) = q.volume {
							*volume.get_or_insert(0.0) += v;
						}
					}
					None => unscaled += 1,
				}
			}
			if unscaled > 0 {
				warning = Some(format!("{unscaled} not scaled"));
			}
		}
		let items = if kind == CategoryKind::Count { marks.len() } else { meas.len() };
		let unit_cost = c.and_then(|c| c.unit_cost);
		let waste_pct = c.and_then(Category::waste);
		let order = if whole { order_qty(total, waste_pct, kind) } else { raw_order_qty(total, waste_pct) };
		out.push(SummaryLine {
			category_id: cid,
			name: c.map(|c| c.name.clone()).unwrap_or_else(|| "Ungrouped".into()),
			color: c.map(|c| c.color.clone()).unwrap_or_else(|| UNGROUPED_COLOR.into()),
			kind,
			items,
			pending: marks.iter().filter(|m| m.status == MarkStatus::Pending).count(),
			total,
			total_text: if unit.is_empty() { "—".into() } else { group_thousands(&format_quantity(total, &unit, disp)) },
			unit,
			volume,
			waste_pct,
			order_qty: order,
			unit_cost,
			cost: unit_cost.map(|u| u * order),
			warning,
		});
	}
	out
}

/// The quantity to order: `total × (1 + waste_pct/100)`. Negative or
/// non-finite waste counts as none, so this returns `total` then. Count items
/// order whole units: the result is rounded up (60 doors + 2% → 61, not 61.2),
/// so the cost, the summary and every export price whole pieces.
pub fn order_qty(total: f64, waste_pct: Option<f64>, kind: CategoryKind) -> f64 {
	let q = raw_order_qty(total, waste_pct);
	if kind == CategoryKind::Count { ceil_count(q) } else { q }
}

/// `total × (1 + waste_pct/100)`, never rounded: a share of an order, or what is
/// summed across spaces or drawings before rounding up once.
pub fn raw_order_qty(total: f64, waste_pct: Option<f64>) -> f64 {
	match waste_pct.filter(|w| w.is_finite() && *w >= 0.0) {
		Some(w) => total * (1.0 + w / 100.0),
		None => total,
	}
}

/// Rounds a piece count up to a whole number, ignoring float noise: 61.000000001
/// stays 61 and 60 × 1.0 stays 60, while 61.2 becomes 62.
pub fn ceil_count(v: f64) -> f64 {
	if !v.is_finite() {
		return v;
	}
	(v - 1e-6).ceil().max(0.0)
}

/// A quantity for export: whole numbers for counts ("ea"), two decimals otherwise,
/// so a CSV reads 237.07, not 237.07040946740833.
pub fn export_qty(v: f64, unit: &str) -> f64 {
	if unit == "ea" { v.round() } else { round2(v) }
}

fn round2(v: f64) -> f64 {
	(v * 100.0).round() / 100.0
}

/// The estimate built on the summary's cost. Money in the drawing's currency;
/// `markup_pct` and `margin_pct` in percent (27.05 = 27.05%).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EstimateTotals {
	/// Sum of the line costs (unit cost × order qty, so waste included).
	pub subtotal: f64,
	pub contingency: f64,
	pub overhead: f64,
	pub profit: f64,
	/// Subtotal + contingency + overhead + profit.
	pub pre_tax: f64,
	pub tax: f64,
	/// Pre-tax + tax.
	pub sell: f64,
	/// (pre-tax − subtotal) / subtotal × 100; None when the subtotal is 0.
	pub markup_pct: Option<f64>,
	/// (pre-tax − subtotal) / pre-tax × 100; None when the pre-tax total is 0.
	pub margin_pct: Option<f64>,
}

/// The drawing's estimate: its summary's costs with `data.estimate`'s markups.
pub fn estimate(doc: &Document) -> EstimateTotals {
	estimate_lines(&summary(doc), &doc.data.estimate)
}

/// The estimate from summary lines and settings. Markups compound, in this order:
/// 1. subtotal = Σ line cost (waste included)
/// 2. contingency = contingency% × subtotal
/// 3. overhead = overhead% × (subtotal + contingency)
/// 4. profit = profit% × (subtotal + contingency + overhead)
/// 5. pre-tax = subtotal + contingency + overhead + profit
/// 6. tax = tax% × pre-tax; sell = pre-tax + tax
///
/// Markup and margin are both measured on the pre-tax total (tax isn't income).
/// Negative or non-finite percents count as 0.
pub fn estimate_lines(lines: &[SummaryLine], settings: &EstimateSettings) -> EstimateTotals {
	let e = settings.sanitized();
	let subtotal: f64 = lines.iter().filter_map(|l| l.cost).sum();
	let contingency = subtotal * e.contingency_pct / 100.0;
	let overhead = (subtotal + contingency) * e.overhead_pct / 100.0;
	let profit = (subtotal + contingency + overhead) * e.profit_pct / 100.0;
	let pre_tax = subtotal + contingency + overhead + profit;
	let tax = pre_tax * e.tax_pct / 100.0;
	let added = pre_tax - subtotal;
	EstimateTotals {
		subtotal,
		contingency,
		overhead,
		profit,
		pre_tax,
		tax,
		sell: pre_tax + tax,
		markup_pct: (subtotal != 0.0).then(|| added / subtotal * 100.0),
		margin_pct: (pre_tax != 0.0).then(|| added / pre_tax * 100.0),
	}
}

/// One exported cell: CSV writes it as text, Excel as a typed cell.
#[derive(Debug, Clone, PartialEq)]
enum Cell {
	Text(String),
	Num(f64),
	/// Two decimals in CSV, `#,##0.00` in Excel.
	Money(f64),
	Empty,
}

impl Cell {
	fn text(s: impl Into<String>) -> Self {
		let s = s.into();
		if s.is_empty() { Cell::Empty } else { Cell::Text(s) }
	}
	fn csv(&self) -> String {
		match self {
			Cell::Text(s) => s.clone(),
			Cell::Num(v) => format!("{v}"),
			Cell::Money(v) => format!("{v:.2}"),
			Cell::Empty => String::new(),
		}
	}
}

const ROW_HEADER: [&str; 16] = ["Page", "Space", "Type", "Subject", "#", "Label", "Quantity", "Value", "Unit", "Extra", "Author", "Date", "Status", "Layer", "Source", "Note"];
const SUMMARY_HEADER: [&str; 11] = ["Item", "Type", "Count", "Quantity", "Unit", "Waste %", "Order qty", "Volume", "Unit cost", "Cost", "Note"];
/// The Cost column in the summary table (the By space table has it one to the right).
const SUMMARY_COST_COL: usize = 9;

/// The Markups List as a header and cells, custom columns included: what both exports write.
fn row_table(doc: &Document, rows: &[MarkupRow]) -> (Vec<String>, Vec<Vec<Cell>>) {
	let custom = &doc.data.custom_fields;
	let mut header: Vec<String> = ROW_HEADER.iter().map(|s| s.to_string()).collect();
	header.extend(custom.iter().map(|f| f.name.clone()));
	let body = rows
		.iter()
		.map(|r| {
			let mut cells = vec![
				Cell::Num(r.page as f64),
				Cell::text(r.space.clone()),
				Cell::text(r.kind.label()),
				Cell::text(r.subject.clone()),
				r.number.map(|n| Cell::Num(n as f64)).unwrap_or(Cell::Empty),
				Cell::text(r.label.clone()),
				Cell::text(r.quantity.clone()),
				r.value.map(Cell::Num).unwrap_or(Cell::Empty),
				Cell::text(r.unit.clone()),
				Cell::text(r.extra.clone()),
				Cell::text(r.author.clone()),
				Cell::text(r.date.clone()),
				Cell::text(r.status.clone()),
				Cell::text(r.layer.clone()),
				Cell::text(r.source),
				Cell::text(r.note.clone()),
			];
			cells.extend(custom.iter().map(|f| Cell::text(r.fields.get(&f.id).cloned().unwrap_or_default())));
			cells
		})
		.collect();
	(header, body)
}

fn summary_table(lines: &[SummaryLine]) -> (Vec<String>, Vec<Vec<Cell>>) {
	summary_table_of(lines, false)
}

/// `shares`: the lines are parts of an order (per space), so a count's order quantity
/// keeps two decimals (1.1 ea) instead of whole pieces.
fn summary_table_of(lines: &[SummaryLine], shares: bool) -> (Vec<String>, Vec<Vec<Cell>>) {
	let body = lines
		.iter()
		.map(|l| {
			vec![
				Cell::text(l.name.clone()),
				Cell::text(format!("{:?}", l.kind)),
				Cell::Num(l.items as f64),
				Cell::Num(export_qty(l.total, &l.unit)),
				Cell::text(l.unit.clone()),
				l.waste_pct.map(|w| Cell::Num(round4(w))).unwrap_or(Cell::Empty),
				Cell::Num(if shares { round2(l.order_qty) } else { export_qty(l.order_qty, &l.unit) }),
				l.volume.map(|v| Cell::Num(round2(v))).unwrap_or(Cell::Empty),
				l.unit_cost.map(Cell::Money).unwrap_or(Cell::Empty),
				l.cost.map(|v| Cell::Money(round2(v))).unwrap_or(Cell::Empty),
				Cell::text(l.warning.clone().unwrap_or_default()),
			]
		})
		.collect();
	(SUMMARY_HEADER.iter().map(|s| s.to_string()).collect(), body)
}

/// Four decimals, so a waste of 7.5% exports as 7.5, not 7.500000000000001.
fn round4(v: f64) -> f64 {
	(v * 10_000.0).round() / 10_000.0
}

/// A percent for a row label: "5", "7.5".
pub(crate) fn pct_label(v: f64) -> String {
	let r = (v * 100.0).round() / 100.0;
	format!("{r}")
}

/// The estimate rows under the summary's total: label first, amount in the Cost
/// column. None when every markup is 0, so plain exports stay as they were.
fn estimate_footer(lines: &[SummaryLine], settings: &EstimateSettings) -> Vec<Vec<Cell>> {
	if settings.is_zero() {
		return vec![];
	}
	let e = settings.sanitized();
	let t = estimate_lines(lines, settings);
	let rows = [
		("Subtotal".to_string(), Cell::Money(t.subtotal)),
		(format!("Contingency {}%", pct_label(e.contingency_pct)), Cell::Money(t.contingency)),
		(format!("Overhead {}%", pct_label(e.overhead_pct)), Cell::Money(t.overhead)),
		(format!("Profit {}%", pct_label(e.profit_pct)), Cell::Money(t.profit)),
		(format!("Tax {}%", pct_label(e.tax_pct)), Cell::Money(t.tax)),
		("Sell price".to_string(), Cell::Money(t.sell)),
		("Markup %".to_string(), t.markup_pct.map(|v| Cell::Num(round2(v))).unwrap_or(Cell::Empty)),
		("Margin %".to_string(), t.margin_pct.map(|v| Cell::Num(round2(v))).unwrap_or(Cell::Empty)),
	];
	rows.into_iter()
		.map(|(label, v)| {
			let mut cells = vec![Cell::Empty; SUMMARY_HEADER.len()];
			cells[0] = Cell::Text(label);
			cells[SUMMARY_COST_COL] = v;
			cells
		})
		.collect()
}

/// The summary for one space (or for what is in no space).
#[derive(Debug, Clone, PartialEq)]
pub struct SpaceSummary {
	pub space_id: Option<String>,
	/// Full path, or "No space".
	pub name: String,
	pub color: String,
	pub page: Option<u32>,
	pub depth: usize,
	/// Only the items with something in this space. Shares of the drawing's order, so a
	/// count's `order_qty` and `cost` aren't rounded up to whole pieces here.
	pub lines: Vec<SummaryLine>,
}

/// The summary per space: every quantity counts once, in its deepest space,
/// so the groups add up to the whole summary. Spaces in tree order; empty
/// ones left out; "No space" last.
pub fn summary_by_space(doc: &Document) -> Vec<SpaceSummary> {
	let d = &doc.data;
	let spaces = crate::spaces::Spaces::new(d);
	let of = spaces.attribute(d);
	let mut out = Vec::new();
	let used = |l: &SummaryLine| l.items > 0;
	for (s, depth) in spaces.tree() {
		let lines: Vec<SummaryLine> = summary_where(doc, |id, _| of.get(id) == Some(&s.id)).into_iter().filter(used).collect();
		if !lines.is_empty() {
			out.push(SpaceSummary { space_id: Some(s.id.clone()), name: spaces.path_name(&s.id), color: s.color.clone(), page: Some(s.page), depth, lines });
		}
	}
	let lines: Vec<SummaryLine> = summary_where(doc, |id, _| !of.contains_key(id)).into_iter().filter(used).collect();
	if !lines.is_empty() {
		out.push(SpaceSummary { space_id: None, name: "No space".into(), color: UNGROUPED_COLOR.into(), page: None, depth: 0, lines });
	}
	out
}

fn csv_cell(s: &str) -> String {
	if s.contains([',', '"', '\n', '\r']) {
		format!("\"{}\"", s.replace('"', "\"\""))
	} else {
		s.to_string()
	}
}

fn csv_line(cells: &[String]) -> String {
	cells.iter().map(|c| csv_cell(c)).collect::<Vec<_>>().join(",")
}

fn table_csv((header, body): (Vec<String>, Vec<Vec<Cell>>)) -> String {
	let mut out = csv_line(&header);
	for cells in body {
		out.push('\n');
		out.push_str(&csv_line(&cells.iter().map(Cell::csv).collect::<Vec<_>>()));
	}
	out.push('\n');
	out
}

/// Markups List as CSV, custom columns included.
pub fn rows_csv(doc: &Document, rows: &[MarkupRow]) -> String {
	table_csv(row_table(doc, rows))
}

/// The quantity summary as CSV (no estimate rows).
pub fn summary_csv(lines: &[SummaryLine]) -> String {
	summary_csv_with(lines, &EstimateSettings::default())
}

/// The quantity summary as CSV, with the estimate rows (Subtotal … Margin %) at the
/// end when any of `estimate`'s percents is non-zero.
pub fn summary_csv_with(lines: &[SummaryLine], estimate: &EstimateSettings) -> String {
	let (header, mut body) = summary_table(lines);
	body.extend(estimate_footer(lines, estimate));
	table_csv((header, body))
}

fn xlsx_err(e: rust_xlsxwriter::XlsxError) -> String {
	format!("couldn't write the workbook: {e}")
}

/// One sheet: bold header row frozen at the top, then the cells, typed. `total` adds a bold
/// row with that label and the sum of the money in column `total.1`; `footer` rows follow
/// it, labels bold.
fn xlsx_sheet(
	wb: &mut rust_xlsxwriter::Workbook,
	name: &str,
	(header, body): (Vec<String>, Vec<Vec<Cell>>),
	total: Option<(&str, u16)>,
	footer: &[Vec<Cell>],
) -> Result<(), String> {
	use rust_xlsxwriter::Format;
	let bold = Format::new().set_bold();
	let money = Format::new().set_num_format("#,##0.00");
	let ws = wb.add_worksheet().set_name(name).map_err(xlsx_err)?;
	for (c, h) in header.iter().enumerate() {
		ws.write_string_with_format(0, c as u16, h, &bold).map_err(xlsx_err)?;
	}
	let mut sum = None::<f64>;
	for (r, cells) in body.iter().enumerate() {
		let r = r as u32 + 1;
		for (c, cell) in cells.iter().enumerate() {
			let c = c as u16;
			match cell {
				Cell::Text(s) => ws.write_string(r, c, s).map(|_| ()),
				Cell::Num(v) => ws.write_number(r, c, *v).map(|_| ()),
				Cell::Money(v) => {
					if total.is_some_and(|t| t.1 == c) {
						*sum.get_or_insert(0.0) += v;
					}
					ws.write_number_with_format(r, c, *v, &money).map(|_| ())
				}
				Cell::Empty => Ok(()),
			}
			.map_err(xlsx_err)?;
		}
	}
	let mut r = body.len() as u32 + 1;
	if let (Some((label, col)), Some(sum)) = (total, sum) {
		ws.write_string_with_format(r, 0, label, &bold).map_err(xlsx_err)?;
		ws.write_number_with_format(r, col, sum, &money.clone().set_bold()).map_err(xlsx_err)?;
		r += 1;
	}
	for cells in footer {
		for (c, cell) in cells.iter().enumerate() {
			let c = c as u16;
			match cell {
				Cell::Text(s) => ws.write_string_with_format(r, c, s, &bold).map(|_| ()),
				Cell::Num(v) => ws.write_number(r, c, *v).map(|_| ()),
				Cell::Money(v) => ws.write_number_with_format(r, c, *v, &money).map(|_| ()),
				Cell::Empty => Ok(()),
			}
			.map_err(xlsx_err)?;
		}
		r += 1;
	}
	ws.set_freeze_panes(1, 0).map_err(xlsx_err)?;
	ws.autofit();
	Ok(())
}

/// Markups List as an Excel workbook: a *Markups* sheet with the CSV's columns, a *Summary*
/// sheet with the quantity summary's, and with spaces a *By space* sheet. Pages, numbers,
/// values, counts and costs are numbers.
pub fn rows_xlsx(doc: &Document, rows: &[MarkupRow]) -> Result<Vec<u8>, String> {
	let mut wb = rust_xlsxwriter::Workbook::new();
	xlsx_sheet(&mut wb, "Markups", row_table(doc, rows), None, &[])?;
	let lines = summary(doc);
	xlsx_sheet(&mut wb, "Summary", summary_table(&lines), Some(("Total", SUMMARY_COST_COL as u16)), &estimate_footer(&lines, &doc.data.estimate))?;
	if !doc.data.spaces.is_empty() {
		xlsx_sheet(&mut wb, "By space", space_summary_table(&summary_by_space(doc)), Some(("Total", SUMMARY_COST_COL as u16 + 1)), &[])?;
	}
	wb.save_to_buffer().map_err(xlsx_err)
}

/// Quantity summary as an Excel workbook, one sheet, with a total cost row when items have costs.
pub fn summary_xlsx(lines: &[SummaryLine]) -> Result<Vec<u8>, String> {
	summary_xlsx_with(lines, &EstimateSettings::default())
}

/// `summary_xlsx` plus the estimate rows (Subtotal … Margin %) under the total when any
/// of `estimate`'s percents is non-zero.
pub fn summary_xlsx_with(lines: &[SummaryLine], estimate: &EstimateSettings) -> Result<Vec<u8>, String> {
	let mut wb = rust_xlsxwriter::Workbook::new();
	xlsx_sheet(&mut wb, "Summary", summary_table(lines), Some(("Total", SUMMARY_COST_COL as u16)), &estimate_footer(lines, estimate))?;
	wb.save_to_buffer().map_err(xlsx_err)
}

/// The summary per space as a table: a Space column, then the summary's columns. Each
/// space's count orders are unrounded shares; one "All spaces" row per count item then
/// carries the round-up to whole pieces, so the Order qty and Cost columns add up to the
/// whole drawing's.
fn space_summary_table(groups: &[SpaceSummary]) -> (Vec<String>, Vec<Vec<Cell>>) {
	let (mut header, _) = summary_table(&[]);
	header.insert(0, "Space".into());
	let mut body: Vec<Vec<Cell>> = groups
		.iter()
		.flat_map(|g| summary_table_of(&g.lines, true).1.into_iter().map(|mut cells| {
			cells.insert(0, Cell::text(g.name.clone()));
			cells
		}))
		.collect();
	for w in whole_lines(groups) {
		let shares: f64 = groups.iter().flat_map(|g| &g.lines).filter(|l| l.category_id == w.category_id && l.name == w.name && l.kind == w.kind).map(|l| l.order_qty).sum();
		let up = w.order_qty - shares;
		if w.kind == CategoryKind::Count && up > 1e-9 {
			let mut cells = vec![Cell::Empty; header.len()];
			cells[0] = Cell::text("All spaces");
			cells[1] = Cell::text(w.name.clone());
			cells[2] = Cell::text(format!("{:?}", w.kind));
			cells[5] = Cell::text(w.unit.clone());
			cells[7] = Cell::Num(round2(up));
			if let Some(u) = w.unit_cost {
				cells[9] = Cell::Money(u);
				cells[10] = Cell::Money(round2(u * up));
			}
			cells[11] = Cell::text("round-up to whole pieces");
			body.push(cells);
		}
	}
	(header, body)
}

/// The whole drawing's summary lines rebuilt from the per-space shares: totals added
/// per item, then the order rounded up once. Equals [`summary`]'s quantities and costs.
fn whole_lines(groups: &[SpaceSummary]) -> Vec<SummaryLine> {
	let mut out: Vec<SummaryLine> = Vec::new();
	for l in groups.iter().flat_map(|g| &g.lines) {
		match out.iter_mut().find(|o| o.category_id == l.category_id && o.name == l.name && o.kind == l.kind) {
			Some(o) => {
				o.items += l.items;
				o.pending += l.pending;
				o.total += l.total;
				if let Some(v) = l.volume {
					*o.volume.get_or_insert(0.0) += v;
				}
				if l.warning.is_some() {
					o.warning = l.warning.clone();
				}
			}
			None => out.push(l.clone()),
		}
	}
	for o in &mut out {
		o.order_qty = order_qty(o.total, o.waste_pct, o.kind);
		o.cost = o.unit_cost.map(|u| u * o.order_qty);
	}
	out
}

/// The summary per space as CSV: a Space column, then the summary's columns.
pub fn space_summary_csv(groups: &[SpaceSummary]) -> String {
	space_summary_csv_with(groups, &EstimateSettings::default())
}

/// `space_summary_csv` plus the estimate rows (Subtotal … Margin %) at the end when any
/// of `estimate`'s percents is non-zero: label in the first column, amount under Cost.
/// The estimate is the whole drawing's: the groups' shares are added up per item and
/// rounded up once, exactly as [`estimate`] does.
pub fn space_summary_csv_with(groups: &[SpaceSummary], estimate: &EstimateSettings) -> String {
	let (header, mut body) = space_summary_table(groups);
	body.extend(estimate_footer(&whole_lines(groups), estimate).into_iter().map(|mut cells| {
		cells.insert(1, Cell::Empty);
		cells
	}));
	table_csv((header, body))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn summary_and_csv() {
		let mut data = TakeoffData::default();
		let mut c = Category::new("c1", "Duplex, 20A", "#4CC2FF", CategoryKind::Count);
		c.unit_cost = Some(12.5);
		data.categories.push(c);
		for i in 0..3 {
			data.marks.push(Mark {
				id: format!("m{i}"),
				category_id: Some("c1".into()),
				page: 1,
				x: 0.1 * i as f64,
				y: 0.1,
				w: 0.01,
				h: 0.01,
				source: Source::Ai,
				status: MarkStatus::Pending,
				tile: None,
				note: None,
				fields: None,
				meta: Default::default(),
			});
		}
		let doc = Document::new(data, vec![(1000.0, 500.0)], "me");
		let s = summary(&doc);
		assert_eq!(s[0].items, 3);
		assert_eq!(s[0].cost, Some(37.5));
		let csv = rows_csv(&doc, &rows(&doc));
		assert!(csv.contains("\"Duplex, 20A\""));
		assert_eq!(csv.lines().count(), 4);
	}

	fn doc_with_costs() -> Document {
		let mut data = TakeoffData::default();
		let mut c = Category::new("c1", "Duplex, 20A", "#4CC2FF", CategoryKind::Count);
		c.unit_cost = Some(12.5);
		data.categories.push(c);
		data.custom_fields.push(FieldDef { id: "f1".into(), name: "Circuit".into() });
		for i in 0..2 {
			data.marks.push(Mark {
				id: format!("m{i}"),
				category_id: Some("c1".into()),
				page: 2,
				x: 0.1 * i as f64,
				y: 0.1,
				w: 0.01,
				h: 0.01,
				source: Source::User,
				status: MarkStatus::Confirmed,
				tile: None,
				note: Some("by the door".into()),
				fields: Some([("f1".to_string(), "L1-3".to_string())].into()),
				meta: Default::default(),
			});
		}
		Document::new(data, vec![(1000.0, 500.0), (1000.0, 500.0)], "me")
	}

	#[test]
	fn xlsx_matches_csv_with_typed_cells() {
		use calamine::{Data, Reader, Xlsx};
		let doc = doc_with_costs();
		let buf = rows_xlsx(&doc, &rows(&doc)).unwrap();
		let mut wb: Xlsx<_> = Xlsx::new(std::io::Cursor::new(buf)).unwrap();
		assert_eq!(wb.sheet_names(), vec!["Markups".to_string(), "Summary".to_string()]);
		let m = wb.worksheet_range("Markups").unwrap();
		// Same header as the CSV, custom column last.
		let csv = rows_csv(&doc, &rows(&doc));
		let header: Vec<String> = (0..m.width()).map(|c| m.get((0, c)).unwrap().to_string()).collect();
		assert_eq!(header.join(","), csv.lines().next().unwrap());
		assert_eq!(m.height(), 3);
		assert_eq!(m.get((1, 0)), Some(&Data::Float(2.0)));
		assert_eq!(m.get((1, 1)), Some(&Data::Empty), "in no space");
		assert_eq!(m.get((1, 3)), Some(&Data::String("Duplex, 20A".into())));
		assert_eq!(m.get((1, 4)), Some(&Data::Float(1.0)));
		assert_eq!(m.get((2, 4)), Some(&Data::Float(2.0)));
		assert_eq!(m.get((1, 7)), Some(&Data::Float(1.0)));
		assert_eq!(m.get((1, 16)), Some(&Data::String("L1-3".into())));
		let s = wb.worksheet_range("Summary").unwrap();
		assert_eq!(s.get((1, 2)), Some(&Data::Float(2.0)));
		assert_eq!(s.get((0, 5)), Some(&Data::String("Waste %".into())));
		assert_eq!(s.get((0, 6)), Some(&Data::String("Order qty".into())));
		assert_eq!(s.get((1, 5)), Some(&Data::Empty), "no waste set");
		assert_eq!(s.get((1, 6)), Some(&Data::Float(2.0)));
		assert_eq!(s.get((1, 8)), Some(&Data::Float(12.5)));
		assert_eq!(s.get((1, 9)), Some(&Data::Float(25.0)));
		// Total cost row, and no estimate rows without settings.
		assert_eq!(s.get((2, 0)), Some(&Data::String("Total".into())));
		assert_eq!(s.get((2, 9)), Some(&Data::Float(25.0)));
		assert_eq!(s.height(), 3);
	}

	#[test]
	fn summary_xlsx_without_costs_has_no_total() {
		use calamine::{Data, Reader, Xlsx};
		let mut doc = doc_with_costs();
		doc.data.categories[0].unit_cost = None;
		let buf = summary_xlsx(&summary(&doc)).unwrap();
		let mut wb: Xlsx<_> = Xlsx::new(std::io::Cursor::new(buf)).unwrap();
		let s = wb.worksheet_range("Summary").unwrap();
		assert_eq!(s.height(), 2);
		assert_eq!(s.get((0, 9)), Some(&Data::String("Cost".into())));
		assert_eq!(s.get((1, 3)), Some(&Data::Float(2.0)));
		assert_eq!(s.get((1, 9)), Some(&Data::Empty));
	}

	#[test]
	fn waste_sets_order_qty_and_cost() {
		use CategoryKind::{Area, Length};
		assert_eq!(order_qty(20.0, None, Length), 20.0);
		assert_eq!(order_qty(20.0, Some(0.0), Length), 20.0);
		assert!((order_qty(20.0, Some(10.0), Length) - 22.0).abs() < 1e-9);
		assert!((order_qty(12.5, Some(10.0), Area) - 13.75).abs() < 1e-9, "areas aren't rounded");
		assert_eq!(order_qty(20.0, Some(-5.0), Length), 20.0, "negative waste ignored");
		assert_eq!(order_qty(20.0, Some(f64::NAN), Length), 20.0, "NaN waste ignored");
		let mut doc = doc_with_costs();
		let l = &summary(&doc)[0];
		assert_eq!((l.waste_pct, l.order_qty, l.cost), (None, 2.0, Some(25.0)));
		doc.data.categories[0].waste_pct = Some(10.0);
		let l = &summary(&doc)[0];
		assert_eq!(l.total, 2.0, "the measured total doesn't change");
		assert_eq!(l.waste_pct, Some(10.0));
		assert_eq!(l.order_qty, 3.0, "2 × 1.1 = 2.2 → order 3 whole pieces");
		assert_eq!(l.cost, Some(37.5), "cost = unit cost × order qty");
		doc.data.categories[0].waste_pct = Some(f64::INFINITY);
		assert_eq!(summary(&doc)[0].waste_pct, None);
		doc.data.categories[0].waste_pct = Some(150.0);
		assert_eq!(summary(&doc)[0].order_qty, 5.0, "over 100% allowed");
	}

	#[test]
	fn count_order_qty_rounds_up_to_whole_pieces() {
		use CategoryKind::Count;
		assert_eq!(order_qty(60.0, Some(2.0), Count), 62.0, "61.2 doors → order 62");
		assert_eq!(order_qty(60.0, None, Count), 60.0);
		assert_eq!(order_qty(60.0, Some(0.0), Count), 60.0);
		assert_eq!(order_qty(20.0, Some(10.0), Count), 22.0, "20 × 1.1 = 22.000000000000004 stays 22");
		assert_eq!(order_qty(100.0, Some(7.0), Count), 107.0, "100 × 1.07 = 107.00000000000001 stays 107");
		assert_eq!(order_qty(0.0, Some(10.0), Count), 0.0);
		assert_eq!(ceil_count(61.000000001), 61.0);
		assert_eq!(ceil_count(61.01), 62.0);
		// The repro: 60 doors, 2% waste, $1,850/ea → 62 × 1850 everywhere.
		let mut doc = doc_with_costs();
		let first = doc.data.marks[0].clone();
		doc.data.marks = (0..60).map(|i| Mark { id: format!("m{i}"), ..first.clone() }).collect();
		doc.data.categories[0].unit_cost = Some(1850.0);
		doc.data.categories[0].waste_pct = Some(2.0);
		let lines = summary(&doc);
		assert_eq!((lines[0].total, lines[0].order_qty, lines[0].cost), (60.0, 62.0, Some(114_700.0)));
		assert_eq!(estimate(&doc).subtotal, 114_700.0);
		let csv = summary_csv(&lines);
		assert_eq!(csv.lines().nth(1).unwrap(), "\"Duplex, 20A\",Count,60,60,ea,2,62,,1850.00,114700.00,", "{csv}");
	}

	#[test]
	fn by_space_rounds_up_once_and_matches_the_whole_estimate() {
		// 5 rooms × 1 door, 10% waste, $1,850/ea: the drawing orders ceil(5.5) = 6 → $11,100.
		let mut doc = doc_with_costs();
		let first = doc.data.marks[0].clone();
		doc.data.marks = (0..5).map(|i| Mark { id: format!("m{i}"), page: 1, x: 0.1 + 0.15 * i as f64, y: 0.5, ..first.clone() }).collect();
		doc.data.categories[0].unit_cost = Some(1850.0);
		doc.data.categories[0].waste_pct = Some(10.0);
		for i in 0..5 {
			let x = 0.05 + 0.15 * i as f64;
			doc.data.spaces.push(Space { id: format!("s{i}"), page: 1, name: format!("Room {i}"), color: "#34D399".into(), points: vec![Point { x, y: 0.4 }, Point { x: x + 0.1, y: 0.4 }, Point { x: x + 0.1, y: 0.6 }, Point { x, y: 0.6 }], hidden: false, meta: Default::default() });
		}
		let whole = summary(&doc);
		assert_eq!((whole[0].order_qty, whole[0].cost), (6.0, Some(11_100.0)));
		let groups = summary_by_space(&doc);
		assert_eq!(groups.len(), 5, "one door per room");
		for g in &groups {
			assert!((g.lines[0].order_qty - 1.1).abs() < 1e-9, "a room's share isn't rounded up");
		}
		let e = EstimateSettings { contingency_pct: 5.0, overhead_pct: 10.0, profit_pct: 10.0, tax_pct: 8.0 };
		doc.data.estimate = e;
		let t = estimate(&doc);
		let csv = space_summary_csv_with(&groups, &e);
		let row = |label: &str| csv.lines().find(|l| l.starts_with(label)).unwrap_or_else(|| panic!("{label}: {csv}")).to_string();
		assert_eq!(row("Subtotal"), format!("Subtotal,,,,,,,,,,{:.2},", t.subtotal));
		assert_eq!(row("Subtotal"), "Subtotal,,,,,,,,,,11100.00,");
		assert_eq!(row("Sell price"), format!("Sell price,,,,,,,,,,{:.2},", t.sell));
		assert_eq!(csv.lines().nth(1).unwrap(), "Room 0,\"Duplex, 20A\",Count,1,1,ea,10,1.1,,1850.00,2035.00,", "{csv}");
		// The round-up row makes the Order qty and Cost columns add up to the drawing's.
		assert_eq!(row("All spaces"), "All spaces,\"Duplex, 20A\",Count,,,ea,,0.5,,1850.00,925.00,round-up to whole pieces");
		// Excel's By space Total row = the whole drawing's cost.
		use calamine::{Data, Reader, Xlsx};
		let mut wb: Xlsx<_> = Xlsx::new(std::io::Cursor::new(rows_xlsx(&doc, &rows(&doc)).unwrap())).unwrap();
		let s = wb.worksheet_range("By space").unwrap();
		let total = (0..s.height()).find(|&r| s.get((r, 0)) == Some(&Data::String("Total".into()))).unwrap();
		assert_eq!(s.get((total, 10)), Some(&Data::Float(11_100.0)));
		// No waste: shares are whole already, no round-up row.
		doc.data.categories[0].waste_pct = None;
		assert!(!space_summary_csv(&summary_by_space(&doc)).contains("All spaces"));
	}

	#[test]
	fn summary_exports_round_quantities() {
		use calamine::{Data, Reader, Xlsx};
		let mut l = line_costing(100.0);
		l.kind = CategoryKind::Area;
		l.unit = "ft²".into();
		l.total = 237.07040946740833;
		l.waste_pct = Some(7.5);
		l.order_qty = order_qty(l.total, l.waste_pct, l.kind);
		l.volume = Some(19.755867455617);
		l.unit_cost = Some(1.25);
		l.cost = Some(l.order_qty * 1.25);
		let csv = summary_csv(&[l.clone()]);
		assert_eq!(csv.lines().nth(1).unwrap(), "All,Area,1,237.07,ft²,7.5,254.85,19.76,1.25,318.56,", "{csv}");
		let mut wb: Xlsx<_> = Xlsx::new(std::io::Cursor::new(summary_xlsx(&[l]).unwrap())).unwrap();
		let s = wb.worksheet_range("Summary").unwrap();
		assert_eq!(s.get((1, 3)), Some(&Data::Float(237.07)));
		assert_eq!(s.get((1, 6)), Some(&Data::Float(254.85)));
		assert_eq!(s.get((1, 7)), Some(&Data::Float(19.76)));
		assert_eq!(s.get((1, 9)), Some(&Data::Float(318.56)));
		assert_eq!(export_qty(2.9999999, "ea"), 3.0);
		assert_eq!(export_qty(12.3456, "m"), 12.35);
	}

	fn line_costing(cost: f64) -> SummaryLine {
		SummaryLine {
			category_id: None,
			name: "All".into(),
			color: UNGROUPED_COLOR.into(),
			kind: CategoryKind::Count,
			items: 1,
			pending: 0,
			total: 1.0,
			unit: "ea".into(),
			total_text: "1 ea".into(),
			volume: None,
			waste_pct: None,
			order_qty: 1.0,
			unit_cost: Some(cost),
			cost: Some(cost),
			warning: None,
		}
	}

	#[test]
	fn estimate_worked_example() {
		let e = EstimateSettings { contingency_pct: 5.0, overhead_pct: 10.0, profit_pct: 10.0, tax_pct: 8.0 };
		let t = estimate_lines(&[line_costing(60_000.0), line_costing(40_000.0)], &e);
		let close = |a: f64, b: f64| assert!((a - b).abs() < 1e-6, "{a} != {b}");
		close(t.subtotal, 100_000.0);
		close(t.contingency, 5_000.0);
		close(t.overhead, 10_500.0);
		close(t.profit, 11_550.0);
		close(t.pre_tax, 127_050.0);
		close(t.tax, 10_164.0);
		close(t.sell, 137_214.0);
		close((t.markup_pct.unwrap() * 100.0).round() / 100.0, 27.05);
		close((t.margin_pct.unwrap() * 100.0).round() / 100.0, 21.29);
		// Nothing to mark up.
		let z = estimate_lines(&[], &e);
		assert_eq!((z.sell, z.markup_pct, z.margin_pct), (0.0, None, None));
		// Bad percents count as 0.
		let bad = EstimateSettings { contingency_pct: -5.0, overhead_pct: f64::NAN, profit_pct: 0.0, tax_pct: f64::INFINITY };
		assert!(bad.is_zero());
		assert_eq!(estimate_lines(&[line_costing(100.0)], &bad).sell, 100.0);
		// From the document's own settings.
		let mut doc = doc_with_costs();
		doc.data.estimate = EstimateSettings { profit_pct: 10.0, ..Default::default() };
		close(estimate(&doc).sell, 27.5);
	}

	#[test]
	fn old_json_without_waste_or_estimate_loads() {
		let old = r##"{"version":1,"reviewType":"takeoff","categories":[{"id":"c1","name":"Door","color":"#fff","unitCost":5}],"marks":[]}"##;
		let d: TakeoffData = serde_json::from_str(old).unwrap();
		assert_eq!(d.categories[0].waste_pct, None);
		assert_eq!(d.estimate, EstimateSettings::default());
		let json = serde_json::to_string(&d).unwrap();
		assert!(!json.contains("wastePct") && !json.contains("estimate"), "{json}");
		let mut d2 = d.clone();
		d2.categories[0].waste_pct = Some(10.0);
		d2.estimate.tax_pct = 8.0;
		let json = serde_json::to_string(&d2).unwrap();
		assert!(json.contains("\"wastePct\":10.0") && json.contains("\"taxPct\":8.0"), "{json}");
		assert_eq!(serde_json::from_str::<TakeoffData>(&json).unwrap(), d2);
		// A partial estimate object fills in zeros.
		let p: EstimateSettings = serde_json::from_str(r#"{"profitPct":12}"#).unwrap();
		assert_eq!(p, EstimateSettings { profit_pct: 12.0, ..Default::default() });
	}

	#[test]
	fn summary_exports_estimate_rows() {
		use calamine::{Data, Reader, Xlsx};
		let mut doc = doc_with_costs();
		doc.data.categories[0].waste_pct = Some(10.0);
		let lines = summary(&doc);
		// No settings: header + one line, no footer.
		let plain = summary_csv(&lines);
		assert_eq!(plain.lines().next().unwrap(), "Item,Type,Count,Quantity,Unit,Waste %,Order qty,Volume,Unit cost,Cost,Note");
		assert_eq!(plain.lines().nth(1).unwrap(), "\"Duplex, 20A\",Count,2,2,ea,10,3,,12.50,37.50,");
		assert_eq!(plain.lines().count(), 2);
		assert_eq!(summary_csv_with(&lines, &EstimateSettings::default()), plain);
		let e = EstimateSettings { contingency_pct: 5.0, overhead_pct: 10.0, profit_pct: 10.0, tax_pct: 8.0 };
		let csv = summary_csv_with(&lines, &e);
		let labels: Vec<&str> = csv.lines().skip(2).map(|l| l.split(',').next().unwrap()).collect();
		assert_eq!(labels, ["Subtotal", "Contingency 5%", "Overhead 10%", "Profit 10%", "Tax 8%", "Sell price", "Markup %", "Margin %"]);
		assert_eq!(csv.lines().nth(2).unwrap(), "Subtotal,,,,,,,,,37.50,");
		assert_eq!(csv.lines().nth(8).unwrap(), "Markup %,,,,,,,,,27.05,");
		// By space: the 2.2 ea share, a 0.8 ea round-up row, then the same estimate rows,
		// one column to the right for Space.
		let by_space = space_summary_csv_with(&summary_by_space(&doc), &e);
		assert_eq!(by_space.lines().nth(1).unwrap(), "No space,\"Duplex, 20A\",Count,2,2,ea,10,2.2,,12.50,27.50,");
		assert_eq!(by_space.lines().nth(2).unwrap(), "All spaces,\"Duplex, 20A\",Count,,,ea,,0.8,,12.50,10.00,round-up to whole pieces");
		assert_eq!(by_space.lines().nth(3).unwrap(), "Subtotal,,,,,,,,,,37.50,");
		assert_eq!(by_space.lines().count(), 11);
		assert_eq!(space_summary_csv(&summary_by_space(&doc)).lines().count(), 3);
		// Excel: Total row, then the estimate rows; the whole workbook uses the document's settings.
		doc.data.estimate = e;
		for buf in [summary_xlsx_with(&lines, &e).unwrap(), rows_xlsx(&doc, &rows(&doc)).unwrap()] {
			let mut wb: Xlsx<_> = Xlsx::new(std::io::Cursor::new(buf)).unwrap();
			let s = wb.worksheet_range("Summary").unwrap();
			assert_eq!(s.height(), 11);
			assert_eq!(s.get((2, 0)), Some(&Data::String("Total".into())));
			assert_eq!(s.get((3, 0)), Some(&Data::String("Subtotal".into())));
			assert_eq!(s.get((8, 0)), Some(&Data::String("Sell price".into())));
			let sell = match s.get((8, 9)) {
				Some(Data::Float(v)) => *v,
				other => panic!("{other:?}"),
			};
			assert!((sell - 37.5 * 1.3721400).abs() < 1e-6, "{sell}");
			assert_eq!(s.get((9, 9)), Some(&Data::Float(27.05)));
			assert_eq!(s.get((10, 9)), Some(&Data::Float(21.29)));
		}
	}

	#[test]
	fn spaces_in_rows_csv_and_summary() {
		let mut data = TakeoffData::default();
		data.categories.push(Category::new("c1", "Duplex", "#4CC2FF", CategoryKind::Count));
		let sq = |x0: f64, y0: f64, x1: f64, y1: f64| vec![Point { x: x0, y: y0 }, Point { x: x1, y: y0 }, Point { x: x1, y: y1 }, Point { x: x0, y: y1 }];
		data.spaces.push(Space { id: "u".into(), page: 1, name: "Unit 204".into(), color: "#34D399".into(), points: sq(0.0, 0.0, 0.5, 0.5), hidden: false, meta: Default::default() });
		data.spaces.push(Space { id: "k".into(), page: 1, name: "Kitchen".into(), color: "#FBBF24".into(), points: sq(0.0, 0.0, 0.2, 0.2), hidden: true, meta: Default::default() });
		for (i, x) in [0.1, 0.3, 0.35, 0.8].iter().enumerate() {
			data.marks.push(Mark { id: format!("m{i}"), category_id: Some("c1".into()), page: 1, x: *x, y: 0.1, w: 0.01, h: 0.01, source: Source::User, status: MarkStatus::Confirmed, tile: None, note: None, fields: None, meta: Default::default() });
		}
		let doc = Document::new(data, vec![(1000.0, 1000.0)], "me");
		let r = rows(&doc);
		assert_eq!(r[0].space, "Unit 204 › Kitchen", "hidden spaces still count");
		assert_eq!(r[0].space_id.as_deref(), Some("k"));
		assert_eq!(r[1].space, "Unit 204");
		assert_eq!(r[3].space, "");
		let csv = rows_csv(&doc, &r);
		assert!(csv.starts_with("Page,Space,Type"));
		assert!(csv.lines().nth(1).unwrap().starts_with("1,Unit 204 › Kitchen,Count"));
		let groups = summary_by_space(&doc);
		let names: Vec<(&str, usize)> = groups.iter().map(|g| (g.name.as_str(), g.lines[0].items)).collect();
		assert_eq!(names, [("Unit 204", 2), ("Unit 204 › Kitchen", 1), ("No space", 1)]);
		assert_eq!(groups.iter().map(|g| g.lines[0].items).sum::<usize>(), summary(&doc)[0].items, "groups add up");
		let csv = space_summary_csv(&groups);
		assert!(csv.starts_with("Space,Item,"));
		assert_eq!(csv.lines().count(), 4);
		use calamine::{Data, Reader, Xlsx};
		let mut wb: Xlsx<_> = Xlsx::new(std::io::Cursor::new(rows_xlsx(&doc, &r).unwrap())).unwrap();
		assert_eq!(wb.sheet_names(), vec!["Markups".to_string(), "Summary".to_string(), "By space".to_string()]);
		let m = wb.worksheet_range("Markups").unwrap();
		assert_eq!(m.get((1, 1)), Some(&Data::String("Unit 204 › Kitchen".into())));
		let b = wb.worksheet_range("By space").unwrap();
		assert_eq!(b.height(), 4);
		assert_eq!(b.get((1, 0)), Some(&Data::String("Unit 204".into())));
		assert_eq!(b.get((1, 3)), Some(&Data::Float(2.0)));
	}
}
