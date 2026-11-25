//! The scale label must use the calibration line's real paper length,
//! whatever its direction, on non-square pages.

use takeoff_app::right_panel::describe_scale;
use takeoff_core::*;

/// A 36" × 24" (landscape) sheet at 1/4" = 1'-0".
const W: f64 = 36.0 * 72.0;
const H: f64 = 24.0 * 72.0;

fn scale(p1: (f64, f64), p2: (f64, f64), feet: f64) -> PageScale {
	PageScale { page: 1, p1: Point { x: p1.0, y: p1.1 }, p2: Point { x: p2.0, y: p2.1 }, distance: feet, unit: "ft".into() }
}

#[test]
fn vertical_calibration_on_landscape_sheet() {
	// 66'-0" at 1/4" = 1'-0" is 16.5" of paper: 16.5 / 24 of the page height.
	let s = scale((0.5, 0.1), (0.5, 0.1 + 16.5 / 24.0), 66.0);
	assert_eq!(describe_scale(&s, W, H), "1/4\" = 1'-0\"");
	// Same on a portrait sheet.
	let s = scale((0.5, 0.1), (0.5, 0.1 + 16.5 / 36.0), 66.0);
	assert_eq!(describe_scale(&s, H, W), "1/4\" = 1'-0\"");
}

#[test]
fn horizontal_and_diagonal_calibration() {
	let s = scale((0.1, 0.5), (0.1 + 16.5 / 36.0, 0.5), 66.0);
	assert_eq!(describe_scale(&s, W, H), "1/4\" = 1'-0\"");
	// A 3-4-5 diagonal: 12" across, 9" down = 15" of paper = 60' at 1/4".
	let s = scale((0.1, 0.1), (0.1 + 12.0 / 36.0, 0.1 + 9.0 / 24.0), 60.0);
	assert_eq!(describe_scale(&s, W, H), "1/4\" = 1'-0\"");
}

#[test]
fn degenerate_scale_is_invalid() {
	assert_eq!(describe_scale(&scale((0.2, 0.2), (0.2, 0.2), 10.0), W, H), "Invalid scale");
}

#[test]
fn count_order_share_keeps_its_decimals() {
	use takeoff_app::right_panel::order_text;
	let d = DisplaySettings::default();
	assert_eq!(order_text(62.0, "ea", &d, false), "62 ea");
	assert_eq!(order_text(1.1, "ea", &d, true), "1.1 ea share");
	assert_eq!(order_text(1.126, "ea", &d, true), "1.13 ea share");
	assert_eq!(order_text(2.0, "ea", &d, true), "2 ea share");
	assert_eq!(order_text(1234.5, "ea", &d, true), "1,234.5 ea share");
}
