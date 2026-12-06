//! The agent's tool calls in the chat: one compact row per call (tool icon,
//! what it did in words, live dots while it runs, ✓ or ✕, time on the right),
//! a run of calls folded into one "Ran 5 steps" line, and the arguments and
//! result behind each row's chevron.

use std::hash::Hash;

use serde_json::Value;

use super::*;

/// Where a step looked: a page (and part of it) of a drawing (None: the chat's own).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Place {
	pub drawing: Option<PathBuf>,
	pub page: u32,
	pub region: (f64, f64, f64, f64),
}

/// One tool call, from the saved transcript or the running turn.
pub(super) struct StepRow {
	pub id: String,
	pub name: String,
	pub args: Value,
	/// The whole result text (a running step has none yet).
	pub result: String,
	/// None while it runs.
	pub ok: Option<bool>,
	pub took: Option<Duration>,
	/// When a running step started.
	pub since: Option<Instant>,
	pub thumb: Option<TextureHandle>,
	pub place: Option<Place>,
	/// Stop was pressed while it ran.
	pub stopped: bool,
}

/// A saved result that says the estimator stopped the step.
pub(super) fn says_stopped(result: &str) -> bool {
	let r = result.trim_start();
	r.starts_with("Stopped by the user") || r.starts_with("Not run: stopped") || r.starts_with("Cancelled by the user")
}

/// What rows need from around them.
pub(super) struct StepsCx<'a> {
	pub p: &'a Palette,
	/// A page's sheet number, if it has one.
	pub sheet: &'a dyn Fn(u32) -> Option<String>,
	/// Set when a thumbnail or "Show on the canvas" is clicked.
	pub jump: &'a mut Option<Place>,
}

const ROW_H: f32 = 26.0;
const INDENT: f32 = 26.0;

/// A run of consecutive steps. Two or more fold into one "Ran N steps" line
/// (closed by default). While the turn runs (`live`), the steps still going
/// stay outside the fold so the current one is always in sight.
pub(super) fn step_group(ui: &mut egui::Ui, cx: &mut StepsCx, salt: impl Hash + std::fmt::Debug, steps: &[StepRow], live: bool) {
	if steps.is_empty() {
		return;
	}
	ui.add_space(2.0);
	let (folded, open_rows): (Vec<&StepRow>, Vec<&StepRow>) = if live { steps.iter().partition(|s| s.ok.is_some() || s.stopped) } else { (steps.iter().collect(), vec![]) };
	if folded.len() >= 2 {
		let id = ui.make_persistent_id(("tool-group", salt));
		let mut open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
		if group_header(ui, cx.p, &folded, open).clicked() {
			open = !open;
			ui.data_mut(|d| d.insert_temp(id, open));
		}
		if open {
			// The group's rows hang off a thin guide line under its chevron.
			let top = ui.cursor().top();
			egui::Frame::new().inner_margin(egui::Margin { left: 14, ..Default::default() }).show(ui, |ui| {
				for s in &folded {
					step(ui, cx, s);
				}
			});
			let x = ui.min_rect().left() + 12.0;
			ui.painter().line_segment([egui::pos2(x, top), egui::pos2(x, ui.cursor().top() - 2.0)], egui::Stroke::new(1.0, cx.p.border));
		}
	} else {
		for s in &folded {
			step(ui, cx, s);
		}
	}
	for s in &open_rows {
		step(ui, cx, s);
	}
	ui.add_space(6.0);
}

