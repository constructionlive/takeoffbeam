//! The Markups List (bottom panel): every markup and quantity as a sortable,
//! filterable table, Bluebeam-style, with custom columns and CSV export.

use eframe::egui::{self, RichText};
use egui_extras::{Column, TableBuilder};
use takeoff_core::list::{rows, MarkupRow, RowKind};
use takeoff_core::{FieldDef, ItemRef, MarkStatus};

use crate::docstate::OpenDoc;
use crate::icons as i;
use crate::theme::{self, hex, Palette};
use crate::widgets;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortBy {
	Page,
	Space,
	Subject,
	Kind,
	Quantity,
	Author,
	Date,
	Status,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
	ThisPage,
	All,
}

pub struct MarkupsList {
	filter: String,
	sort: SortBy,
	ascending: bool,
	scope: Scope,
	only_pending: bool,
	new_column: String,
	/// Only rows in this space (or the spaces inside it).
	space: Option<String>,
	cache: Option<(u64, Vec<MarkupRow>)>,
	/// Last row clicked without Shift: where a Shift-click range starts.
	anchor: Option<String>,
}

impl Default for MarkupsList {
	fn default() -> Self {
		Self { filter: String::new(), sort: SortBy::Page, ascending: true, scope: Scope::All, only_pending: false, new_column: String::new(), space: None, cache: None, anchor: None }
	}
}

pub enum ListAction {
	ExportCsv,
	ExportSummary,
	ExportXlsx,
}

