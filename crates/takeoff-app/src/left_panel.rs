//! Left panel: Pages (thumbnails + page tools), Bookmarks, Layers, Search.

use std::collections::HashSet;

use eframe::egui::{self, Color32, RichText, ScrollArea, Sense, Stroke, StrokeKind, Vec2};

use crate::docstate::OpenDoc;
use crate::icons as i;
use crate::theme::{self, Palette};
use crate::widgets;

mod page_tools;
pub use page_tools::PageTool;

/// Left inset of the filter, hint and group headers, so their text lines up
/// with the glyphs of the tool row above.
const INSET: f32 = 6.0;
const HEAD_H: f32 = 30.0;

#[derive(Default)]
pub struct LeftPanel {
	pub tab: usize,
	pub search_text: String,
	pub match_case: bool,
	pub whole_word: bool,
	layer_filter: String,
	/// Pages ticked for page tools.
	pub picked: HashSet<u32>,
	/// The discipline headers listed last frame, top to bottom.
	head_keys: Vec<String>,
	/// The header pinned at the top of the list last frame, if scrolled into a group.
	top_head: Option<String>,
	/// Scroll this header to the top next frame (after folding from the pinned header).
	anchor: Option<String>,
	/// A set is open: a Set tab (index 4) the app fills in.
	pub set_tab: bool,
}

/// Page actions the app runs (they rewrite the PDF and remap the takeoff).
#[derive(Debug, Clone)]
pub enum PageAction {
	Rotate { pages: Vec<u32>, quarter_turns: u32 },
	Delete { pages: Vec<u32> },
	Extract { pages: Vec<u32> },
	InsertBlank { at: u32 },
	InsertFile { at: u32 },
	Move { from: u32, to: u32 },
	Split,
	Merge,
	/// Replace sheets with a newer revision (see `slipsheet`).
	SlipSheet,
	/// Compare a page with the revision it replaced.
	CompareRevision { page: u32 },
}

/// What a click on a discipline header asks for.
enum Fold {
	Toggle(String),
	Others(String),
	All(bool),
}

/// A discipline header in the Pages list: chevron, color, name, page count.
/// Click folds it; right-click offers fold all / others. `pinned` draws it
/// over the list (sticky at the top).
#[allow(clippy::too_many_arguments)]
fn group_header(ui: &mut egui::Ui, p: &Palette, rect: egui::Rect, id: egui::Id, key: &str, color: Color32, count: usize, folded: bool, pinned: bool) -> Option<Fold> {
	let resp = ui.interact(rect, id, Sense::click());
	let name = key.replace('/', " › ");
	resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{name}, {count} page{}", if count == 1 { "" } else { "s" })));
	let width = rect.width();
	let painter = ui.painter();
	if pinned {
		painter.rect_filled(rect, 0.0, p.panel);
	}
	if resp.hovered() {
		painter.rect_filled(rect.shrink2(Vec2::new(0.0, 2.0)), 4.0, p.hover);
		ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
	}
	let c = rect.left_center();
	painter.text(c + Vec2::new(INSET + 5.0, 0.0), egui::Align2::CENTER_CENTER, if folded { i::CHEVRON_RIGHT } else { i::CHEVRON_DOWN }, theme::icon_font(11.0), p.muted);
	painter.circle_filled(c + Vec2::new(INSET + 18.0, 0.0), 3.5, color);
	let mut job = egui::text::LayoutJob::simple_singleline(name.to_uppercase(), theme::semibold(10.5), p.text2);
	job.wrap = egui::text::TextWrapping::truncate_at_width((width - 70.0).max(20.0));
	let label = painter.layout_job(job);
	painter.galley(c + Vec2::new(INSET + 28.0, -label.size().y / 2.0), label, p.text2);
	painter.text(rect.right_center() - Vec2::new(INSET, 0.0), egui::Align2::RIGHT_CENTER, count.to_string(), egui::FontId::proportional(11.0), p.muted);
	painter.line_segment([rect.left_bottom() + Vec2::new(0.0, -0.5), rect.right_bottom() + Vec2::new(0.0, -0.5)], Stroke::new(1.0, p.border));
	let mut out = None;
	let resp = resp.on_hover_text(if folded { "Click to expand · right-click for more" } else { "Click to collapse · right-click for more" });
	if resp.clicked() {
		out = Some(Fold::Toggle(key.to_string()));
	}
	resp.context_menu(|ui| {
		crate::theme::menu_rows(ui);
		if ui.button(format!("{}  Collapse the other groups", i::CHEVRONS_DOWN_UP)).clicked() {
			out = Some(Fold::Others(key.to_string()));
			ui.close();
		}
		if ui.button(format!("{}  Collapse all groups", i::CHEVRONS_DOWN_UP)).clicked() {
			out = Some(Fold::All(true));
			ui.close();
		}
		if ui.button(format!("{}  Expand all groups", i::CHEVRONS_UP_DOWN)).clicked() {
			out = Some(Fold::All(false));
			ui.close();
		}
	});
	out
}