/// "› ✦ Ran 5 steps · 1 failed   [icons]    12.4s"
fn group_header(ui: &mut egui::Ui, p: &Palette, steps: &[&StepRow], open: bool) -> egui::Response {
	let n = steps.len();
	let failed = steps.iter().filter(|s| s.ok == Some(false) && !s.stopped).count();
	let total: Option<Duration> = steps.iter().map(|s| s.took).sum();
	let label = format!("Ran {n} steps{}", if failed > 0 { format!(", {failed} failed") } else { String::new() });
	let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_H), egui::Sense::click());
	r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::CollapsingHeader, true, &label));
	if !ui.is_rect_visible(rect) {
		return r;
	}
	let painter = ui.painter_at(rect);
	if r.hovered() {
		painter.rect_filled(rect, 5.0, p.hover);
		ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
	}
	let y = rect.center().y;
	let chevron = if open { i::CHEVRON_DOWN } else { i::CHEVRON_RIGHT };
	painter.text(egui::pos2(rect.left() + 12.0, y), egui::Align2::CENTER_CENTER, chevron, theme::icon_font(12.0), if r.hovered() { p.text } else { p.text2 });
	let mut x = rect.left() + 26.0;
	let g = painter.layout_no_wrap(format!("Ran {n} steps"), theme::medium(12.5), p.text2);
	painter.galley(egui::pos2(x, y - g.size().y / 2.0), g.clone(), p.text2);
	x += g.size().x;
	if failed > 0 {
		let g = painter.layout_no_wrap(format!("  ·  {failed} failed"), egui::FontId::proportional(12.0), p.danger.gamma_multiply(0.9));
		painter.galley(egui::pos2(x, y - g.size().y / 2.0), g.clone(), p.danger);
		x += g.size().x;
	}
	// The tools it used, as a row of small icons.
	let mut right = rect.right() - 8.0;
	if let Some(t) = total.filter(|t| *t >= Duration::from_millis(50)) {
		let g = painter.layout_no_wrap(duration(t), egui::FontId::proportional(11.0), p.muted);
		right -= g.size().x;
		painter.galley(egui::pos2(right, y - g.size().y / 2.0), g, p.muted);
		right -= 10.0;
	}
	x += 10.0;
	let mut seen: Vec<&str> = Vec::new();
	for s in steps {
		let icon = tool_icon(&s.name);
		if seen.contains(&icon) {
			continue;
		}
		seen.push(icon);
		if x + 14.0 > right {
			break;
		}
		painter.text(egui::pos2(x + 6.0, y), egui::Align2::CENTER_CENTER, icon, theme::icon_font(11.0), p.muted);
		x += 16.0;
	}
	r
}

/// One step: the row, its thumbnail, and its details when opened.
fn step(ui: &mut egui::Ui, cx: &mut StepsCx, s: &StepRow) {
	let p = cx.p;
	let id = ui.make_persistent_id(("tool-step", &s.id));
	let mut open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
	let stopped = s.stopped;
	let failed = s.ok == Some(false) && !stopped;
	// A stopped step reads as what it was doing, then "Stopped".
	let phrase = if stopped { phrase_as(s, None, cx.sheet) } else { phrase(s, cx.sheet) };
	let reason = if failed {
		Some(reason(&s.result))
	} else if stopped {
		Some("Anything it had already added stays".to_string())
	} else {
		None
	};
	let h = if reason.is_some() { ROW_H + 16.0 } else { ROW_H };
	let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), h), egui::Sense::click());
	r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &phrase));
	if r.clicked() {
		open = !open;
		ui.data_mut(|d| d.insert_temp(id, open));
	}
	if ui.is_rect_visible(rect) {
		let painter = ui.painter_at(rect);
		if failed {
			painter.rect_filled(rect, 5.0, p.danger.gamma_multiply(if r.hovered() { 0.14 } else { 0.08 }));
		} else if r.hovered() || open {
			painter.rect_filled(rect, 5.0, p.hover);
		}
		if r.hovered() {
			ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
		}
		let y = rect.top() + ROW_H / 2.0;
		let running = s.ok.is_none() && !stopped;
		painter.text(
			egui::pos2(rect.left() + 12.0, y),
			egui::Align2::CENTER_CENTER,
			tool_icon(&s.name),
			theme::icon_font(13.0),
			if stopped {
				p.muted
			} else if running {
				p.accent
			} else if failed {
				p.danger
			} else {
				p.text2
			},
		);
		// Right to left: chevron, ✓/✕, time.
		let mut right = rect.right() - 6.0;
		painter.text(
			egui::pos2(right - 6.0, y),
			egui::Align2::CENTER_CENTER,
			if open { i::CHEVRON_DOWN } else { i::CHEVRON_RIGHT },
			theme::icon_font(11.0),
			if r.hovered() || open { p.text2 } else { p.muted },
		);
		right -= 18.0;
		match s.ok {
			_ if stopped => {
				let g = painter.layout_no_wrap("Stopped".into(), theme::medium(11.0), p.muted);
				right -= g.size().x;
				painter.galley(egui::pos2(right, y - g.size().y / 2.0), g, p.muted);
				right -= 8.0;
			}
			Some(true) => {
				painter.text(egui::pos2(right - 6.0, y), egui::Align2::CENTER_CENTER, i::CHECK, theme::icon_font(12.0), p.success);
				right -= 18.0;
			}
			Some(false) => {
				painter.text(egui::pos2(right - 6.0, y), egui::Align2::CENTER_CENTER, i::X, theme::icon_font(12.0), p.danger);
				right -= 18.0;
			}
			None => {}
		}
		let time = s.took.or_else(|| s.since.map(|t| t.elapsed()));
		if let Some(t) = time.filter(|t| *t >= if running { Duration::from_millis(500) } else { Duration::from_millis(50) }) {
			let g = painter.layout_no_wrap(duration(t), egui::FontId::proportional(11.0), p.muted);
			right -= g.size().x;
			painter.galley(egui::pos2(right, y - g.size().y / 2.0), g, p.muted);
			right -= 8.0;
		}
		let x = rect.left() + INDENT;
		let dots_w = if running { 24.0 } else { 0.0 };
		let color = if stopped {
			p.muted
		} else if failed || running {
			p.text
		} else {
			p.text2
		};
		let g = painter.layout_job(one_line(&phrase, theme::medium(12.5), color, (right - x - dots_w).max(20.0)));
		painter.galley(egui::pos2(x, y - g.size().y / 2.0), g.clone(), color);
		if running {
			let at = egui::Rect::from_min_size(egui::pos2(x + g.size().x + 6.0, y - 8.0), egui::vec2(20.0, 16.0));
			ui.put(at, |ui: &mut egui::Ui| widgets::loading_dots(ui, 4.0));
		}
		if let Some(why) = &reason {
			let c = if stopped { p.muted } else { p.danger.gamma_multiply(0.85) };
			let g = painter.layout_job(one_line(why, egui::FontId::proportional(11.5), c, rect.right() - 12.0 - x));
			painter.galley(egui::pos2(x, rect.top() + ROW_H - 3.0), g, c);
		}
	}
	if !open && failed {
		r.on_hover_text("Click for the full message");
	}
	if let Some(t) = &s.thumb {
		thumbnail(ui, cx, t, s.place.as_ref());
	}
	if open {
		details(ui, cx, s, id);
	}
}