impl MarkupsList {
	pub fn ui(&mut self, ui: &mut egui::Ui, doc: &mut OpenDoc, p: &Palette) -> Option<ListAction> {
		let rev = doc.doc.lock().revision();
		if self.cache.as_ref().is_none_or(|(r, _)| *r != rev) {
			self.cache = Some((rev, rows(&doc.doc.lock())));
		}
		let all = self.cache.as_ref().unwrap().1.clone();
		let custom: Vec<FieldDef> = doc.doc.lock().data.custom_fields.clone();
		let spaces: Vec<(String, String, usize)> = {
			let d = doc.doc.lock();
			let sp = takeoff_core::spaces::Spaces::new(&d.data);
			sp.tree().into_iter().map(|(s, depth)| (s.id.clone(), s.name.clone(), depth)).collect()
		};
		if self.space.as_ref().is_some_and(|f| !spaces.iter().any(|s| &s.0 == f)) {
			self.space = None;
		}

		// The toolbar shows how many rows Select all takes; it may change what's shown.
		let before = (self.filter.clone(), self.scope, self.only_pending, self.space.clone());
		let mut shown = self.visible(&all, doc);
		let (action, select_all) = self.toolbar(ui, doc, p, &custom, &spaces, all.len(), shown.len());
		if before != (self.filter.clone(), self.scope, self.only_pending, self.space.clone()) {
			shown = self.visible(&all, doc);
		}
		if select_all {
			doc.selection = shown.iter().map(|r| r.item.id().to_string()).collect();
		}
		if shown.is_empty() {
			widgets::hint(ui, p, "No markups match. Everything you or the AI draw shows up here.");
			return action;
		}

		let mut sort_header = |ui: &mut egui::Ui, label: &str, by: SortBy| {
			let arrow = if self.sort == by { if self.ascending { format!(" {}", i::ARROW_UP) } else { format!(" {}", i::ARROW_DOWN) } } else { String::new() };
			if ui.add(egui::Button::new(RichText::new(format!("{label}{arrow}")).font(theme::semibold(11.5)).color(p.text2)).frame(false)).clicked() {
				if self.sort == by {
					self.ascending = !self.ascending;
				} else {
					self.sort = by;
					self.ascending = true;
				}
			}
		};
		let mut go_to: Option<(u32, ItemRef, bool)> = None;
		let mut clicked: Option<usize> = None;
		let text_h = 24.0;
		// Selectable labels would take the click; the row should get it wherever you click.
		ui.style_mut().interaction.selectable_labels = false;
		// Wider than the panel: scroll sideways. The table keeps its own vertical
		// scroll inside, so the header moves sideways with the rows but stays on top.
		egui::ScrollArea::horizontal().id_salt("markups-hscroll").auto_shrink([false, true]).show(ui, |ui| {
			let mut table = TableBuilder::new(ui)
				.striped(true)
				.resizable(true)
				.sense(egui::Sense::click())
				.cell_layout(egui::Layout::left_to_right(egui::Align::Center))
				.column(Column::exact(44.0))
				.column(Column::initial(130.0).at_least(50.0))
				.column(Column::initial(90.0).at_least(60.0))
				.column(Column::initial(170.0).at_least(80.0))
				.column(Column::exact(36.0))
				.column(Column::initial(120.0).at_least(60.0))
				.column(Column::initial(110.0).at_least(60.0))
				.column(Column::initial(120.0).at_least(40.0))
				.column(Column::initial(90.0).at_least(40.0))
				.column(Column::initial(90.0).at_least(40.0))
				.column(Column::initial(80.0).at_least(40.0));
			for _ in &custom {
				table = table.column(Column::initial(100.0).at_least(40.0));
			}
			table = table.column(Column::remainder().at_least(80.0)).min_scrolled_height(0.0);
			table
				.header(22.0, |mut h| {
					h.col(|ui| sort_header(ui, "Page", SortBy::Page));
					h.col(|ui| sort_header(ui, "Space", SortBy::Space));
					h.col(|ui| sort_header(ui, "Type", SortBy::Kind));
					h.col(|ui| sort_header(ui, "Subject", SortBy::Subject));
					h.col(|ui| {
						ui.label(RichText::new("#").font(theme::semibold(11.5)).color(p.text2));
					});
					h.col(|ui| {
						ui.label(RichText::new("Label").font(theme::semibold(11.5)).color(p.text2));
					});
					h.col(|ui| sort_header(ui, "Quantity", SortBy::Quantity));
					h.col(|ui| {
						ui.label(RichText::new("Details").font(theme::semibold(11.5)).color(p.text2));
					});
					h.col(|ui| sort_header(ui, "Status", SortBy::Status));
					h.col(|ui| sort_header(ui, "Author", SortBy::Author));
					h.col(|ui| sort_header(ui, "Date", SortBy::Date));
					for f in &custom {
						h.col(|ui| {
							ui.label(RichText::new(&f.name).font(theme::semibold(11.5)).color(p.text2));
						});
					}
					h.col(|ui| {
						ui.label(RichText::new("Note").font(theme::semibold(11.5)).color(p.text2));
					});
				})
				.body(|body| {
					body.rows(text_h, shown.len(), |mut row| {
						let r = &shown[row.index()];
						let selected = doc.selection.contains(r.item.id());
						row.set_selected(selected);
						row.col(|ui| {
							ui.label(RichText::new(r.page.to_string()).color(p.text2));
						});
						row.col(|ui| {
							ui.add(egui::Label::new(RichText::new(&r.space).size(12.0)).truncate());
						});
						row.col(|ui| {
							let icon = match r.kind {
								RowKind::Count => i::HASH,
								RowKind::Length => i::RULER,
								RowKind::Perimeter => i::WAYPOINTS,
								RowKind::Area => i::PENTAGON,
								RowKind::Angle => i::TRIANGLE_RIGHT,
								RowKind::Annotation(_) => i::PEN_LINE,
							};
							ui.label(RichText::new(format!("{icon} {}", r.kind.label())).size(12.0));
						});
						row.col(|ui| {
							widgets::swatch(ui, hex(&r.color), 10.0);
							ui.add(egui::Label::new(RichText::new(&r.subject).size(12.5)).truncate());
						});
						row.col(|ui| {
							if let Some(n) = r.number {
								ui.label(RichText::new(n.to_string()).color(p.text2));
							}
						});
						row.col(|ui| {
							ui.add(egui::Label::new(RichText::new(&r.label).size(12.0)).truncate());
						});
						row.col(|ui| {
							ui.label(RichText::new(&r.quantity).font(theme::semibold(12.0)));
						});
						row.col(|ui| {
							ui.add(egui::Label::new(RichText::new(&r.extra).size(11.5).color(p.text2)).truncate());
						});
						row.col(|ui| {
							let color = match r.status.as_str() {
								"Pending" => p.accent,
								"Confirmed" | "Accepted" | "Completed" => p.success,
								"Rejected" => p.danger,
								_ => p.text2,
							};
							ui.label(RichText::new(&r.status).size(12.0).color(color));
						});
						row.col(|ui| {
							ui.add(egui::Label::new(RichText::new(&r.author).size(12.0)).truncate());
						});
						row.col(|ui| {
							ui.label(RichText::new(&r.date).size(12.0).color(p.text2));
						});
						for f in &custom {
							row.col(|ui| {
								ui.add(egui::Label::new(RichText::new(r.fields.get(&f.id).cloned().unwrap_or_default()).size(12.0)).truncate());
							});
						}
						row.col(|ui| {
							ui.add(egui::Label::new(RichText::new(&r.note).size(12.0).color(p.text2)).truncate());
						});
						let resp = row.response();
						if resp.clicked() {
							clicked = Some(row.index());
						}
						if resp.double_clicked() {
							go_to = Some((r.page, r.item.clone(), true));
						}
					});
				});
		});
		if let Some(k) = clicked {
			let mods = ui.input(|i| i.modifiers);
			let id = shown[k].item.id().to_string();
			if mods.shift {
				// Range from the last plain/⌘ click to this row, added to the selection.
				let from = self.anchor.as_ref().and_then(|a| shown.iter().position(|r| r.item.id() == a)).unwrap_or(k);
				let (lo, hi) = (from.min(k), from.max(k));
				doc.selection.extend(shown[lo..=hi].iter().map(|r| r.item.id().to_string()));
			} else if mods.command || mods.ctrl {
				// Toggle one row.
				if !doc.selection.remove(&id) {
					doc.selection.insert(id.clone());
				}
				self.anchor = Some(id);
			} else {
				go_to = Some((shown[k].page, shown[k].item.clone(), false));
				self.anchor = Some(id);
			}
		}
		if let Some((page, item, zoom)) = go_to {
			if page != doc.page {
				doc.go_to_page(page);
			}
			doc.selection.clear();
			doc.selection.insert(item.id().to_string());
			if zoom {
				if let Some(b) = item_bounds(doc, &item) {
					doc.zoom_to(page, b);
				}
			}
		}
		action
	}

