//! The "Dimension T" brand mark (the app icon without its macOS margin and shadow), drawn in the
//! title bar and on the start screen. Rasterised from SVG at the exact device-pixel size it is
//! shown at, so it stays crisp at 1x, 2x and any zoom; each size is rendered once and cached.

use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui;
use parking_lot::Mutex;

static FULL: &str = include_str!("../../../assets/brand-mark.svg");
/// Heavier strokes and no grid: reads better below ~48 device pixels.
static SMALL: &str = include_str!("../../../assets/brand-mark-small.svg");

#[derive(Clone, Default)]
struct Cache(Arc<Mutex<HashMap<u32, egui::TextureHandle>>>);

/// Raster of the mark, `px` pixels square, straight-alpha RGBA.
pub fn rasterize(px: u32) -> Option<egui::ColorImage> {
	let px = px.clamp(8, 1024);
	let svg = if px < 48 { SMALL } else { FULL };
	let tree = resvg::usvg::Tree::from_str(svg, &Default::default()).ok()?;
	let mut pix = resvg::tiny_skia::Pixmap::new(px, px)?;
	let k = px as f32 / tree.size().width();
	resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(k, k), &mut pix.as_mut());
	let rgba: Vec<u8> = pix
		.pixels()
		.iter()
		.flat_map(|c| {
			let c = c.demultiply();
			[c.red(), c.green(), c.blue(), c.alpha()]
		})
		.collect();
	Some(egui::ColorImage::from_rgba_unmultiplied([px as usize, px as usize], &rgba))
}

/// Paint the mark filling `rect` (square).
pub fn paint(ui: &egui::Ui, rect: egui::Rect) {
	let ctx = ui.ctx();
	let px = (rect.width() * ctx.pixels_per_point()).round().max(1.0) as u32;
	let cache = ctx.data_mut(|d| d.get_temp_mut_or_default::<Cache>(egui::Id::new("brand_mark")).clone());
	let tex = {
		let mut map = cache.0.lock();
		if let Some(t) = map.get(&px) {
			Some(t.clone())
		} else if let Some(img) = rasterize(px) {
			let t = ctx.load_texture(format!("brand_mark_{px}"), img, egui::TextureOptions::LINEAR);
			map.insert(px, t.clone());
			Some(t)
		} else {
			None
		}
	};
	if let Some(t) = tex {
		let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
		ui.painter().image(t.id(), rect, uv, egui::Color32::WHITE);
	}
}

#[cfg(test)]
mod tests {
	#[test]
	fn mark_renders_at_small_and_large_sizes() {
		for px in [20, 40, 56, 112] {
			let img = super::rasterize(px).expect("mark SVG parses");
			assert_eq!(img.size, [px as usize, px as usize]);
			// Centre of the crossbar is orange; the corner is transparent (rounded shape).
			let at = |x: usize, y: usize| img.pixels[y * px as usize + x];
			assert_eq!(at(0, 0).a(), 0);
			let c = at(px as usize / 2, (px as f32 * 0.26) as usize);
			assert!(c.r() > 200 && c.g() < 150, "crossbar should be orange at {px}px: {c:?}");
		}
	}
}