/// A small render a step looked at; click it to go there on the canvas.
fn thumbnail(ui: &mut egui::Ui, cx: &mut StepsCx, t: &TextureHandle, place: Option<&Place>) {
	let size = t.size_vec2();
	let h = 64.0_f32.min(size.y);
	let w = (size.x * h / size.y.max(1.0)).min(ui.available_width() - INDENT - 8.0).max(16.0);
	ui.horizontal(|ui| {
		ui.add_space(INDENT);
		let sense = if place.is_some() { egui::Sense::click() } else { egui::Sense::hover() };
		let r = ui.add(egui::Image::new((t.id(), egui::vec2(w, h))).corner_radius(4).sense(sense));
		let hot = r.hovered() && place.is_some();
		ui.painter().rect_stroke(r.rect, 4.0, egui::Stroke::new(1.0, if hot { cx.p.accent } else { cx.p.border }), egui::StrokeKind::Outside);
		if let Some(pl) = place {
			if hot {
				ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
			}
			let tip = format!("Show {} on the canvas", where_label(pl, cx.sheet));
			r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &tip));
			if r.on_hover_text(tip).clicked() {
				*cx.jump = Some(pl.clone());
			}
		}
	});
	ui.add_space(2.0);
}

/// The arguments and result in a monospace block; long results clip with "Show more".
fn details(ui: &mut egui::Ui, cx: &mut StepsCx, s: &StepRow, id: egui::Id) {
	let p = cx.p;
	let mono = |t: &str, c: Color32| RichText::new(t).monospace().size(11.0).color(c);
	egui::Frame::new()
		.outer_margin(egui::Margin { left: INDENT as i8 - 4, right: 2, top: 2, bottom: 6 })
		.inner_margin(egui::Margin::symmetric(10, 8))
		.fill(if p.dark { p.app_bg } else { p.card })
		.stroke(egui::Stroke::new(1.0, p.border))
		.corner_radius(6)
		.show(ui, |ui| {
			ui.set_width(ui.available_width());
			ui.spacing_mut().item_spacing.y = 3.0;
			let fields: Vec<(String, String)> = match &s.args {
				Value::Object(m) => m.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), arg_value(v))).collect(),
				Value::Null => vec![],
				v => vec![(String::new(), arg_value(v))],
			};
			if !fields.is_empty() {
				small_heading(ui, p, "Input");
				let w = fields.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
				for (k, v) in &fields {
					let mut job = egui::text::LayoutJob::default();
					let style = ui.style().clone();
					mono(&format!("{k:<w$}  "), p.muted).append_to(&mut job, &style, egui::FontSelection::Default, egui::Align::LEFT);
					mono(v, p.text).append_to(&mut job, &style, egui::FontSelection::Default, egui::Align::LEFT);
					ui.add(egui::Label::new(job).wrap());
				}
				ui.add_space(4.0);
			}
			let more_id = id.with("more");
			let mut more = ui.data(|d| d.get_temp::<bool>(more_id)).unwrap_or(false);
			ui.horizontal(|ui| {
				small_heading(
					ui,
					p,
					if s.stopped {
						"Stopped"
					} else if s.ok.is_none() {
						"Running…"
					} else if s.ok == Some(false) {
						"Error"
					} else {
						"Result"
					},
				);
				if !s.result.is_empty() {
					ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
						let c = ui.add(egui::Button::new(RichText::new(i::COPY).font(theme::icon_font(11.0)).color(p.muted)).frame(false)).on_hover_text("Copy the result");
						if c.clicked() {
							ui.ctx().copy_text(s.result.clone());
						}
					});
				}
			});
			let text = s.result.trim();
			if text.is_empty() {
				ui.label(mono(
					if s.stopped {
						"Stopped by the user; anything it had already added stays."
					} else if s.ok.is_none() {
						"…"
					} else {
						"(no text)"
					},
					p.muted,
				));
			} else {
				let (shown, clipped) = if more { (text.to_string(), true) } else { clip(text, 8, 600) };
				let clipped = clipped || more;
				ui.add(egui::Label::new(mono(&shown, if s.ok == Some(false) && !s.stopped { p.danger } else { p.text2 })).wrap());
				if clipped {
					let lines = text.lines().count();
					let label = if more { "Show less".to_string() } else { format!("Show more ({lines} lines)") };
					if ui.add(egui::Button::new(RichText::new(label).size(11.5).color(p.accent)).frame(false)).clicked() {
						more = !more;
						ui.data_mut(|d| d.insert_temp(more_id, more));
					}
				}
			}
			if let Some(pl) = &s.place {
				ui.add_space(2.0);
				let b = ui.add(egui::Button::new(RichText::new(format!("{}  Show {} on the canvas", i::CROSSHAIR, where_label(pl, cx.sheet))).size(11.5).color(p.accent)).frame(false));
				if b.clicked() {
					*cx.jump = Some(pl.clone());
				}
			}
		});
}