	/// The rows the filters let through, sorted.
	fn visible(&self, all: &[MarkupRow], doc: &OpenDoc) -> Vec<MarkupRow> {
		let needle = self.filter.to_lowercase();
		let in_space: Option<std::collections::HashSet<String>> = self.space.as_ref().map(|f| {
			let d = doc.doc.lock();
			let sp = takeoff_core::spaces::Spaces::new(&d.data);
			d.data.spaces.iter().filter(|s| sp.is_within(Some(&s.id), f)).map(|s| s.id.clone()).collect()
		});
		let mut shown: Vec<MarkupRow> = all
			.iter()
			.filter(|r| self.scope == Scope::All || r.page == doc.page)
			.filter(|r| in_space.as_ref().is_none_or(|set| r.space_id.as_ref().is_some_and(|s| set.contains(s))))
			.filter(|r| !self.only_pending || r.status == "Pending")
			.filter(|r| needle.is_empty() || [&r.subject, &r.label, &r.note, &r.author, &r.status, &r.quantity, &r.space].iter().any(|s| s.to_lowercase().contains(&needle)) || r.fields.values().any(|v| v.to_lowercase().contains(&needle)))
			.cloned()
			.collect();
		let key = |r: &MarkupRow| -> (String, f64) {
			match self.sort {
				SortBy::Page => (format!("{:06}{}{:06}", r.page, r.subject, r.number.unwrap_or(0)), 0.0),
				SortBy::Space => (format!("{}\u{0}{:06}{}{:06}", r.space, r.page, r.subject, r.number.unwrap_or(0)), 0.0),
				SortBy::Subject => (format!("{}{:06}", r.subject, r.number.unwrap_or(0)), 0.0),
				SortBy::Kind => (format!("{:?}{}", r.kind, r.subject), 0.0),
				SortBy::Quantity => (String::new(), r.value.unwrap_or(0.0)),
				SortBy::Author => (r.author.clone(), 0.0),
				SortBy::Date => (format!("{:020}", r.modified_ms), 0.0),
				SortBy::Status => (r.status.clone(), 0.0),
			}
		};
		shown.sort_by(|a, b| {
			let (ka, kb) = (key(a), key(b));
			ka.0.cmp(&kb.0).then(ka.1.total_cmp(&kb.1))
		});
		if !self.ascending {
			shown.reverse();
		}
		shown
	}

