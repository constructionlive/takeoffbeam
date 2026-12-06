//! The Pages tab's tool row: always one line. The most used tools stay on it;
//! whatever doesn't fit the panel's width goes under "⋯" with its name.

use eframe::egui::{self, RichText, Ui, Vec2};

use super::PageAction;
use crate::icons as i;
use crate::theme::Palette;
use crate::widgets;

/// Button size, gap inside a group, and the width a group divider takes.
pub const BUTTON: f32 = 28.0;
pub const GAP: f32 = 2.0;
pub const SEP: f32 = 11.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PageTool {
	RotateCw,
	RotateCcw,
	InsertBlank,
	InsertFile,
	Extract,
	Split,
	Merge,
	SlipSheet,
	Delete,
}

use PageTool::*;

impl PageTool {
	/// Row order, grouped: rotate | add, import, export, split, merge, new revision | delete.
	pub const ALL: [PageTool; 9] = [RotateCw, RotateCcw, InsertBlank, InsertFile, Extract, Split, Merge, SlipSheet, Delete];
	/// Most used first: the ones that stay on the row in a narrow panel.
	pub const BY_USE: [PageTool; 9] = [RotateCw, RotateCcw, Extract, InsertFile, Delete, InsertBlank, SlipSheet, Split, Merge];

	pub fn group(self) -> u8 {
		match self {
			RotateCw | RotateCcw => 0,
			Delete => 2,
			_ => 1,
		}
	}

	pub fn icon(self) -> &'static str {
		match self {
			RotateCw => i::ROTATE_CW,
			RotateCcw => i::ROTATE_CCW,
			InsertBlank => i::FILE_PLUS,
			InsertFile => i::FILE_INPUT,
			Extract => i::FILE_OUTPUT,
			Split => i::SPLIT,
			Merge => i::COMBINE,
			SlipSheet => i::REFRESH_CW,
			Delete => i::TRASH_2,
		}
	}

	/// Its name, as the menu and screen readers show it.
	pub fn label(self) -> &'static str {
		match self {
			RotateCw => "Rotate clockwise",
			RotateCcw => "Rotate counter-clockwise",
			InsertBlank => "Insert blank page",
			InsertFile => "Insert pages from PDF…",
			Extract => "Extract to a new PDF…",
			Split => "Split document…",
			Merge => "Merge PDFs…",
			SlipSheet => "Slip-sheet new revision…",
			Delete => "Delete pages",
		}
	}
}

/// What the tools act on: the picked pages, else the page on screen.
pub struct Target<'a> {
	pub count: u32,
	pub page: u32,
	pub pages: &'a [u32],
	pub picked: bool,
}

impl Target<'_> {
	fn enabled(&self, t: PageTool) -> bool {
		match t {
			Merge => true,
			// A PDF keeps at least one page.
			Delete => self.count > 0 && (self.pages.len() as u32) < self.count,
			_ => self.count > 0,
		}
	}

	fn after(&self) -> u32 {
		self.pages.last().copied().unwrap_or(self.page)
	}

	fn what(&self) -> String {
		if self.picked {
			format!("the {} picked page{}", self.pages.len(), if self.pages.len() == 1 { "" } else { "s" })
		} else {
			format!("page {}", self.page)
		}
	}

	/// Tooltip: the name, then what it would act on.
	fn tip(&self, t: PageTool) -> String {
		let name = t.label().trim_end_matches('…');
		match t {
			RotateCw | RotateCcw | Extract => format!("{name}\nActs on {}", self.what()),
			Delete if !self.enabled(t) => format!("{name}\nA PDF keeps at least one page"),
			Delete => format!("{name}\nRemoves {}", self.what()),
			InsertBlank | InsertFile => format!("{name}\nAfter page {}", self.after()),
			Split => "Split document\nInto several PDFs by page ranges".into(),
			Merge => "Merge PDFs\nJoin other PDFs into one".into(),
			SlipSheet => "Slip-sheet new revision\nReplace sheets with a newer revision, matched by sheet number".into(),
		}
	}

	fn action(&self, t: PageTool) -> PageAction {
		match t {
			RotateCw => PageAction::Rotate { pages: self.pages.to_vec(), quarter_turns: 1 },
			RotateCcw => PageAction::Rotate { pages: self.pages.to_vec(), quarter_turns: 3 },
			InsertBlank => PageAction::InsertBlank { at: self.after() + 1 },
			InsertFile => PageAction::InsertFile { at: self.after() + 1 },
			Extract => PageAction::Extract { pages: self.pages.to_vec() },
			Split => PageAction::Split,
			Merge => PageAction::Merge,
			SlipSheet => PageAction::SlipSheet,
			Delete => PageAction::Delete { pages: self.pages.to_vec() },
		}
	}
}

/// Width of a row showing `shown` (in row order), plus the "⋯" button if `more`.
fn row_width(shown: &[PageTool], more: bool) -> f32 {
	let mut w = 0.0;
	for (k, t) in shown.iter().enumerate() {
		if k > 0 {
			w += if shown[k - 1].group() != t.group() { SEP } else { GAP };
		}
		w += BUTTON;
	}
	if more {
		w += if shown.is_empty() { 0.0 } else { SEP } + BUTTON;
	}
	w
}