fn small_heading(ui: &mut egui::Ui, p: &Palette, t: &str) {
	ui.label(RichText::new(t.to_uppercase()).font(theme::semibold(10.0)).color(p.muted).extra_letter_spacing(0.6));
}

/// One line of text, cut with "…" at `w`.
fn one_line(text: &str, font: egui::FontId, color: Color32, w: f32) -> egui::text::LayoutJob {
	let mut job = egui::text::LayoutJob::simple_singleline(text.replace('\n', " "), font, color);
	job.wrap = egui::text::TextWrapping { max_width: w, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
	job
}

/// At most `lines` lines and `chars` characters; true when something was cut.
fn clip(text: &str, lines: usize, chars: usize) -> (String, bool) {
	let mut out = String::new();
	for (k, l) in text.lines().enumerate() {
		if k >= lines || out.chars().count() + l.chars().count() > chars {
			if out.is_empty() {
				out = l.chars().take(chars).collect();
			}
			return (format!("{}…", out.trim_end()), true);
		}
		if k > 0 {
			out.push('\n');
		}
		out.push_str(l);
	}
	(out, false)
}

/// "0.4s", "12s", "1m 05s".
pub(super) fn duration(d: Duration) -> String {
	let s = d.as_secs_f32();
	if s < 10.0 {
		format!("{s:.1}s")
	} else if s < 60.0 {
		format!("{s:.0}s")
	} else {
		format!("{}m {:02}s", s as u32 / 60, s as u32 % 60)
	}
}

/// An argument as one readable value: a region as x/y/w/h, short lists inline.
fn arg_value(v: &Value) -> String {
	let num = |v: &Value| v.as_f64().map(|f| if f.fract() == 0.0 { format!("{f:.0}") } else { format!("{f:.3}").trim_end_matches('0').to_string() });
	match v {
		Value::String(s) => short(s, 240),
		Value::Object(m) if ["x", "y", "w", "h"].iter().all(|k| m.get(*k).is_some_and(Value::is_number)) => {
			["x", "y", "w", "h"].iter().map(|k| format!("{k} {}", num(&m[*k]).unwrap_or_default())).collect::<Vec<_>>().join("  ")
		}
		Value::Array(a) if a.iter().all(Value::is_number) => format!("[{}]", a.iter().filter_map(num).collect::<Vec<_>>().join(", ")),
		Value::Array(a) if a.len() > 3 => {
			format!("{} entries: {}", a.len(), short(&v.to_string(), 160))
		}
		Value::Number(_) => num(v).unwrap_or_default(),
		_ => short(&v.to_string(), 240),
	}
}

/// The failure's first line, without the "Error:" every tool puts in front.
fn reason(result: &str) -> String {
	let l = result.trim().lines().next().unwrap_or("").trim();
	let l = l.strip_prefix("Error:").unwrap_or(l).trim();
	if l.is_empty() {
		"It stopped without saying why.".into()
	} else {
		l.to_string()
	}
}

/// The tool's own name: Claude Code serves ours as `mcp__server__view`.
fn base_name(name: &str) -> &str {
	name.rsplit("__").next().unwrap_or(name)
}

pub(super) fn tool_icon(name: &str) -> &'static str {
	match base_name(name) {
		"view" | "contact_sheet" | "set_viewport" => i::EYE,
		"calibrate" | "set_scale" | "set_scale_preset" | "check_scale" => i::RULER,
		"detect" | "find_items_at" => i::SCAN,
		"trace" | "follow_line" => i::SPLINE,
		"read_text" | "search_text" => i::TYPE,
		"get_drawing" | "switch_drawing" => i::FILE_TEXT,
		"document_map" | "map_sheets" | "map_add" | "map_remove" => i::WAYPOINTS,
		"read_items" => i::LIST,
		"add_marks" => i::HASH,
		"add_measurements" => i::RULER,
		"fill_area" => i::PAINT_BUCKET,
		"update_items" | "update_category" => i::PENCIL,
		"delete_items" => i::TRASH_2,
		"create_category" => i::PLUS,
		"summary" => i::SIGMA,
		"set_estimate" => i::DOLLAR_SIGN,
		"add_annotation" => i::MESSAGE_SQUARE_TEXT,
		"set_hidden_layers" => i::LAYERS,
		"add_overlay" | "update_overlays" => i::LAYERS,
		"read_file" | "read_spreadsheet" | "Read" => i::FILE,
		"import_prices" | "find_prices" | "apply_prices" => i::TAG,
		"delegate" | "Task" | "Agent" => i::BOT,
		"bash" | "Bash" => i::KEYBOARD,
		"Grep" | "Glob" | "WebSearch" => i::SEARCH,
		_ => i::WAND_SPARKLES,
	}
}

