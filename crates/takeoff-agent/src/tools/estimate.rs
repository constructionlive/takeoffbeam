//! From cost to bid: waste allowances on items and the estimate's markups
//! (contingency → overhead → profit → tax), see `takeoff_core::list::estimate`.

use parking_lot::Mutex;
use serde::Deserialize;
use takeoff_core::list::{estimate_lines, EstimateTotals};
use takeoff_core::units::group_thousands;
use takeoff_core::{Document, EstimateSettings};

use super::{ToolCtx, ToolOutput};
use crate::AgentEvent;

/// set_estimate refuses percents above this (the app's range).
const MAX_MARKUP_PCT: f64 = 1000.0;

/// Waste above this is allowed but flagged: it is rarely right.
const WASTE_WARN_PCT: f64 = 50.0;

/// Check a waste percent: finite and ≥ 0 (0 clears it). Returns
/// the value to store and a warning to pass on, if any.
pub(crate) fn check_waste(w: Option<f64>) -> Result<(Option<f64>, Option<String>), String> {
	match w {
		None => Ok((None, None)),
		Some(v) if !v.is_finite() || v < 0.0 => Err(format!("waste_pct must be a percent ≥ 0 (10 = 10%), got {v}")),
		Some(v) if v == 0.0 => Ok((None, None)),
		Some(v) if v > WASTE_WARN_PCT => {
			Ok((Some(v), Some(format!("Note: {v}% waste is unusually high (typical is 3–15%); check it is a percent (10 = 10%), not a factor."))))
		}
		Some(v) if v > 0.0 && v < 1.0 => {
			Ok((Some(v), Some(format!("Note: {v}% waste is very low; if you meant {}%, waste_pct is a percent (10 = 10%).", v * 100.0))))
		}
		Some(v) => Ok((Some(v), None)),
	}
}