	fn scope_text(&self) -> String {
		let scope = if self.scope == Scope::All { "All pages" } else { "This page" };
		if self.only_pending { format!("{}  {scope} · To review  {}", i::SPARKLES, i::CHEVRON_DOWN) } else { format!("{scope}  {}", i::CHEVRON_DOWN) }
	}

	/// The toolbar: one row, always. Title, the selection's actions (when rows are
	/// selected), filter, scope and space on the left; Select all, Export, Columns
	/// and "⋯" on the right. When it runs out of room, parts shrink in `STEPS`
	/// order instead of wrapping. Returns the export asked for and whether Select
	/// all was clicked (applied once the rows are filtered).
	#[allow(clippy::too_many_arguments)]
	fn toolbar(&mut self, ui: &mut egui::Ui, doc: &mut OpenDoc, p: &Palette, custom: &[FieldDef], spaces: &[(String, String, usize)], total: usize, shown: usize) -> (Option<ListAction>, bool) {
		let mut action = None;
		let mut select_all = false;
		let n = doc.selection.len();
		let pending = if n == 0 {
			0
		} else {
			let d = doc.doc.lock();
			d.data.marks.iter().filter(|m| doc.selection.contains(&m.id) && m.status == MarkStatus::Pending).count()
		};
		let space_name = self.space.as_ref().and_then(|f| spaces.iter().find(|s| &s.0 == f)).map(|s| s.1.clone()).unwrap_or_else(|| "All spaces".into());
		let space_text = format!("{}  {}", short(&space_name, 18), i::CHEVRON_DOWN);
		let scope_text = self.scope_text();
		let title = RichText::new("Markups").font(theme::semibold(13.0));
		let count = RichText::new(format!("{total}")).size(12.0).color(p.muted);
		let picked = RichText::new(format!("{n} selected")).font(theme::semibold(12.5)).color(p.accent);
		let confirm = format!("{}  Confirm {pending}", i::CHECK);
		let delete = format!("{}  Delete {n}", i::TRASH_2);
		let clear = format!("{}  Clear", i::X);
		let select_text = format!("{}  Select all ({shown})", i::SQUARE_DASHED);
		let export_text = format!("{}  Export", i::DOWNLOAD);
		let review = format!("{} To review", i::SPARKLES);

		// Each part's width in each form, to pick the forms that fit.
		let pad = 2.0 * ui.spacing().button_padding.x;
		let tw = |t: RichText| text_width(ui, t);
		let bw = |t: &str| tw(RichText::new(t)) + pad;
		let mut widths = [[0.0f32; 4]; PARTS];
		let mut present = [true; PARTS];
		widths[Part::Title as usize] = [tw(title.clone()) + GAP + tw(count.clone()), tw(count.clone()), 0.0, 0.0];
		let buttons = if pending > 0 { 3.0 } else { 2.0 };
		let sel_full = tw(picked.clone()) + if pending > 0 { GAP + bw(&confirm) } else { 0.0 } + GAP + bw(&delete) + GAP + bw(&clear);
		widths[Part::Selection as usize] = [sel_full, sel_full, tw(picked.clone()) + buttons * (GAP + ICON), 0.0];
		present[Part::Selection as usize] = n > 0;
		widths[Part::Filter as usize] = [FILTER_FULL, FILTER_MIN, ICON, 0.0];
		let scope_full = bw("All pages") + GAP + bw("This page") + GAP + bw(&review);
		widths[Part::Scope as usize] = [scope_full, bw(&scope_text), bw(&scope_text), 0.0];
		widths[Part::Space as usize] = [bw(&space_text); 4];
		widths[Part::Space as usize][3] = 0.0;
		present[Part::Space as usize] = !spaces.is_empty();
		widths[Part::SelectAll as usize] = [bw(&select_text), bw(&select_text), ICON, ICON];
		widths[Part::Export as usize] = [bw(&export_text), bw(&export_text), ICON, 0.0];
		let width = ui.available_width();
		let (forms, used) = fit(width, &present, &widths);
		let form = |part: Part| forms[part as usize];
		let more = (0..PARTS).any(|k| present[k] && forms[k] == Form::Menu);
		let field_w = if form(Part::Filter) == Form::Full { FILTER_FULL } else { (FILTER_MIN + width - used).clamp(FILTER_MIN, FILTER_FULL) };
		let select_tip = format!("Select every row shown ({shown}, filters apply)\nClick a row to select · ⌘-click to add or remove · Shift-click for a range");
		let delete_tip = "Undo brings them back (⌘Z). Locked items are kept.";

		ui.horizontal(|ui| {
			ui.spacing_mut().item_spacing.x = GAP;
			if form(Part::Title) == Form::Full {
				ui.label(title);
			}
			ui.label(count).on_hover_text(format!("{total} markups"));
			if n > 0 {
				ui.label(picked);
				let full = form(Part::Selection) == Form::Full;
				let b = |ui: &mut egui::Ui, icon: &str, text: &str, name: &str, tip: &str, danger: bool| {
					let color = if danger { p.danger } else { p.text };
					if full {
						named(ui.add(egui::Button::new(RichText::new(text).color(color))), name).on_hover_text(tip)
					} else {
						icon_btn(ui, RichText::new(icon).color(color), name, tip, false)
					}
				};
				if pending > 0 && b(ui, i::CHECK, &confirm, &format!("Confirm {pending}"), &format!("Confirm the {pending} pending"), false).clicked() {
					let ids = doc.selection.clone();
					doc.doc.lock().edit("Confirm", |d| {
						for m in d.marks.iter_mut().filter(|m| ids.contains(&m.id)) {
							m.status = MarkStatus::Confirmed;
						}
					});
				}
				if b(ui, i::TRASH_2, &delete, &format!("Delete {n}"), &format!("Delete {n}. {delete_tip}"), true).clicked() {
					let ids = doc.selection.clone();
					doc.doc.lock().edit("Delete", |d| d.delete_ids(&ids));
					doc.selection.clear();
				}
				if b(ui, i::X, &clear, "Clear selection", "Clear the selection", false).clicked() {
					doc.selection.clear();
				}
			}
			match form(Part::Filter) {
				Form::Full | Form::Short => {
					let hint = if field_w < 190.0 { format!("{}  Filter…", i::FILTER) } else { format!("{}  Filter subject, label, note…", i::FILTER) };
					ui.add_sized([field_w, ui.spacing().interact_size.y], egui::TextEdit::singleline(&mut self.filter).hint_text(hint));
				}
				Form::Icon => {
					let id = ui.id().with("markups-filter");
					let open = egui::Popup::is_id_open(ui.ctx(), id);
					let tip = if self.filter.is_empty() { "Filter subject, label, note…".to_string() } else { format!("Filter: {}", self.filter) };
					let r = icon_btn(ui, RichText::new(i::FILTER), "Filter", &tip, open || !self.filter.is_empty());
					egui::Popup::menu(&r).id(id).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).width(240.0).show(|ui| {
						crate::theme::menu_rows(ui);
						let e = ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text(format!("{}  Filter subject, label, note…", i::FILTER)).desired_width(f32::INFINITY));
						if !open {
							e.request_focus();
						}
					});
				}
				Form::Menu => {}
			}
			match form(Part::Scope) {
				Form::Full => {
					ui.selectable_value(&mut self.scope, Scope::All, "All pages");
					ui.selectable_value(&mut self.scope, Scope::ThisPage, "This page");
					ui.toggle_value(&mut self.only_pending, review.as_str());
				}
				Form::Short | Form::Icon => {
					let r = named(ui.button(scope_text.as_str()), "Show").on_hover_text("Which markups the list shows");
					egui::Popup::menu(&r).width(180.0).show(|ui| {
						crate::theme::menu_rows(ui);
						self.scope_rows(ui, &review);
					});
				}
				Form::Menu => {}
			}
			if !spaces.is_empty() && form(Part::Space) != Form::Menu {
				let r = named(ui.button(space_text.as_str()), "Space").on_hover_text(format!("Only rows in a space: {space_name}"));
				egui::Popup::menu(&r).width(200.0).show(|ui| {
					crate::theme::menu_rows(ui);
					self.space_rows(ui, spaces);
				});
			}
			ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
				if more {
					let id = ui.id().with("markups-more");
					let open = egui::Popup::is_id_open(ui.ctx(), id);
					let r = icon_btn(ui, RichText::new(i::ELLIPSIS), "More", "More list controls", open);
					egui::Popup::menu(&r).id(id).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).width(240.0).show(|ui| {
						crate::theme::menu_rows(ui);
						if form(Part::Filter) == Form::Menu {
							ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text(format!("{}  Filter subject, label, note…", i::FILTER)).desired_width(f32::INFINITY));
							ui.add_space(4.0);
						}
						if form(Part::Scope) == Form::Menu {
							widgets::section_label(ui, p, "Show");
							if self.scope_rows(ui, &review) {
								ui.close();
							}
						}
						if !spaces.is_empty() && form(Part::Space) == Form::Menu {
							widgets::section_label(ui, p, "Space");
							if self.space_rows(ui, spaces) {
								ui.close();
							}
						}
						if form(Part::Export) == Form::Menu {
							widgets::section_label(ui, p, "Export");
							if let Some(a) = export_rows(ui) {
								action = Some(a);
								ui.close();
							}
						}
					});
				}
				let id = ui.id().with("markups-columns");
				let open = egui::Popup::is_id_open(ui.ctx(), id);
				let r = icon_btn(ui, RichText::new(i::TABLE), "Columns", "Columns: add or remove custom columns", open);
				egui::Popup::menu(&r).id(id).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).width(240.0).show(|ui| {
					crate::theme::menu_rows(ui);
					widgets::section_label(ui, p, "Custom columns");
					for f in custom {
						ui.horizontal(|ui| {
							ui.label(&f.name);
							if ui.small_button(i::X).on_hover_text("Remove column").clicked() {
								let id = f.id.clone();
								doc.doc.lock().edit("Remove column", |d| d.custom_fields.retain(|x| x.id != id));
							}
						});
					}
					ui.horizontal(|ui| {
						ui.add(egui::TextEdit::singleline(&mut self.new_column).hint_text("New column name").desired_width(140.0));
						if ui.button(i::PLUS).clicked() && !self.new_column.trim().is_empty() {
							let f = FieldDef { id: takeoff_core::new_id("f"), name: self.new_column.trim().to_string() };
							doc.doc.lock().edit("Add column", |d| d.custom_fields.push(f));
							self.new_column.clear();
						}
					});
				});
				match form(Part::Export) {
					Form::Full | Form::Short | Form::Icon => {
						let r = if form(Part::Export) == Form::Icon { icon_btn(ui, RichText::new(i::DOWNLOAD), "Export", "Export the list: CSV, summary CSV or Excel", false) } else { named(ui.button(export_text.as_str()), "Export").on_hover_text("Export the list: CSV, summary CSV or Excel") };
						egui::Popup::menu(&r).width(220.0).show(|ui| {
							crate::theme::menu_rows(ui);
							if let Some(a) = export_rows(ui) {
								action = Some(a);
							}
						});
					}
					Form::Menu => {}
				}
				let r = if form(Part::SelectAll) == Form::Full { named(ui.button(select_text.as_str()), &format!("Select all ({shown})")).on_hover_text(&select_tip) } else { icon_btn(ui, RichText::new(i::SQUARE_DASHED), &format!("Select all ({shown})"), &select_tip, false) };
				if r.clicked() {
					select_all = true;
				}
			});
		});
		(action, select_all)
	}

	/// All pages / This page, and To review. True when one was picked.
	fn scope_rows(&mut self, ui: &mut egui::Ui, review: &str) -> bool {
		let a = ui.selectable_value(&mut self.scope, Scope::All, "All pages").clicked();
		let b = ui.selectable_value(&mut self.scope, Scope::ThisPage, "This page").clicked();
		let c = ui.toggle_value(&mut self.only_pending, review).clicked();
		a || b || c
	}

	/// Every space, nested ones indented. True when one was picked.
	fn space_rows(&mut self, ui: &mut egui::Ui, spaces: &[(String, String, usize)]) -> bool {
		let mut picked = ui.selectable_value(&mut self.space, None, "All spaces").clicked();
		for (id, name, depth) in spaces {
			picked |= ui.selectable_value(&mut self.space, Some(id.clone()), format!("{}{name}", "   ".repeat(*depth))).clicked();
		}
		picked
	}
}