/// "A-101", else "page 3".
fn page_words(page: u32, sheet: &dyn Fn(u32) -> Option<String>) -> String {
	sheet(page).unwrap_or_else(|| format!("page {page}"))
}

/// "sheet A-101", else "page 3".
fn sheet_words(page: u32, sheet: &dyn Fn(u32) -> Option<String>) -> String {
	sheet(page).map(|s| format!("sheet {s}")).unwrap_or_else(|| format!("page {page}"))
}

fn where_label(pl: &Place, sheet: &dyn Fn(u32) -> Option<String>) -> String {
	let whole = pl.region.2 * pl.region.3 >= 0.9;
	let file = pl.drawing.as_ref().and_then(|d| d.file_stem()).map(|f| format!("{} ", f.to_string_lossy())).unwrap_or_default();
	let page = if pl.drawing.is_some() { format!("page {}", pl.page) } else { page_words(pl.page, sheet) };
	if whole {
		format!("{file}{page}")
	} else {
		format!("this area of {file}{page}")
	}
}

/// "doors" for 12, "door" for 1; a name's capital goes unless it is an acronym.
fn things(n: usize, what: &str) -> String {
	let w = what.trim();
	let mut chars = w.chars();
	let lower = match (chars.next(), chars.next()) {
		(Some(a), Some(b)) if a.is_uppercase() && b.is_lowercase() => {
			format!("{}{}", a.to_lowercase(), &w[a.len_utf8()..])
		}
		_ => w.to_string(),
	};
	if n == 1 {
		lower.strip_suffix('s').filter(|s| !s.ends_with('s')).map(str::to_string).unwrap_or(lower)
	} else if lower.ends_with('s') {
		lower
	} else {
		format!("{lower}s")
	}
}