/// The tools that fit in `width`, most used first but in row order, and
/// whether the rest need the "⋯" menu.
pub fn fit(width: f32) -> (Vec<PageTool>, bool) {
	for k in (0..=PageTool::ALL.len()).rev() {
		let keep = &PageTool::BY_USE[..k];
		let shown: Vec<PageTool> = PageTool::ALL.iter().copied().filter(|t| keep.contains(t)).collect();
		let more = k < PageTool::ALL.len();
		if row_width(&shown, more) <= width {
			return (shown, more);
		}
	}
	(Vec::new(), true)
}

/// The row itself: one line, icons centered, groups divided, "⋯" at the right end.
pub fn row(ui: &mut Ui, p: &Palette, t: &Target) -> Option<PageAction> {
	let width = ui.available_width().max(0.0);
	let (shown, more) = fit(width);
	let (rect, _) = ui.allocate_exact_size(Vec2::new(width, BUTTON), egui::Sense::hover());
	let mut action = None;
	let mut x = rect.left();
	for (k, tool) in shown.iter().enumerate() {
		if k > 0 {
			if shown[k - 1].group() != tool.group() {
				widgets::tool_separator(ui, p, egui::Rect::from_min_size(egui::pos2(x, rect.top()), Vec2::new(SEP, BUTTON)));
				x += SEP;
			} else {
				x += GAP;
			}
		}
		let r = egui::Rect::from_min_size(egui::pos2(x, rect.top()), Vec2::splat(BUTTON));
		x += BUTTON;
		let id = ui.id().with(("page-tool", *tool as u8));
		if widgets::tool_button_at(ui, p, r, id, tool.icon(), tool.label(), &t.tip(*tool), t.enabled(*tool), *tool == Delete, false).clicked() {
			action = Some(t.action(*tool));
		}
	}
	if more {
		let r = egui::Rect::from_min_size(egui::pos2(rect.right() - BUTTON, rect.top()), Vec2::splat(BUTTON));
		let id = ui.id().with("page-tools-more");
		// Same id as `Popup::default_response_id` gives the button below.
		let open = egui::Popup::is_id_open(ui.ctx(), id.with("popup"));
		let resp = widgets::tool_button_at(ui, p, r, id, i::ELLIPSIS, "More page tools", "More page tools", true, false, open);
		egui::Popup::menu(&resp).width(220.0).show(|ui| {
			crate::theme::menu_rows(ui);
			let hidden: Vec<PageTool> = PageTool::ALL.iter().copied().filter(|x| !shown.contains(x)).collect();
			for (k, tool) in hidden.iter().enumerate() {
				if k > 0 && hidden[k - 1].group() != tool.group() {
					ui.separator();
				}
				let danger = *tool == Delete;
				let color = if danger { p.danger } else { p.text };
				let text = RichText::new(format!("{}  {}", tool.icon(), tool.label())).color(color);
				let b = ui.add_enabled(t.enabled(*tool), egui::Button::new(text).min_size(Vec2::new(ui.available_width(), 26.0)));
				if b.on_hover_text(t.tip(*tool)).clicked() {
					action = Some(t.action(*tool));
					ui.close();
				}
			}
		});
	}
	action
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_wide_panel_shows_every_tool_without_a_menu() {
		let (shown, more) = fit(1000.0);
		assert_eq!(shown, PageTool::ALL.to_vec());
		assert!(!more);
		assert!(row_width(&shown, false) <= 1000.0);
	}

	#[test]
	fn a_narrow_panel_keeps_the_most_used_tools_on_one_line() {
		for w in [0.0, 20.0, 60.0, 100.0, 150.0, 216.0, 250.0, 290.0] {
			let (shown, more) = fit(w);
			assert!(row_width(&shown, more) <= w || shown.is_empty(), "{w}: fits");
			// What shows is a prefix of the by-use order (shown in row order).
			let k = shown.len();
			let mut want: Vec<PageTool> = PageTool::BY_USE[..k].to_vec();
			want.sort_by_key(|t| PageTool::ALL.iter().position(|x| x == t));
			assert_eq!(shown, want, "{w}");
			assert_eq!(more, k < PageTool::ALL.len());
		}
		// The default panel (236 wide, 10 padding a side) keeps rotate, export, import and delete.
		let (shown, _) = fit(216.0);
		for t in [RotateCw, RotateCcw, Extract, InsertFile, Delete] {
			assert!(shown.contains(&t), "{t:?} at 216");
		}
	}

	#[test]
	fn hidden_tools_go_to_the_menu_and_delete_keeps_a_page() {
		let one = [3u32];
		let t = Target { count: 3, page: 3, pages: &one, picked: false };
		assert!(t.enabled(Delete));
		let all = [1u32, 2, 3];
		let t = Target { count: 3, page: 1, pages: &all, picked: true };
		assert!(!t.enabled(Delete), "deleting every page is off");
		assert!(t.tip(RotateCw).contains("3 picked pages"));
		assert!(matches!(t.action(InsertBlank), PageAction::InsertBlank { at: 4 }));
	}
}