/// "10", "7.5", "8.25": a percent without trailing zeros.
pub(crate) fn pct(v: f64) -> String {
	let s = format!("{v:.2}");
	s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// "$137,214.00".
pub(crate) fn money(v: f64) -> String {
	let s = group_thousands(&format!("{:.2}", v.abs()));
	if v < -0.005 {
		format!("-${s}")
	} else {
		format!("${s}")
	}
}

/// The estimate block: each markup with its percent and amount, the sell price,
/// markup on cost and margin on the pre-tax price.
pub fn estimate_text(t: &EstimateTotals, settings: &EstimateSettings) -> String {
	let e = settings.sanitized();
	let rows = [
		("Subtotal (cost, waste included)".to_string(), t.subtotal),
		(format!("+ Contingency {}%", pct(e.contingency_pct)), t.contingency),
		(format!("+ Overhead {}%", pct(e.overhead_pct)), t.overhead),
		(format!("+ Profit {}%", pct(e.profit_pct)), t.profit),
		("= Pre-tax".to_string(), t.pre_tax),
		(format!("+ Tax {}%", pct(e.tax_pct)), t.tax),
		("= Sell price".to_string(), t.sell),
	];
	let mut out = String::from("Estimate (markups compound: contingency → overhead → profit → tax):\n");
	for (label, v) in rows {
		out.push_str(&format!("  {label}: {}\n", money(v)));
	}
	let p = |v: Option<f64>| v.map(|v| format!("{v:.2}%")).unwrap_or_else(|| "n/a".into());
	out.push_str(&format!("  Markup {} on cost; margin {} of the pre-tax price\n", p(t.markup_pct), p(t.margin_pct)));
	if t.subtotal == 0.0 {
		out.push_str("  (no item has a unit cost yet, so the subtotal is 0: price items first, e.g. apply_prices)\n");
	}
	out
}

#[derive(Deserialize, Default)]
pub struct SetEstimateArgs {
	pub contingency_pct: Option<f64>,
	pub overhead_pct: Option<f64>,
	pub profit_pct: Option<f64>,
	pub tax_pct: Option<f64>,
}

pub fn set_estimate(ctx: &mut ToolCtx, a: SetEstimateArgs) -> Result<ToolOutput, String> {
	let (text, changed) = set_estimate_in(&ctx.doc, a)?;
	if changed {
		ctx.emit(AgentEvent::DocChanged);
	}
	Ok(ToolOutput::text(text))
}

/// Change only the given percents (one undo step) and report the estimate.
pub(crate) fn set_estimate_in(doc: &Mutex<Document>, a: SetEstimateArgs) -> Result<(String, bool), String> {
	let fields = [("contingency_pct", a.contingency_pct), ("overhead_pct", a.overhead_pct), ("profit_pct", a.profit_pct), ("tax_pct", a.tax_pct)];
	let mut notes = Vec::new();
	for (name, v) in fields {
		if let Some(v) = v {
			if !v.is_finite() || v < 0.0 {
				return Err(format!("{name} must be a percent ≥ 0 (10 = 10%), got {v}"));
			}
			if v > MAX_MARKUP_PCT {
				return Err(format!("{name} {v}% is over the {MAX_MARKUP_PCT}% limit; nothing was changed. Give a percent (10 = 10%)."));
			}
			if v > 0.0 && v < 1.0 {
				notes.push(format!("Note: {name} {v}% is under 1%; if you meant {}%, give it as a percent (10 = 10%).", v * 100.0));
			} else if v > 100.0 {
				notes.push(format!("Note: {name} {v}% is over 100%; check it."));
			}
		}
	}
	let mut doc = doc.lock();
	let old = doc.data.estimate;
	let mut new = old;
	if let Some(v) = a.contingency_pct {
		new.contingency_pct = v;
	}
	if let Some(v) = a.overhead_pct {
		new.overhead_pct = v;
	}
	if let Some(v) = a.profit_pct {
		new.profit_pct = v;
	}
	if let Some(v) = a.tax_pct {
		new.tax_pct = v;
	}
	let changed = new != old;
	if changed {
		doc.edit("AI: estimate markups", |d| d.estimate = new);
	}
	let t = estimate_lines(&takeoff_core::list::summary(&doc), &new);
	let mut out = if changed { String::from("Estimate settings saved.\n") } else { String::from("Estimate settings unchanged.\n") };
	out.push_str(&estimate_text(&t, &new));
	for n in notes {
		out.push_str(&n);
		out.push('\n');
	}
	Ok((out, changed))
}

#[cfg(test)]
mod tests {
	use super::*;
	use takeoff_core::list::summary;
	use takeoff_core::*;

	/// One count item: `n` marks at `unit_cost` each.
	fn doc_with(n: usize, unit_cost: f64) -> Mutex<Document> {
		let mut data = TakeoffData::default();
		let mut c = Category::new("c1", "Fixture", "#4CC2FF", CategoryKind::Count);
		c.unit_cost = Some(unit_cost);
		data.categories.push(c);
		for i in 0..n {
			data.marks.push(Mark {
				id: format!("m{i}"),
				category_id: Some("c1".into()),
				page: 1,
				x: 0.01 * i as f64,
				y: 0.1,
				w: 0.005,
				h: 0.005,
				source: Source::User,
				status: MarkStatus::Confirmed,
				tile: None,
				note: None,
				fields: None,
				meta: Default::default(),
			});
		}
		Mutex::new(Document::new(data, vec![(1000.0, 500.0)], "t"))
	}

	#[test]
	fn worked_example_sells_at_137214() {
		// 10 × 10,000 = 100,000 subtotal.
		let doc = doc_with(10, 10_000.0);
		let a = SetEstimateArgs { contingency_pct: Some(5.0), overhead_pct: Some(10.0), profit_pct: Some(10.0), tax_pct: Some(8.0) };
		let (t, changed) = set_estimate_in(&doc, a).unwrap();
		assert!(changed);
		for want in [
			"Subtotal (cost, waste included): $100,000.00",
			"+ Contingency 5%: $5,000.00",
			"+ Overhead 10%: $10,500.00",
			"+ Profit 10%: $11,550.00",
			"= Pre-tax: $127,050.00",
			"+ Tax 8%: $10,164.00",
			"= Sell price: $137,214.00",
			"Markup 27.05% on cost; margin 21.29% of the pre-tax price",
		] {
			assert!(t.contains(want), "missing {want:?} in\n{t}");
		}
		let e = {
			let d = doc.lock();
			estimate_lines(&summary(&d), &d.data.estimate)
		};
		assert!((e.sell - 137_214.0).abs() < 1e-6);

		// Only the given field changes; one undo step reverts it.
		let (t, _) = set_estimate_in(&doc, SetEstimateArgs { tax_pct: Some(0.0), ..Default::default() }).unwrap();
		assert!(t.contains("= Sell price: $127,050.00"), "{t}");
		let mut d = doc.lock();
		assert_eq!(d.data.estimate, EstimateSettings { contingency_pct: 5.0, overhead_pct: 10.0, profit_pct: 10.0, tax_pct: 0.0 });
		d.undo();
		assert_eq!(d.data.estimate.tax_pct, 8.0);
	}

	#[test]
	fn waste_via_update_category_changes_order_qty_and_cost() {
		use super::super::items::{summary_text, update_category_in, SummaryArgs, UpdateCategoryArgs};
		let args = |v: serde_json::Value| -> UpdateCategoryArgs { serde_json::from_value(super::super::drop_filler(v)).unwrap() };
		let doc = doc_with(20, 4.5);
		let sum = |doc: &Mutex<Document>| summary_text(&doc.lock(), &SummaryArgs { page: None, space: None }).unwrap();
		let s = sum(&doc);
		assert!(s.contains("Fixture [count]: 20 ea (20 items), 4.50/ea = $90.00") && !s.contains("waste"), "{s}");

		let t = update_category_in(&doc, "c1", &args(serde_json::json!({"category": "c1", "waste_pct": 10})), None).unwrap();
		assert!(t.contains("Waste 10%"), "{t}");
		let l = &summary(&doc.lock())[0];
		assert_eq!(l.waste_pct, Some(10.0));
		assert!((l.order_qty - 22.0).abs() < 1e-9 && (l.cost.unwrap() - 99.0).abs() < 1e-9);
		let s = sum(&doc);
		assert!(s.contains("+10% waste → order 22 ea, 4.50/ea = $99.00"), "{s}");
		assert!(!s.contains("Estimate"), "no markups, no estimate block: {s}");

		// A rename, even with a filled-in null waste, leaves the waste alone; 0 clears it; bad values are refused.
		update_category_in(&doc, "c1", &args(serde_json::json!({"category": "c1", "name": "Fixtures"})), None).unwrap();
		let t = update_category_in(&doc, "c1", &args(serde_json::json!({"category": "c1", "name": "Fixture", "waste_pct": null})), None).unwrap();
		assert!(!t.contains("Waste"), "{t}");
		assert_eq!(doc.lock().data.categories[0].waste_pct, Some(10.0));
		assert!(update_category_in(&doc, "c1", &args(serde_json::json!({"category": "c1", "waste_pct": -3})), None).is_err());
		let t = update_category_in(&doc, "c1", &args(serde_json::json!({"category": "c1", "waste_pct": 0})), None).unwrap();
		assert!(t.contains("Waste cleared"), "{t}");
		assert_eq!(doc.lock().data.categories[0].waste_pct, None);

		// With markups the summary carries the estimate block.
		set_estimate_in(&doc, SetEstimateArgs { profit_pct: Some(10.0), ..Default::default() }).unwrap();
		let s = sum(&doc);
		assert!(s.contains("+ Profit 10%: $9.00") && s.contains("= Sell price: $99.00"), "{s}");
	}

	#[test]
	fn rejects_bad_percents() {
		let doc = doc_with(1, 1.0);
		assert!(set_estimate_in(&doc, SetEstimateArgs { profit_pct: Some(-5.0), ..Default::default() }).is_err());
		assert!(set_estimate_in(&doc, SetEstimateArgs { tax_pct: Some(f64::NAN), ..Default::default() }).is_err());
		assert!(set_estimate_in(&doc, SetEstimateArgs { overhead_pct: Some(1000.5), ..Default::default() }).unwrap_err().contains("1000% limit"));
		assert_eq!(doc.lock().data.estimate, EstimateSettings::default());
		assert!(set_estimate_in(&doc, SetEstimateArgs { overhead_pct: Some(1000.0), ..Default::default() }).is_ok());
		assert!(set_estimate_in(&doc, SetEstimateArgs { profit_pct: Some(0.1), ..Default::default() }).unwrap().0.contains("under 1%"));
	}

	#[test]
	fn waste_checks() {
		assert_eq!(check_waste(Some(10.0)).unwrap(), (Some(10.0), None));
		assert_eq!(check_waste(Some(0.0)).unwrap(), (None, None));
		assert_eq!(check_waste(None).unwrap(), (None, None));
		assert!(check_waste(Some(-1.0)).is_err());
		assert!(check_waste(Some(f64::INFINITY)).is_err());
		assert!(check_waste(Some(60.0)).unwrap().1.unwrap().contains("unusually high"));
	}
}