/// The first number in `text` right after `marker`.
fn number_after(text: &str, marker: &str) -> Option<usize> {
	let at = text.find(marker)? + marker.len();
	text[at..].trim_start().split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
	args.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty())
}

/// What the step does or did, in words: "Calibrating page 1", "Found 12
/// doors on A-101", "Couldn't trace exterior wall on A-101".
pub(super) fn phrase(s: &StepRow, sheet: &dyn Fn(u32) -> Option<String>) -> String {
	phrase_as(s, s.ok, sheet)
}

/// [`phrase`] as if the step were in state `ok` (None: under way).
fn phrase_as(s: &StepRow, ok: Option<bool>, sheet: &dyn Fn(u32) -> Option<String>) -> String {
	let a = &s.args;
	let page = a.get("page").and_then(Value::as_u64).map(|p| p as u32).or(s.place.as_ref().map(|p| p.page));
	let on = |pre: &str| page.map(|p| format!(" {pre} {}", page_words(p, sheet))).unwrap_or_default();
	let count = |key: &str| a.get(key).and_then(Value::as_array).map(Vec::len);
	let r = &s.result;
	let partial = a.get("region").and_then(|r| Some(r.get("w")?.as_f64()? * r.get("h")?.as_f64()?)).is_some_and(|f| f < 0.9) || a.get("zoom_view").is_some();
	// (running, done, what failed to happen)
	let (ing, ed, inf): (String, String, String) = match base_name(&s.name) {
		"calibrate" => {
			let pg = page.map(|p| page_words(p, sheet)).unwrap_or_else(|| "this page".into());
			(format!("Calibrating {pg}"), format!("Calibrated {pg}"), format!("calibrate {pg}"))
		}
		"set_scale" | "set_scale_preset" => {
			let pg = page.map(|p| page_words(p, sheet)).unwrap_or_else(|| "this page".into());
			let preset = str_arg(a, "preset").map(|p| format!(" to {p}")).unwrap_or_default();
			(format!("Setting the scale of {pg}{preset}"), format!("Set the scale of {pg}{preset}"), format!("set the scale of {pg}"))
		}
		"check_scale" => ("Checking the scale".into(), "Checked the scale".into(), "check the scale".into()),
		"view" => {
			let pg = page.map(|p| sheet_words(p, sheet)).unwrap_or_else(|| "the drawing".into());
			if partial {
				(format!("Zooming in on {pg}"), format!("Zoomed in on {pg}"), format!("zoom in on {pg}"))
			} else {
				(format!("Looking at {pg}"), format!("Looked at {pg}"), format!("look at {pg}"))
			}
		}
		"contact_sheet" => {
			let n = count("pages").map(|n| format!("{n} pages")).unwrap_or_else(|| "the set".into());
			(format!("Skimming {n}"), format!("Skimmed {n}"), format!("skim {n}"))
		}
		"detect" => {
			let mut names: Vec<String> =
				a.get("targets").and_then(Value::as_array).map(|t| t.iter().filter_map(|t| t.get("category").and_then(Value::as_str).map(str::to_string)).collect()).unwrap_or_default();
			if let Some(c) = str_arg(a, "category") {
				names.insert(0, c.to_string());
			}
			let what = match names.len() {
				0 => "symbols".to_string(),
				1 => things(2, &names[0]),
				2 => format!("{} and {}", things(2, &names[0]), things(2, &names[1])),
				n => format!("{} and {} more", things(2, &names[0]), n - 1),
			};
			let found = number_after(r, "→").map(|n| {
				if names.len() == 1 {
					format!("Found {} {}{}", if n == 0 { "no".to_string() } else { n.to_string() }, things(n, &names[0]), on("on"))
				} else {
					format!("Found {n} {what}{}", on("on"))
				}
			});
			(format!("Looking for {what}{}", on("on")), found.unwrap_or_else(|| format!("Looked for {what}{}", on("on"))), format!("find {what}{}", on("on")))
		}
		"trace" => {
			let what = str_arg(a, "target").unwrap_or(if str_arg(a, "kind") == Some("area") { "areas" } else { "runs" }).to_string();
			let shapes = number_after(r, "Traced").map(|n| format!(" ({n} {})", if n == 1 { "shape" } else { "shapes" })).unwrap_or_default();
			(format!("Tracing {what}{}", on("on")), format!("Traced {what}{}{shapes}", on("on")), format!("trace {what}{}", on("on")))
		}
		"follow_line" => ("Following a line".into(), "Followed a line".into(), "follow the line".into()),
		"read_text" => {
			let what = if partial { "part of " } else { "" };
			let pg = page.map(|p| page_words(p, sheet)).unwrap_or_else(|| "the page".into());
			(format!("Reading the text on {what}{pg}"), format!("Read the text on {what}{pg}"), format!("read the text on {pg}"))
		}
		"search_text" => {
			let q = str_arg(a, "query").or(str_arg(a, "text")).map(|q| format!(" for “{}”", short(q, 40))).unwrap_or_default();
			(format!("Searching the text{q}"), format!("Searched the text{q}"), format!("search the text{q}"))
		}
		"get_drawing" => ("Reading the drawing's overview".into(), "Read the drawing's overview".into(), "read the drawing".into()),
		"switch_drawing" => {
			let d = str_arg(a, "drawing").or(str_arg(a, "name")).unwrap_or("another drawing");
			(format!("Switching to {d}"), format!("Switched to {d}"), format!("switch to {d}"))
		}
		"document_map" => {
			let what = page.map(|p| format!("the map of {}", page_words(p, sheet))).unwrap_or_else(|| "the set's map".into());
			(format!("Reading {what}"), format!("Read {what}"), format!("read {what}"))
		}
		"map_sheets" => ("Updating the sheet index".into(), "Updated the sheet index".into(), "update the sheet index".into()),
		"map_add" => ("Adding to the set's map".into(), "Added to the set's map".into(), "add to the map".into()),
		"map_remove" => ("Removing from the set's map".into(), "Removed from the set's map".into(), "remove from the map".into()),
		"read_items" => ("Listing the takeoff items".into(), "Listed the takeoff items".into(), "list the items".into()),
		"find_items_at" => ("Checking what is marked there".into(), "Checked what is marked there".into(), "check what is there".into()),
		"add_marks" => {
			let n = count("marks").or(count("points")).or(count("items"));
			let what = n.map(|n| format!("{n} {}", if n == 1 { "count" } else { "counts" })).unwrap_or_else(|| "counts".into());
			(format!("Adding {what}"), format!("Added {what}"), format!("add {what}"))
		}
		"add_measurements" => {
			let n = number_after(r, "Added").or(count("measurements"));
			let what = n.map(|n| format!("{n} {}", if n == 1 { "measurement" } else { "measurements" })).unwrap_or_else(|| "measurements".into());
			(format!("Adding {what}"), format!("Added {what}"), format!("add {what}"))
		}
		"fill_area" => ("Filling an area".into(), "Filled an area".into(), "fill the area".into()),
		"update_items" => {
			let what = count("items").or(count("updates")).map(|n| format!("{n} {}", if n == 1 { "item" } else { "items" })).unwrap_or_else(|| "items".into());
			(format!("Updating {what}"), format!("Updated {what}"), format!("update {what}"))
		}
		"delete_items" => {
			let what = count("ids").map(|n| format!("{n} {}", if n == 1 { "item" } else { "items" })).unwrap_or_else(|| "items".into());
			(format!("Deleting {what}"), format!("Deleted {what}"), format!("delete {what}"))
		}
		"create_category" => {
			let n = str_arg(a, "name").unwrap_or("an item");
			(format!("Creating “{n}”"), format!("Created “{n}”"), format!("create “{n}”"))
		}
		"update_category" => {
			let n = str_arg(a, "category").unwrap_or("an item");
			(format!("Updating “{n}”"), format!("Updated “{n}”"), format!("update “{n}”"))
		}
		"summary" => ("Adding up the takeoff".into(), "Added up the takeoff".into(), "add up the takeoff".into()),
		"set_estimate" => ("Setting the markups".into(), "Set the markups".into(), "set the markups".into()),
		"add_annotation" => {
			let k = str_arg(a, "kind").unwrap_or("markup");
			(format!("Adding a {k}"), format!("Added a {k}"), format!("add a {k}"))
		}
		"set_hidden_layers" => ("Hiding layers".into(), "Changed the hidden layers".into(), "hide the layers".into()),
		"set_viewport" => {
			let pg = page.map(|p| page_words(p, sheet)).unwrap_or_else(|| "where it is working".into());
			(format!("Showing you {pg}"), format!("Showed you {pg}"), format!("show you {pg}"))
		}
		"add_overlay" => ("Adding an overlay".into(), "Added an overlay".into(), "add the overlay".into()),
		"update_overlays" => ("Updating overlays".into(), "Updated overlays".into(), "update the overlays".into()),
		"read_file" | "read_spreadsheet" | "Read" => {
			let f = str_arg(a, "path")
				.or(str_arg(a, "file_path"))
				.or(str_arg(a, "file"))
				.map(|f| std::path::Path::new(f).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| f.to_string()))
				.unwrap_or_else(|| "a file".into());
			(format!("Reading {f}"), format!("Read {f}"), format!("read {f}"))
		}
		"import_prices" => {
			let what = count("rows").map(|n| format!("{n} prices")).unwrap_or_else(|| "prices".into());
			(format!("Importing {what}"), format!("Imported {what}"), format!("import {what}"))
		}
		"find_prices" => {
			let q = str_arg(a, "query").map(|q| format!(" for “{}”", short(q, 40))).unwrap_or_default();
			(format!("Searching the price book{q}"), format!("Searched the price book{q}"), "search the price book".into())
		}
		"apply_prices" => ("Pricing items".into(), "Priced items".into(), "price the items".into()),
		"delegate" | "Task" | "Agent" => ("A helper is working on part of it".into(), "A helper finished part of it".into(), "finish the delegated part".into()),
		"bash" | "Bash" => {
			let c = str_arg(a, "command").map(|c| format!(": {}", short(c.lines().next().unwrap_or(c), 48))).unwrap_or_default();
			(format!("Running a command{c}"), format!("Ran a command{c}"), "run the command".into())
		}
		other => {
			let t = tool_title(other);
			(format!("{t}…"), t.clone(), t.to_lowercase())
		}
	};
	match ok {
		None => ing,
		Some(true) => ed,
		Some(false) => format!("Couldn't {inf}"),
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	fn row(name: &str, args: Value, ok: Option<bool>, result: &str) -> StepRow {
		StepRow { id: "c".into(), name: name.into(), args, result: result.into(), ok, took: None, since: None, thumb: None, place: None, stopped: false }
	}

	#[test]
	fn steps_read_as_what_they_did() {
		let sheet = |p: u32| (p == 1).then(|| "A-101".to_string());
		let ph = |name: &str, args: Value, ok: Option<bool>, result: &str| phrase(&row(name, args, ok, result), &sheet);
		assert_eq!(ph("calibrate", json!({"page": 2}), None, ""), "Calibrating page 2");
		assert_eq!(ph("calibrate", json!({"page": 2}), Some(true), ""), "Calibrated page 2");
		assert_eq!(ph("detect", json!({"category": "Doors", "page": 1}), Some(true), "Swept 12 tile(s) on page 1. 15 raw find(s) → 12 after dedup."), "Found 12 doors on A-101");
		assert_eq!(ph("detect", json!({"category": "Duplex outlet", "page": 1}), Some(true), "Swept 2 tile(s). 1 raw find(s) → 1 after dedup."), "Found 1 duplex outlet on A-101");
		assert_eq!(ph("detect", json!({"category": "Doors"}), None, ""), "Looking for doors");
		assert_eq!(ph("view", json!({"page": 1}), Some(true), ""), "Looked at sheet A-101");
		assert_eq!(ph("view", json!({"page": 3, "region": {"x": 0.1, "y": 0.1, "w": 0.3, "h": 0.3}}), Some(true), ""), "Zoomed in on page 3");
		assert_eq!(ph("trace", json!({"kind": "length", "target": "exterior wall", "page": 1}), Some(false), "Error: no runs"), "Couldn't trace exterior wall on A-101");
		assert_eq!(ph("mcp__takeoff__summary", json!({}), Some(true), ""), "Added up the takeoff");
		assert_eq!(ph("some_new_tool", Value::Null, None, ""), "Some new tool…");
	}

	#[test]
	fn results_clip_and_errors_read_in_one_line() {
		let long = (1..=20).map(|k| format!("line {k}")).collect::<Vec<_>>().join("\n");
		let (shown, cut) = clip(&long, 8, 600);
		assert!(cut);
		assert_eq!(shown.lines().count(), 8);
		assert_eq!(clip("short", 8, 600), ("short".to_string(), false));
		assert_eq!(reason("Error: page 1 has no scale\nmore"), "page 1 has no scale");
		assert_eq!(duration(Duration::from_millis(1234)), "1.2s");
		assert_eq!(duration(Duration::from_secs(75)), "1m 15s");
		assert_eq!(arg_value(&json!({"x": 0.05, "y": 0.1, "w": 0.5, "h": 0.5})), "x 0.05  y 0.1  w 0.5  h 0.5");
	}
}