/// The three exports, as menu rows.
fn export_rows(ui: &mut egui::Ui) -> Option<ListAction> {
	let mut action = None;
	if ui.button(format!("{}  Summary CSV", i::SIGMA)).clicked() {
		action = Some(ListAction::ExportSummary);
	}
	if ui.button(format!("{}  Export CSV", i::FILE_SPREADSHEET)).clicked() {
		action = Some(ListAction::ExportCsv);
	}
	if ui.button(format!("{}  Excel", i::FILE_SPREADSHEET)).on_hover_text("The list and the quantity summary as an Excel workbook").clicked() {
		action = Some(ListAction::ExportXlsx);
	}
	action
}

/// A part of the toolbar that gives up room when the panel is narrow.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Part {
	Title,
	Selection,
	Filter,
	Scope,
	Space,
	SelectAll,
	Export,
}

const PARTS: usize = 7;

/// How a part shows: in full, shorter (a narrower filter, the scope as a
/// dropdown, the count without "Markups"), as an icon, or only under "⋯".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Form {
	Full,
	Short,
	Icon,
	Menu,
}

/// The order parts give up room, first to last: labels go, the filter shrinks
/// to an icon, the space and scope fold into dropdowns, then under "⋯". The
/// selection's buttons and the title are the last to shrink.
const STEPS: [(Part, Form); 11] = [
	(Part::SelectAll, Form::Icon),
	(Part::Export, Form::Icon),
	(Part::Filter, Form::Short),
	(Part::Filter, Form::Icon),
	(Part::Space, Form::Menu),
	(Part::Scope, Form::Short),
	(Part::Export, Form::Menu),
	(Part::Filter, Form::Menu),
	(Part::Scope, Form::Menu),
	(Part::Selection, Form::Icon),
	(Part::Title, Form::Short),
];