impl LeftPanel {
	pub fn focus_search(&mut self) {
		self.tab = 3;
	}

	pub fn ui(&mut self, ui: &mut egui::Ui, doc: &mut OpenDoc, p: &Palette) -> Option<PageAction> {
		let mut action = None;
		let mut tabs = vec![(i::IMAGES, "Pages"), (i::BOOKMARK, ""), (i::LAYERS, ""), (i::SEARCH, "")];
		if self.set_tab {
			tabs.push((i::FILES, "Set"));
		} else if self.tab == 4 {
			self.tab = 0;
		}
		widgets::tabs(ui, p, &tabs, &mut self.tab);
		ui.separator();
		match self.tab {
			0 => action = self.pages(ui, doc, p),
			1 => self.bookmarks(ui, doc, p),
			2 => self.layers(ui, doc, p),
			4 => {}
			_ => self.search(ui, doc, p),
		}
		action
	}

	fn pages(&mut self, ui: &mut egui::Ui, doc: &mut OpenDoc, p: &Palette) -> Option<PageAction> {
		let mut action = None;
		let n = doc.page_count();
		let picked: Vec<u32> = {
			let mut v: Vec<u32> = self.picked.iter().copied().filter(|x| *x <= n).collect();
			v.sort();
			if v.is_empty() {
				vec![doc.page]
			} else {
				v
			}
		};
		let target = page_tools::Target { count: n, page: doc.page, pages: &picked, picked: !self.picked.is_empty() };
		ui.add_space(2.0);
		if let Some(a) = page_tools::row(ui, p, &target) {
			action = Some(a);
		}
		ui.add_space(4.0);
		// Disciplines from the document map: one compact filter, and the list grouped under them.
		let map = doc.map.clone().filter(|m| m.sheets.len() > 1);
		let groups = map.as_ref().map(crate::graph_view::discipline_groups).unwrap_or_default();
		let grouped = groups.iter().map(|g| g.subs.len()).sum::<usize>() > 1;
		if let (Some(map), true) = (&map, grouped) {
			ui.horizontal(|ui| {
				ui.spacing_mut().item_spacing.x = 2.0;
				ui.add_space(INSET);
				// Room for collapse/expand on the right, and the same inset as the left.
				let w = ui.available_width() - INSET - 28.0;
				crate::graph_view::discipline_menu(ui, p, map, &mut doc.map_filter, w);
				let open = self.head_keys.iter().any(|k| !doc.folded_groups.contains(k));
				let (icon, label) = if open { (i::CHEVRONS_DOWN_UP, "Collapse all groups") } else { (i::CHEVRONS_UP_DOWN, "Expand all groups") };
				let (r, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
				if widgets::tool_button_at(ui, p, r, ui.id().with("fold-all"), icon, label, label, !self.head_keys.is_empty(), false, false).clicked() {
					if open {
						doc.folded_groups.extend(self.head_keys.iter().cloned());
					} else {
						doc.folded_groups.clear();
					}
					// Keep the group being read at the top.
					self.anchor = self.top_head.clone();
				}
			});
			ui.add_space(2.0);
		}
		let shown: Vec<u32> = doc.filtered_pages().unwrap_or_else(|| (1..=n).collect());
		let filtered = shown.len() as u32 != n;
		let label = if !self.picked.is_empty() {
			format!("{} of {n} picked · Esc to clear", self.picked.len())
		} else if filtered {
			format!("{} of {n} pages", shown.len())
		} else {
			format!("{n} page{} · click a thumbnail's corner to pick several", if n == 1 { "" } else { "s" })
		};
		egui::Frame::new().inner_margin(egui::Margin { left: INSET as i8, right: INSET as i8, top: 0, bottom: 0 }).show(ui, |ui| {
			widgets::hint(ui, p, &label);
		});
		if !self.picked.is_empty() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
			self.picked.clear();
		}
		ui.add_space(4.0);
		// Thumbnails never widen the panel (that would feed back every frame).
		let width = ui.available_width();
		let thumb_w = (width - 36.0).clamp(80.0, 220.0);
		let counts = {
			let d = doc.doc.lock();
			let mut c = vec![0usize; n as usize + 1];
			for m in &d.data.marks {
				if let Some(x) = c.get_mut(m.page as usize) {
					*x += 1;
				}
			}
			for m in &d.data.measurements {
				if let Some(x) = c.get_mut(m.page as usize) {
					*x += 1;
				}
			}
			for a in &d.data.annotations {
				if let Some(x) = c.get_mut(a.page as usize) {
					*x += 1;
				}
			}
			c
		};
		let revised: HashSet<u32> = doc.doc.lock().data.sheet_revisions.iter().map(|r| r.page).collect();
		let row_h = {
			let (w, h) = doc.page_size(1);
			thumb_w * (h / w) as f32 + 30.0
		};
		// Rows: a header per discipline (in the order the set uses them), then its pages.
		enum Row {
			Head(String, egui::Color32, usize, bool),
			Page(u32),
		}
		let mut rows: Vec<Row> = Vec::new();
		if grouped {
			let mut seen: Vec<u32> = Vec::new();
			for g in &groups {
				for (key, _, _) in &g.subs {
					let pages: Vec<u32> = shown.iter().copied().filter(|pg| doc.map.as_ref().and_then(|m| m.sheet(*pg)).is_some_and(|s| crate::docstate::discipline_key(s.discipline.as_deref()) == *key)).collect();
					if pages.is_empty() {
						continue;
					}
					let folded = doc.folded_groups.contains(key);
					rows.push(Row::Head(key.clone(), g.color, pages.len(), folded));
					seen.extend(&pages);
					if !folded {
						rows.extend(pages.into_iter().map(Row::Page));
					}
				}
			}
			let rest: Vec<u32> = shown.iter().copied().filter(|pg| !seen.contains(pg)).collect();
			if !rest.is_empty() {
				let key = "Not in the map".to_string();
				let folded = doc.folded_groups.contains(&key);
				rows.push(Row::Head(key, p.muted, rest.len(), folded));
				if !folded {
					rows.extend(rest.into_iter().map(Row::Page));
				}
			}
		} else {
			rows.extend(shown.iter().copied().map(Row::Page));
		}
		let heights: Vec<f32> = rows.iter().map(|r| if matches!(r, Row::Head(..)) { HEAD_H } else { row_h }).collect();
		let tops: Vec<f32> = heights
			.iter()
			.scan(0.0, |y, h| {
				let top = *y;
				*y += h;
				Some(top)
			})
			.collect();
		let total: f32 = heights.iter().sum();
		self.head_keys = rows.iter().filter_map(|r| if let Row::Head(k, ..) = r { Some(k.clone()) } else { None }).collect();
		let mut fold: Option<Fold> = None;
		let mut scroll = ScrollArea::vertical().auto_shrink(false);
		if let Some(key) = self.anchor.take() {
			if let Some(k) = rows.iter().position(|r| matches!(r, Row::Head(h, ..) if *h == key)) {
				scroll = scroll.vertical_scroll_offset(tops[k]);
			}
		}
		let mut top_head = None;
		scroll.show_viewport(ui, |ui, vp| {
			ui.set_max_width(width);
			let (full, _) = ui.allocate_exact_size(Vec2::new(width, total), Sense::hover());
			for (k, r) in rows.iter().enumerate() {
				let h = heights[k];
				let top = tops[k];
				if top + h < vp.min.y || top > vp.max.y {
					continue;
				}
				let rect = egui::Rect::from_min_size(egui::pos2(full.left(), full.top() + top), Vec2::new(width, h));
				let page = match r {
					Row::Head(key, color, count, folded) => {
						if let Some(f) = group_header(ui, p, rect, ui.id().with(("disc", key)), key, *color, *count, *folded, false) {
							fold = Some(f);
						}
						continue;
					}
					Row::Page(pg) => *pg,
				};
				let (w, h) = doc.page_size(page);
				let th = thumb_w * (h / w) as f32;
				ui.scope_builder(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Center)), |ui| {
					let (rect, resp) = ui.allocate_exact_size(Vec2::new(thumb_w, th), Sense::click_and_drag());
					let current = page == doc.page;
					let painter = ui.painter();
					painter.rect_filled(rect.translate(Vec2::new(0.0, 2.0)), 2.0, Color32::from_black_alpha(if p.dark { 70 } else { 20 }));
					painter.rect_filled(rect, 2.0, Color32::WHITE);
					if ui.is_rect_visible(rect) {
						if let Some(t) = doc.thumb(page) {
							painter.image(t.id(), rect, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0)), Color32::WHITE);
						}
					}
					let stroke = if current { Stroke::new(2.5, p.accent) } else if resp.hovered() { Stroke::new(1.0, p.text2) } else { Stroke::new(1.0, p.border) };
					painter.rect_stroke(rect, 2.0, stroke, StrokeKind::Outside);
					// Pick box (top-left) for multi-page actions.
					let pick = egui::Rect::from_min_size(rect.left_top() + Vec2::splat(6.0), Vec2::splat(16.0));
					let picked = self.picked.contains(&page);
					if picked || resp.hovered() {
						painter.rect_filled(pick, 3.0, if picked { p.accent_fill } else { Color32::from_white_alpha(220) });
						painter.rect_stroke(pick, 3.0, Stroke::new(1.0, if picked { p.accent_fill } else { Color32::from_gray(150) }), StrokeKind::Inside);
						if picked {
							painter.text(pick.center(), egui::Align2::CENTER_CENTER, i::CHECK, theme::icon_font(11.0), p.on_accent);
						}
					}
					if revised.contains(&page) {
						let at = rect.left_bottom() + Vec2::new(14.0, -12.0);
						painter.circle_filled(at, 9.0, Color32::from_white_alpha(230));
						painter.text(at, egui::Align2::CENTER_CENTER, i::HISTORY, theme::icon_font(11.0), p.accent);
					}
					if counts[page as usize] > 0 {
						let txt = counts[page as usize].to_string();
						let g = painter.layout_no_wrap(txt, theme::semibold(10.0), Color32::WHITE);
						let br = egui::Rect::from_min_size(rect.right_top() + Vec2::new(-g.size().x - 14.0, 6.0), g.size() + Vec2::new(8.0, 2.0));
						painter.rect_filled(br, br.height() / 2.0, p.accent_fill);
						painter.galley(br.min + Vec2::new(4.0, 1.0), g, p.on_accent);
					}
					if resp.clicked() {
						if resp.interact_pointer_pos().is_some_and(|pos| pick.expand(4.0).contains(pos)) || ui.input(|i| i.modifiers.command || i.modifiers.shift) {
							if !self.picked.remove(&page) {
								self.picked.insert(page);
							}
						} else {
							doc.go_to_page(page);
						}
					}
					// Drag a thumbnail onto another to move the page (in the plain list only).
					if resp.drag_stopped() && !filtered && !grouped {
						if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
							let rel = ((pos.y - rect.top()) / row_h).round() as i64;
							let to = (page as i64 + rel).clamp(1, n as i64) as u32;
							if to != page {
								action = Some(PageAction::Move { from: page, to });
							}
						}
					}
					resp.context_menu(|ui| {
						crate::theme::menu_rows(ui);
						if ui.button(format!("{}  Rotate clockwise", i::ROTATE_CW)).clicked() {
							action = Some(PageAction::Rotate { pages: vec![page], quarter_turns: 1 });
							ui.close();
						}
						if revised.contains(&page) && ui.button(format!("{}  Compare with the previous revision", i::GIT_COMPARE_ARROWS)).clicked() {
							action = Some(PageAction::CompareRevision { page });
							ui.close();
						}
						if ui.button(format!("{}  Extract page", i::FILE_OUTPUT)).clicked() {
							action = Some(PageAction::Extract { pages: vec![page] });
							ui.close();
						}
						if ui.button(format!("{}  Insert blank page after", i::FILE_PLUS)).clicked() {
							action = Some(PageAction::InsertBlank { at: page + 1 });
							ui.close();
						}
						if n > 1 && ui.button(format!("{}  Delete page", i::TRASH_2)).clicked() {
							action = Some(PageAction::Delete { pages: vec![page] });
							ui.close();
						}
					});
					let label = doc.page_label(page);
					let text = match doc.sheet_name(page) {
						Some(name) => format!("{page} · {name}"),
						None if label.starts_with("Page ") => format!("{page}"),
						None => format!("{page} · {label}"),
					};
					// One line, so every row keeps the height the list was laid out with.
					ui.add(egui::Label::new(RichText::new(text).size(11.5).color(if current { p.text } else { p.text2 }).font(if current { theme::semibold(11.5) } else { theme::medium(11.5) })).truncate());
					ui.add_space(6.0);
				});
			}
			// Sticky header: the group scrolled into stays pinned at the top, pushed
			// up by the next group's header as it arrives.
			let pinned = rows.iter().enumerate().filter(|(k, r)| matches!(r, Row::Head(..)) && tops[*k] < vp.min.y).map(|(k, _)| k).next_back();
			if let Some(k) = pinned {
				if let Row::Head(key, color, count, folded) = &rows[k] {
					let next = rows.iter().enumerate().skip(k + 1).find(|(_, r)| matches!(r, Row::Head(..))).map(|(j, _)| tops[j]).unwrap_or(f32::INFINITY);
					let y = vp.min.y.min(next - HEAD_H);
					let rect = egui::Rect::from_min_size(egui::pos2(full.left(), full.top() + y), Vec2::new(width, HEAD_H));
					top_head = Some(key.clone());
					if let Some(f) = group_header(ui, p, rect, ui.id().with(("disc-pinned", key)), key, *color, *count, *folded, true) {
						// Folding from the pinned header keeps that header in view.
						if matches!(f, Fold::Toggle(_)) {
							self.anchor = Some(key.clone());
						}
						fold = Some(f);
					}
				}
			}
		});
		match fold {
			Some(Fold::Toggle(k)) => {
				if !doc.folded_groups.remove(&k) {
					doc.folded_groups.insert(k);
				}
			}
			Some(Fold::Others(k)) => {
				doc.folded_groups.extend(self.head_keys.iter().filter(|x| **x != k).cloned());
				doc.folded_groups.remove(&k);
				self.anchor = Some(k);
			}
			Some(Fold::All(true)) => {
				doc.folded_groups.extend(self.head_keys.iter().cloned());
				self.anchor = top_head.clone();
			}
			Some(Fold::All(false)) => {
				doc.folded_groups.clear();
				self.anchor = top_head.clone();
			}
			None => {}
		}
		self.top_head = top_head;
		action
	}

	fn bookmarks(&mut self, ui: &mut egui::Ui, doc: &mut OpenDoc, p: &Palette) {
		if doc.outline.is_empty() {
			widgets::empty_state(ui, p, i::BOOKMARK, "No bookmarks", "This PDF has no outline.");
			return;
		}
		let items = doc.outline.clone();
		ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
			for b in &items {
				ui.horizontal(|ui| {
					ui.add_space(b.depth as f32 * 14.0);
					let current = b.page == Some(doc.page);
					let text = RichText::new(&b.title).color(if current { p.accent } else { p.text }).size(12.5);
					let resp = ui.add(egui::Label::new(text).truncate().sense(Sense::click()));
					if let Some(pg) = b.page {
						if resp.clicked() {
							doc.go_to_page(pg);
						}
						resp.on_hover_text(format!("Page {pg}"));
					}
				});
			}
		});
	}

	fn layers(&mut self, ui: &mut egui::Ui, doc: &mut OpenDoc, p: &Palette) {
		if doc.layers.is_empty() {
			widgets::empty_state(ui, p, i::LAYERS, "No layers", "This PDF has no optional-content layers.");
			return;
		}
		let mut hidden = doc.hidden_layers();
		let mut changed = false;
		ui.add(egui::TextEdit::singleline(&mut self.layer_filter).hint_text(format!("{} Filter layers", i::FILTER)).desired_width(f32::INFINITY));
		ui.horizontal(|ui| {
			if ui.small_button(format!("{} Show all", i::EYE)).clicked() {
				hidden.clear();
				changed = true;
			}
			if ui.small_button(format!("{} Hide all", i::EYE_OFF)).clicked() {
				hidden = doc.layers.iter().cloned().collect();
				changed = true;
			}
		});
		widgets::hint(ui, p, &format!("{} layers · {} hidden · the AI sees the same layers", doc.layers.len(), hidden.len()));
		let filter = self.layer_filter.to_lowercase();
		let descriptions: std::collections::HashMap<String, String> =
			doc.doc.lock().data.layers.iter().filter_map(|l| l.description.clone().map(|d| (l.name.clone(), d))).collect();
		ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
			for name in doc.layers.clone().iter().filter(|n| filter.is_empty() || n.to_lowercase().contains(&filter)) {
				let visible = !hidden.contains(name);
				ui.horizontal(|ui| {
					let icon = if visible { i::EYE } else { i::EYE_OFF };
					if widgets::icon_button(ui, p, icon, if visible { "Hide layer" } else { "Show layer" }, false).clicked() {
						if visible {
							hidden.insert(name.clone());
						} else {
							hidden.remove(name);
						}
						changed = true;
					}
					let resp = ui.add(egui::Label::new(RichText::new(name).color(if visible { p.text } else { p.muted }).size(12.5)).truncate());
					if let Some(d) = descriptions.get(name) {
						resp.on_hover_text(d);
					}
				});
			}
		});
		if changed {
			doc.set_hidden_layers(hidden);
		}
	}

	fn search(&mut self, ui: &mut egui::Ui, doc: &mut OpenDoc, p: &Palette) {
		let resp = ui.add(egui::TextEdit::singleline(&mut self.search_text).hint_text(format!("{}  Search drawing text", i::SEARCH)).desired_width(f32::INFINITY));
		if self.tab == 3 && doc.search.is_none() && self.search_text.is_empty() {
			resp.request_focus();
		}
		ui.horizontal(|ui| {
			let a = ui.checkbox(&mut self.match_case, "Match case").changed();
			let b = ui.checkbox(&mut self.whole_word, "Whole words").changed();
			if (a || b) && !self.search_text.is_empty() {
				doc.start_search(self.search_text.clone(), self.match_case, self.whole_word);
			}
		});
		if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) || (resp.changed() && self.search_text.len() >= 3) {
			doc.start_search(self.search_text.clone(), self.match_case, self.whole_word);
		}
		let Some(s) = &doc.search else {
			widgets::hint(ui, p, "Finds text across every sheet: notes, tags, room names, title blocks.");
			return;
		};
		let status = if s.done { format!("{} results", s.hits.len()) } else { format!("{} results so far…", s.hits.len()) };
		widgets::hint(ui, p, &status);
		let hits = s.hits.clone();
		let mut go = None;
		ScrollArea::vertical().auto_shrink(false).show_rows(ui, 44.0, hits.len(), |ui, range| {
			for idx in range {
				let h = &hits[idx];
				let active = doc.search.as_ref().and_then(|s| s.active) == Some(idx);
				let frame = egui::Frame::new().fill(if active { p.hover } else { Color32::TRANSPARENT }).corner_radius(4).inner_margin(egui::Margin::symmetric(6, 4));
				let r = frame.show(ui, |ui| {
					ui.set_width(ui.available_width());
					ui.label(RichText::new(doc.page_label(h.page)).font(theme::semibold(11.0)).color(p.text2));
					ui.add(egui::Label::new(RichText::new(&h.context).size(12.0).color(p.text)).truncate());
				});
				if r.response.interact(Sense::click()).clicked() {
					go = Some(idx);
				}
			}
		});
		if let Some(idx) = go {
			let h = hits[idx].clone();
			if let Some(s) = &mut doc.search {
				s.active = Some(idx);
			}
			doc.zoom_to(h.page, (h.rect.0 - 0.05, h.rect.1 - 0.05, h.rect.2 + 0.1, h.rect.3 + 0.1));
		}
	}
}