/// Gap between parts, an icon button's width, and the filter field's widths.
const GAP: f32 = 6.0;
const ICON: f32 = 28.0;
const FILTER_FULL: f32 = 220.0;
const FILTER_MIN: f32 = 120.0;

/// Width of a row: the parts in their forms, Columns, and "⋯" when anything is under it.
fn row_width(forms: &[Form; PARTS], present: &[bool; PARTS], widths: &[[f32; 4]; PARTS]) -> f32 {
	let mut w = ICON;
	let mut more = false;
	for k in 0..PARTS {
		if !present[k] {
			continue;
		}
		if forms[k] == Form::Menu {
			more = true;
		} else {
			w += widths[k][forms[k] as usize] + GAP;
		}
	}
	if more {
		w += ICON + GAP;
	}
	w
}

/// Each part's form for a row `width` wide, and the width that row takes.
fn fit(width: f32, present: &[bool; PARTS], widths: &[[f32; 4]; PARTS]) -> ([Form; PARTS], f32) {
	// A little slack for rounding.
	let room = width - 4.0;
	let mut forms = [Form::Full; PARTS];
	let mut taken = 0;
	for (part, form) in STEPS {
		if row_width(&forms, present, widths) <= room {
			break;
		}
		forms[part as usize] = form;
		taken += 1;
	}
	// Room left over goes back to what shrank earlier, if it fits now (a label
	// can come back once the filter is an icon). What went under "⋯" stays there,
	// so the scope is still the last to go.
	for k in (0..taken).rev() {
		let (part, form) = STEPS[k];
		if forms[part as usize] != form || form == Form::Menu {
			continue;
		}
		let mut wider = forms;
		wider[part as usize] = STEPS[..k].iter().rev().find(|s| s.0 == part).map_or(Form::Full, |s| s.1);
		if row_width(&wider, present, widths) <= room {
			forms = wider;
		}
	}
	(forms, row_width(&forms, present, widths))
}

fn text_width(ui: &egui::Ui, text: RichText) -> f32 {
	egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Button).size().x
}

/// `s`, cut to `max` chars with "…".
fn short(s: &str, max: usize) -> String {
	if s.chars().count() <= max { s.to_string() } else { format!("{}…", s.chars().take(max - 1).collect::<String>()) }
}

/// `r` named `name` for screen readers and tests (instead of its icon and text).
fn named(r: egui::Response, name: &str) -> egui::Response {
	r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, r.enabled(), name));
	r
}

/// A framed button showing just `icon`, `ICON` wide; `on` shows it pressed.
fn icon_btn(ui: &mut egui::Ui, icon: RichText, name: &str, tip: &str, on: bool) -> egui::Response {
	let r = ui.scope(|ui| {
		ui.spacing_mut().button_padding.x = 4.0;
		ui.add(egui::Button::new(icon).selected(on).min_size(egui::vec2(ICON, 0.0)))
	});
	named(r.inner, name).on_hover_text(tip)
}

pub fn item_bounds(doc: &OpenDoc, item: &ItemRef) -> Option<(f64, f64, f64, f64)> {
	let d = doc.doc.lock();
	let pad = |b: (f64, f64, f64, f64)| (b.0 - 0.02, b.1 - 0.02, b.2 + 0.04, b.3 + 0.04);
	match item {
		ItemRef::Mark(id) => d.data.marks.iter().find(|m| &m.id == id).map(|m| pad((m.x, m.y, m.w, m.h))),
		ItemRef::Measurement(id) => d.data.measurements.iter().find(|m| &m.id == id).and_then(|m| takeoff_core::geometry::bounds(&m.points)).map(pad),
		ItemRef::Annotation(id) => d.data.annotations.iter().find(|a| &a.id == id).and_then(|a| takeoff_core::geometry::bounds(&a.points)).map(pad),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Rough widths of the real parts: title, three selection buttons, filter, scope, space, Select all, Export.
	fn widths() -> [[f32; 4]; PARTS] {
		[[75.0, 10.0, 0.0, 0.0], [330.0, 330.0, 170.0, 0.0], [FILTER_FULL, FILTER_MIN, ICON, 0.0], [260.0, 100.0, 100.0, 0.0], [100.0, 100.0, 100.0, 0.0], [130.0, 130.0, ICON, ICON], [80.0, 80.0, ICON, 0.0]]
	}

	#[test]
	fn a_wide_row_shows_everything_in_full() {
		let (forms, used) = fit(2000.0, &[true; PARTS], &widths());
		assert_eq!(forms, [Form::Full; PARTS]);
		assert!(used < 2000.0);
	}

	#[test]
	fn a_narrowing_row_shrinks_in_order_and_always_fits() {
		for selecting in [false, true] {
			let mut present = [true; PARTS];
			present[Part::Selection as usize] = selecting;
			let mut last = [Form::Full; PARTS];
			let mut w = 1400.0;
			while w >= if selecting { 300.0 } else { 250.0 } {
				let (forms, used) = fit(w, &present, &widths());
				assert!(used <= w - 4.0, "{w} {selecting}: {used} fits");
				// Select all never leaves the row; the selection's buttons stay too.
				assert_ne!(forms[Part::SelectAll as usize], Form::Menu);
				assert_ne!(forms[Part::Selection as usize], Form::Menu);
				// The scope is the last to fold.
				if forms[Part::Scope as usize] == Form::Menu {
					assert_eq!(forms[Part::Filter as usize], Form::Menu, "{w}: the filter folds before the scope");
				}
				last = forms;
				w -= 10.0;
			}
			assert_eq!(last[Part::Scope as usize], Form::Menu, "{selecting}: narrow enough, the scope goes under ⋯");
		}
	}

	#[test]
	fn rows_selected_take_the_room_of_the_filters() {
		let mut present = [true; PARTS];
		present[Part::Selection as usize] = false;
		let (none, _) = fit(900.0, &present, &widths());
		present[Part::Selection as usize] = true;
		let (sel, _) = fit(900.0, &present, &widths());
				assert_eq!(sel[Part::Selection as usize], Form::Full, "the selection's buttons keep their labels");
		assert!(sel[Part::Filter as usize] as u8 > none[Part::Filter as usize] as u8, "the filter folds to make room: {none:?} {sel:?}");
	}
}
