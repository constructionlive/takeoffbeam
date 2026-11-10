//! `read_file`: read whatever file the estimator hands over (a price list, a
//! supplier quote, a photo of one) so the model can pull prices out of it.
//! Spreadsheets come back as a lettered grid, PDFs as page text laid out in
//! columns, Word / ODF documents and plain text as numbered lines, and
//! pictures (and PDF pages with no text layer) as an image for the model to
//! read itself.

use std::io::{Cursor, Read};
use std::path::Path;

use serde::Deserialize;

use super::pricing::{read_table, resolve, DEFAULT_SHOW_ROWS};
use super::{ToolCtx, ToolOutput, ViewImage};

/// Text answers stop near this many characters; the rest is paged.
const MAX_CHARS: usize = 30_000;
const DEFAULT_LINES: usize = 400;
const MAX_LINES: usize = 2_000;
const MAX_LINE_CHARS: usize = 1_000;
/// PDF pages per answer, at most.
const MAX_PDF_PAGES: u32 = 10;
/// A page with fewer visible characters than this has no real text layer.
const MIN_PAGE_CHARS: usize = 20;
/// Long edge of a picture handed to the model.
const IMAGE_PX: u32 = 1600;

pub const SUPPORTED: &str = "spreadsheets (.xlsx .xlsm .xlsb .xls .ods .csv .tsv), PDF, Word (.docx), OpenDocument text (.odt), \
	plain text (.txt .md .json .xml .html .htm and other text files) and pictures (.png .jpg .jpeg .webp .gif .bmp .tif .tiff, .heic on macOS)";

#[derive(Deserialize)]
pub struct ReadFileArgs {
	pub path: String,
	pub sheet: Option<String>,
	pub page: Option<u32>,
	pub offset: Option<usize>,
	pub limit: Option<usize>,
}

#[derive(Debug, PartialEq)]
enum Kind {
	Sheet,
	Pdf,
	Docx,
	Odt,
	Html,
	Text,
	Image,
	Heic,
}

pub fn read_file(ctx: &mut ToolCtx, a: ReadFileArgs) -> Result<ToolOutput, String> {
	let path = resolve(ctx.workspace.as_deref(), &a.path)?;
	read_path(&path, &a)
}

pub(crate) fn read_path(path: &Path, a: &ReadFileArgs) -> Result<ToolOutput, String> {
	let kind = kind_of(path)?;
	let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
	match kind {
		Kind::Sheet => read_table(path, a.sheet.as_deref(), a.offset.unwrap_or(0), a.limit.unwrap_or(DEFAULT_SHOW_ROWS)).map(ToolOutput::text),
		Kind::Pdf => read_pdf(path, &name, a.page.unwrap_or(1)),
		Kind::Docx | Kind::Odt => {
			let lines = office_lines(path, kind == Kind::Odt)?;
			Ok(ToolOutput::text(page_lines(&format!("Document '{name}'"), &lines, a)))
		}
		Kind::Html => {
			let lines: Vec<String> = html_text(&read_text(path)?).lines().map(str::to_string).collect();
			Ok(ToolOutput::text(page_lines(&format!("Web page '{name}' (tags removed; table cells as 'a | b')"), &lines, a)))
		}
		Kind::Text => {
			let lines: Vec<String> = read_text(path)?.lines().map(str::to_string).collect();
			Ok(ToolOutput::text(page_lines(&format!("Text file '{name}'"), &lines, a)))
		}
		Kind::Image => {
			let bytes = std::fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
			image_output(&name, &bytes)
		}
		Kind::Heic => {
			let bytes = heic_to_jpeg(path)?;
			image_output(&name, &bytes)
		}
	}
}

/// What a file is: by extension, then by its first bytes; unknown files that
/// are valid text are read as text.
fn kind_of(path: &Path) -> Result<Kind, String> {
	let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
	let by_ext = match ext.as_str() {
		"xlsx" | "xlsm" | "xlsb" | "xls" | "xla" | "xlam" | "ods" | "csv" | "tsv" => Some(Kind::Sheet),
		"pdf" => Some(Kind::Pdf),
		"docx" | "docm" | "dotx" => Some(Kind::Docx),
		"odt" => Some(Kind::Odt),
		"html" | "htm" | "xhtml" => Some(Kind::Html),
		"txt" | "text" | "md" | "markdown" | "json" | "xml" | "log" | "prn" | "rtf" | "yaml" | "yml" => Some(Kind::Text),
		"png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff" => Some(Kind::Image),
		"heic" | "heif" => Some(Kind::Heic),
		_ => None,
	};
	if let Some(k) = by_ext {
		return Ok(k);
	}
	let mut head = vec![0u8; 8192];
	let n = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)).map_err(|e| format!("could not read {}: {e}", path.display()))?;
	head.truncate(n);
	if head.starts_with(b"%PDF") {
		return Ok(Kind::Pdf);
	}
	if image::guess_format(&head).is_ok() {
		return Ok(Kind::Image);
	}
	if head.starts_with(b"PK\x03\x04") {
		if let Ok(mut z) = std::fs::File::open(path).map_err(|e| e.to_string()).and_then(|f| zip::ZipArchive::new(f).map_err(|e| e.to_string())) {
			if z.by_name("word/document.xml").is_ok() {
				return Ok(Kind::Docx);
			}
			if z.by_name("xl/workbook.xml").is_ok() {
				return Ok(Kind::Sheet);
			}
		}
	}
	if head.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
		return Err(format!("{} is an old binary Office file (.doc/.xls/.ppt without a known extension). Save it as .docx or .xlsx, or give it its .xls extension. Readable: {SUPPORTED}.", path.display()));
	}
	// Unknown extension, but text (a cut-off last character is fine): read it as text.
	let utf8 = match std::str::from_utf8(&head) {
		Ok(_) => true,
		Err(e) => e.error_len().is_none(),
	};
	if utf8 && !head.contains(&0) {
		return Ok(Kind::Text);
	}
	let what = if ext.is_empty() { "this file type".to_string() } else { format!(".{ext} files") };
	Err(format!("can't read {}: {what} are not supported. Readable: {SUPPORTED}. Ask the estimator to export it as PDF, Excel or CSV.", path.display()))
}

fn read_text(path: &Path) -> Result<String, String> {
	let bytes = std::fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
	Ok(decode_text(&bytes))
}

/// UTF-8 (with or without BOM) or UTF-16 with a BOM; anything else lossy.
fn decode_text(bytes: &[u8]) -> String {
	let utf16 = |le: bool| {
		let units: Vec<u16> =
			bytes[2..].chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
		String::from_utf16_lossy(&units)
	};
	if bytes.starts_with(&[0xFF, 0xFE]) {
		return utf16(true);
	}
	if bytes.starts_with(&[0xFE, 0xFF]) {
		return utf16(false);
	}
	let s = String::from_utf8_lossy(bytes);
	s.strip_prefix('\u{feff}').unwrap_or(&s).to_string()
}

/// Numbered lines from `offset`, at most `limit` and about MAX_CHARS.
fn page_lines(title: &str, lines: &[String], a: &ReadFileArgs) -> String {
	let total = lines.len();
	let offset = a.offset.unwrap_or(0);
	let limit = a.limit.unwrap_or(DEFAULT_LINES).clamp(1, MAX_LINES);
	let mut out = format!("{title}: {total} lines.\n");
	if total == 0 || lines.iter().all(|l| l.trim().is_empty()) {
		out.push_str("It has no text.");
		return out;
	}
	if offset >= total {
		out.push_str(&format!("offset {offset} is past the last line."));
		return out;
	}
	let end = (offset + limit).min(total);
	let mut shown_to = offset;
	for (i, l) in lines.iter().enumerate().take(end).skip(offset) {
		let l = l.trim_end();
		let l = if l.chars().count() > MAX_LINE_CHARS { format!("{}…", l.chars().take(MAX_LINE_CHARS).collect::<String>()) } else { l.to_string() };
		let line = format!("{} | {l}\n", i + 1);
		if out.len() + line.len() > MAX_CHARS && i > offset {
			break;
		}
		out.push_str(&line);
		shown_to = i + 1;
	}
	if shown_to < total {
		out.push_str(&format!("Showing lines {}-{shown_to} of {total}. More: offset {shown_to}.", offset + 1));
	} else {
		out.push_str("End of file.");
	}
	out
}

// ── PDF ────────────────────────────────────────────────────────────────────

fn read_pdf(path: &Path, name: &str, first: u32) -> Result<ToolOutput, String> {
	let d = takeoff_pdf::Drawing::open(path).map_err(|e| format!("could not open {}: {e}", path.display()))?;
	let n = d.page_count();
	if n == 0 {
		return Err(format!("{name} has no pages"));
	}
	let first = first.max(1);
	if first > n {
		return Err(format!("page {first} does not exist ({name} has {n} page{})", if n == 1 { "" } else { "s" }));
	}
	let mut out = format!("PDF '{name}': {n} page{}. Text as laid out on the page (columns kept with spaces).\n", if n == 1 { "" } else { "s" });
	let mut images = Vec::new();
	let mut next = None;
	let mut p = first;
	while p <= n {
		if p >= first + MAX_PDF_PAGES {
			next = Some(p);
			break;
		}
		let size = d.page_size_pt(p).map_err(|e| e.to_string())?;
		let runs = d.text_runs(p, None, 20_000).map_err(|e| e.to_string())?;
		let visible: usize = runs.iter().map(|r| r.text.chars().filter(|c| !c.is_whitespace()).count()).sum();
		if visible < MIN_PAGE_CHARS {
			if p > first {
				out.push_str(&format!("\nPage {p} has no text layer (a scan or a picture): read_file with page {p} shows it as an image.\n"));
				next = Some(p);
				break;
			}
			// Show the page itself to the model.
			let r = d.render(p, 150.0, takeoff_pdf::FracRect::FULL, Some(IMAGE_PX)).map_err(|e| e.to_string())?;
			let mut png = Vec::new();
			r.image.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).map_err(|e| e.to_string())?;
			let caption = format!("Page {p} of {name}, rendered: it has no text layer, so read it from this image.");
			out.push_str(&format!(
				"\n── Page {p} ──\nNo text layer (a scan or a picture). The page is attached as an image: read the prices from it. {}\n",
				NO_VISION
			));
			images.push(ViewImage { png, width: r.image.width(), height: r.image.height(), view_id: format!("file-p{p}"), caption });
			if p < n {
				next = Some(p + 1);
			}
			break;
		}
		let text = layout_page(&runs, size);
		let block = format!("\n── Page {p} ──\n{text}\n");
		if out.len() + block.len() > MAX_CHARS && p > first {
			next = Some(p);
			break;
		}
		if block.len() > MAX_CHARS {
			let cut: String = block.chars().take(MAX_CHARS).collect();
			out.push_str(&cut);
			out.push_str("\n(page cut short: it holds more text than one answer takes)\n");
		} else {
			out.push_str(&block);
		}
		p += 1;
	}
	match next {
		Some(k) => out.push_str(&format!("\nMore: page {k}.")),
		None => out.push_str("\nEnd of file."),
	}
	Ok(ToolOutput { text: out, images })
}

const NO_VISION: &str =
	"If no image follows this result, your model cannot see images: tell the estimator, and ask for a PDF with text or a spreadsheet instead.";

/// Text runs (page fractions, top-left origin) back into lines, each run
/// placed at its column so a table's columns line up.
fn layout_page(runs: &[takeoff_pdf::search::TextRun], (w_pt, h_pt): (f32, f32)) -> String {
	struct R {
		x0: f64,
		x1: f64,
		cy: f64,
		h: f64,
		text: String,
	}
	let (w, h) = (w_pt as f64, h_pt as f64);
	let mut rs: Vec<R> = runs
		.iter()
		.filter(|r| !r.text.trim().is_empty())
		.map(|r| R {
			x0: r.rect.0 * w,
			x1: (r.rect.0 + r.rect.2) * w,
			cy: (r.rect.1 + r.rect.3 / 2.0) * h,
			h: (r.rect.3 * h).max(1.0),
			text: r.text.trim().to_string(),
		})
		.collect();
	if rs.is_empty() {
		return String::new();
	}
	// Character width: the median over runs, so columns land in the right place.
	let mut cws: Vec<f64> = rs.iter().map(|r| (r.x1 - r.x0) / r.text.chars().count().max(1) as f64).filter(|c| c.is_finite() && *c > 0.0).collect();
	cws.sort_by(f64::total_cmp);
	let cw = cws.get(cws.len() / 2).copied().unwrap_or(5.0).clamp(2.0, 12.0);
	let left = rs.iter().map(|r| r.x0).fold(f64::INFINITY, f64::min);
	rs.sort_by(|a, b| a.cy.total_cmp(&b.cy).then(a.x0.total_cmp(&b.x0)));
	// Group into lines by vertical centre.
	let mut lines: Vec<Vec<R>> = Vec::new();
	for r in rs {
		match lines.last_mut() {
			Some(l) if (r.cy - l[0].cy).abs() <= 0.45 * l[0].h.max(r.h) => l.push(r),
			_ => lines.push(vec![r]),
		}
	}
	// A blank line where the gap is well above the usual line pitch (a new
	// block), not between the evenly spaced rows of a table.
	let mut pitches: Vec<f64> = lines.windows(2).map(|w| w[1][0].cy - w[0][0].cy).collect();
	pitches.sort_by(f64::total_cmp);
	let pitch = pitches.get(pitches.len() / 2).copied().unwrap_or(0.0);
	let mut out = String::new();
	let mut prev: Option<f64> = None;
	for mut l in lines {
		l.sort_by(|a, b| a.x0.total_cmp(&b.x0));
		let (cy, lh) = (l[0].cy, l.iter().map(|r| r.h).fold(0.0, f64::max));
		if let Some(pcy) = prev {
			if cy - pcy > (1.6 * pitch).max(2.2 * lh) {
				out.push('\n');
			}
		}
		prev = Some(cy);
		let mut line = String::new();
		let mut len = 0usize;
		let mut end: Option<f64> = None;
		for r in &l {
			let col = ((r.x0 - left) / cw).round().max(0.0) as usize;
			match end {
				None => {
					line.push_str(&" ".repeat(col));
					len = col;
				}
				Some(e) if r.x0 - e < 1.5 * cw => {
					if r.x0 - e > 0.15 * cw {
						line.push(' ');
						len += 1;
					}
				}
				Some(_) => {
					let pad = if col >= len + 2 { col - len } else { 2 };
					line.push_str(&" ".repeat(pad));
					len += pad;
				}
			}
			line.push_str(&r.text);
			len += r.text.chars().count();
			end = Some(r.x1);
		}
		out.push_str(line.trim_end());
		out.push('\n');
	}
	out.trim_end().to_string()
}

// ── Word / OpenDocument ────────────────────────────────────────────────────

/// Paragraphs as lines; each table row as one line, cells joined with " | ".
fn office_lines(path: &Path, odt: bool) -> Result<Vec<String>, String> {
	let file = std::fs::File::open(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
	let mut z = zip::ZipArchive::new(file).map_err(|e| format!("{} is not a valid {} file: {e}", path.display(), if odt { ".odt" } else { ".docx" }))?;
	let part = if odt { "content.xml" } else { "word/document.xml" };
	let mut xml = String::new();
	z.by_name(part)
		.map_err(|_| format!("{} has no {part}: not a {} document", path.display(), if odt { "OpenDocument text" } else { "Word" }))?
		.read_to_string(&mut xml)
		.map_err(|e| format!("could not read {part}: {e}"))?;
	Ok(if odt { xml_lines(&xml, &ODT) } else { xml_lines(&xml, &DOCX) })
}

/// The element names one format uses (local names, prefix dropped).
struct Tags {
	para: &'static [&'static str],
	text: &'static str,
	tab: &'static str,
	brk: &'static str,
	space: Option<&'static str>,
	row: &'static str,
	cell: &'static str,
	/// Elements whose text is not body text (deleted runs, field codes…).
	skip: &'static [&'static str],
}

const DOCX: Tags = Tags { para: &["p"], text: "t", tab: "tab", brk: "br", space: None, row: "tr", cell: "tc", skip: &["delText", "instrText"] };
const ODT: Tags = Tags {
	para: &["p", "h"],
	text: "",
	tab: "tab",
	brk: "line-break",
	space: Some("s"),
	row: "table-row",
	cell: "table-cell",
	skip: &["tracked-changes", "annotation"],
};

fn xml_lines(xml: &str, t: &Tags) -> Vec<String> {
	use quick_xml::events::Event;
	let mut reader = quick_xml::Reader::from_str(xml);
	let mut lines: Vec<String> = Vec::new();
	let mut para = String::new();
	// Open table rows (nested tables keep their own); each holds its cells.
	let mut rows: Vec<Vec<String>> = Vec::new();
	let mut cell_depth = 0usize;
	let mut in_text = t.text.is_empty();
	let mut skip = 0usize;
	let local = |n: &str| -> String { n.rsplit(':').next().unwrap_or("").to_string() };
	// A finished paragraph goes to the open cell, else becomes a line.
	let end_para = |para: &mut String, rows: &mut Vec<Vec<String>>, lines: &mut Vec<String>, cell_depth: usize| {
		let p = std::mem::take(para);
		let p = p.trim_end();
		if cell_depth > 0 {
			if let Some(cell) = rows.last_mut().and_then(|r| r.last_mut()) {
				if !p.trim().is_empty() {
					if !cell.is_empty() {
						cell.push(' ');
					}
					cell.push_str(p.split_whitespace().collect::<Vec<_>>().join(" ").as_str());
				}
			}
		} else {
			lines.push(p.to_string());
		}
	};
	loop {
		let ev = match reader.read_event() {
			Ok(Event::Eof) | Err(_) => break,
			Ok(e) => e,
		};
		match ev {
			Event::Start(e) => {
				let n = local(e.name().as_ref());
				if t.skip.contains(&n.as_str()) {
					skip += 1;
				} else if n == t.text {
					in_text = true;
				} else if n == t.row {
					rows.push(Vec::new());
				} else if n == t.cell {
					cell_depth += 1;
					if let Some(r) = rows.last_mut() {
						r.push(String::new());
					}
				}
			}
			Event::Empty(e) => {
				let n = local(e.name().as_ref());
				if skip > 0 {
					continue;
				}
				if n == t.tab {
					para.push('\t');
				} else if n == t.brk {
					para.push(if cell_depth > 0 { ' ' } else { '\n' });
				} else if Some(n.as_str()) == t.space {
					let count = e.try_get_attribute("text:c").ok().flatten().and_then(|a| a.value.parse::<usize>().ok()).unwrap_or(1);
					para.push_str(&" ".repeat(count.min(40)));
				} else if t.para.contains(&n.as_str()) {
					end_para(&mut para, &mut rows, &mut lines, cell_depth);
				} else if n == t.cell {
					if let Some(r) = rows.last_mut() {
						r.push(String::new());
					}
				}
			}
			Event::End(e) => {
				let n = local(e.name().as_ref());
				if t.skip.contains(&n.as_str()) {
					skip = skip.saturating_sub(1);
				} else if n == t.text {
					in_text = t.text.is_empty();
				} else if t.para.contains(&n.as_str()) {
					end_para(&mut para, &mut rows, &mut lines, cell_depth);
				} else if n == t.cell {
					cell_depth = cell_depth.saturating_sub(1);
				} else if n == t.row {
					if let Some(r) = rows.pop() {
						let mut r = r;
						while r.last().is_some_and(String::is_empty) {
							r.pop();
						}
						let row = r.join(" | ");
						// A nested table's row lands in the outer cell.
						if cell_depth > 0 {
							if let Some(cell) = rows.last_mut().and_then(|r| r.last_mut()) {
								if !cell.is_empty() {
									cell.push_str("; ");
								}
								cell.push_str(&row);
							}
						} else {
							lines.push(row);
						}
					}
				}
			}
			Event::Text(e) if in_text && skip == 0 => {
				// Entities come apart as GeneralRef events, so this text is literal.
				para.push_str(&e);
			}
			Event::GeneralRef(e) if in_text && skip == 0 => {
				let c = match e.as_ref() {
					"amp" => Some('&'),
					"lt" => Some('<'),
					"gt" => Some('>'),
					"quot" => Some('"'),
					"apos" => Some('\''),
					n => n
						.strip_prefix("#x")
						.and_then(|h| u32::from_str_radix(h, 16).ok())
						.or_else(|| n.strip_prefix('#').and_then(|d| d.parse().ok()))
						.and_then(char::from_u32),
				};
				if let Some(c) = c {
					para.push(c);
				}
			}
			Event::CData(e) if in_text && skip == 0 => para.push_str(&e),
			_ => {}
		}
	}
	if !para.trim().is_empty() {
		lines.push(para);
	}
	// Collapse runs of blank lines.
	let mut out: Vec<String> = Vec::new();
	for l in lines {
		if l.trim().is_empty() && out.last().is_none_or(|p: &String| p.trim().is_empty()) {
			continue;
		}
		out.push(l);
	}
	while out.last().is_some_and(|l| l.trim().is_empty()) {
		out.pop();
	}
	out
}

// ── HTML ───────────────────────────────────────────────────────────────────

/// Tags out, block ends as line breaks, table cells as " | ".
fn html_text(html: &str) -> String {
	let mut out = String::new();
	let mut rest = html;
	while let Some(i) = rest.find('<') {
		out.push_str(&rest[..i]);
		rest = &rest[i..];
		let Some(close) = rest.find('>') else { break };
		let tag = rest[1..close].trim().to_lowercase();
		let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
		rest = &rest[close + 1..];
		if !tag.starts_with('/') && (name == "script" || name == "style") {
			match rest.to_lowercase().find(&format!("</{name}")) {
				Some(j) => {
					rest = &rest[j..];
					if let Some(k) = rest.find('>') {
						rest = &rest[k + 1..];
					}
				}
				None => rest = "",
			}
			continue;
		}
		match name.as_str() {
			"td" | "th" if !tag.starts_with('/') => {
				if !out.ends_with('\n') && !out.is_empty() {
					out.push_str(" | ");
				}
			}
			"br" | "p" | "div" | "tr" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "table" => out.push('\n'),
			_ => {}
		}
	}
	out.push_str(rest);
	let text = out.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&");
	let mut lines: Vec<String> = Vec::new();
	for l in text.lines() {
		let l = l.split_whitespace().collect::<Vec<_>>().join(" ");
		let l = l.trim_start_matches("| ").to_string();
		if l.is_empty() && lines.last().is_none_or(String::is_empty) {
			continue;
		}
		lines.push(l);
	}
	lines.join("\n")
}

// ── Pictures ───────────────────────────────────────────────────────────────

fn image_output(name: &str, bytes: &[u8]) -> Result<ToolOutput, String> {
	let img = image::load_from_memory(bytes).map_err(|e| format!("could not decode the picture {name}: {e}"))?;
	let (w0, h0) = (img.width(), img.height());
	let img = if w0.max(h0) > IMAGE_PX { img.resize(IMAGE_PX, IMAGE_PX, image::imageops::FilterType::Lanczos3) } else { img };
	// Photos go as JPEG (a PNG of a photo is huge); everything else as PNG.
	let mut data = Vec::new();
	let photo = matches!(image::guess_format(bytes), Ok(image::ImageFormat::Jpeg) | Ok(image::ImageFormat::WebP)) || name.to_lowercase().ends_with(".heic");
	if photo {
		let rgb = img.to_rgb8();
		image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 88).encode_image(&rgb).map_err(|e| e.to_string())?;
	} else {
		img.write_to(&mut Cursor::new(&mut data), image::ImageFormat::Png).map_err(|e| e.to_string())?;
	}
	let caption =
		format!("Picture {name} ({w0}x{h0} px{}).", if w0.max(h0) > IMAGE_PX { format!(", shown at {}x{}", img.width(), img.height()) } else { String::new() });
	let text = format!(
		"{name} is a picture ({w0}x{h0} px), attached as an image: read the price list from it yourself. Read every row you can make out; leave out any price you cannot read clearly rather than guess. {NO_VISION}"
	);
	Ok(ToolOutput { text, images: vec![ViewImage { png: data, width: img.width(), height: img.height(), view_id: "file".into(), caption }] })
}

/// HEIC (iPhone photos) through macOS's own converter.
fn heic_to_jpeg(path: &Path) -> Result<Vec<u8>, String> {
	if !cfg!(target_os = "macos") {
		return Err(format!("{} is a HEIC photo, which can only be read on macOS. Ask the estimator to save it as JPEG or PNG.", path.display()));
	}
	let out = std::env::temp_dir().join(format!("takeoff-heic-{}.jpg", takeoff_core::new_id("h")));
	let status = std::process::Command::new("sips")
		.args(["-s", "format", "jpeg"])
		.arg(path)
		.arg("--out")
		.arg(&out)
		.stdout(std::process::Stdio::null())
		.stderr(std::process::Stdio::null())
		.status()
		.map_err(|e| format!("could not convert the HEIC photo: {e}"))?;
	let bytes = std::fs::read(&out);
	let _ = std::fs::remove_file(&out);
	match (status.success(), bytes) {
		(true, Ok(b)) => Ok(b),
		_ => Err(format!("could not convert the HEIC photo {}. Ask the estimator to save it as JPEG or PNG.", path.display())),
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::io::Write;

	fn temp_dir() -> std::path::PathBuf {
		let d = std::env::temp_dir().join(format!("takeoff-files-{}", takeoff_core::new_id("t")));
		std::fs::create_dir_all(&d).unwrap();
		d
	}

	fn args(path: &Path) -> ReadFileArgs {
		ReadFileArgs { path: path.display().to_string(), sheet: None, page: None, offset: None, limit: None }
	}

	#[test]
	fn reads_a_pdf_price_table_with_its_columns() {
		use pdfium_render::prelude::*;
		let dir = temp_dir();
		let path = dir.join("quote.pdf");
		let pdfium = takeoff_pdf::pdfium().unwrap();
		let mut doc = pdfium.create_new_pdf().unwrap();
		let font = doc.fonts_mut().helvetica();
		let rows: [[&str; 4]; 4] = [
			["Code", "Description", "Unit", "Price"],
			["E-100", "Duplex receptacle 20A", "EA", "12.50"],
			["E-210", "EMT conduit 3/4in", "LF", "4.25"],
			["P-1", "Lavatory, wall hung", "EA", "1,250.00"],
		];
		let mut page = doc.pages_mut().create_page_at_end(PdfPagePaperSize::Custom(PdfPoints::new(612.0), PdfPoints::new(792.0))).unwrap();
		page.objects_mut().create_text_object(PdfPoints::new(50.0), PdfPoints::new(740.0), "ACME Supply - Quote 2026-114", font, PdfPoints::new(14.0)).unwrap();
		for (i, row) in rows.iter().enumerate() {
			let y = 680.0 - i as f32 * 20.0;
			for (c, x) in [50.0, 130.0, 360.0, 430.0].iter().enumerate() {
				page.objects_mut().create_text_object(PdfPoints::new(*x), PdfPoints::new(y), row[c], font, PdfPoints::new(10.0)).unwrap();
			}
		}
		// A second page with nothing on it: a "scan" with no text layer.
		let mut blank = doc.pages_mut().create_page_at_end(PdfPagePaperSize::Custom(PdfPoints::new(612.0), PdfPoints::new(792.0))).unwrap();
		blank
			.objects_mut()
			.create_path_object_rect(PdfRect::new_from_values(100.0, 100.0, 300.0, 400.0), Some(PdfColor::new(0, 0, 0, 255)), Some(PdfPoints::new(2.0)), None)
			.unwrap();
		drop((page, blank));
		doc.save_to_file(&path).unwrap();
		drop(doc);

		let out = read_path(&path, &args(&path)).unwrap();
		let t = &out.text;
		assert!(t.starts_with("PDF 'quote.pdf': 2 pages."), "{t}");
		assert!(t.contains("ACME Supply - Quote 2026-114"), "{t}");
		let line = t.lines().find(|l| l.contains("E-100")).unwrap_or_else(|| panic!("{t}"));
		assert!(line.contains("Duplex receptacle 20A") && line.contains("EA") && line.contains("12.50"), "one row per line: {t}");
		// Columns line up: each row's unit starts in the same column as the header's.
		let col = |needle: &str, l: &str| l.find(needle).unwrap();
		let header = t.lines().find(|l| l.contains("Description")).unwrap();
		let p1 = t.lines().find(|l| l.contains("P-1")).unwrap();
		assert_eq!(col("Unit", header), col("EA", line), "{t}");
		assert!(col("Price", header).abs_diff(col("1,250.00", p1)) <= 1, "{t}");
		assert!(t.contains("Page 2 has no text layer") && t.contains("More: page 2."), "{t}");
		assert!(out.images.is_empty());

		// The page with no text comes back as a picture.
		let out = read_path(&path, &ReadFileArgs { page: Some(2), ..args(&path) }).unwrap();
		assert!(out.text.contains("No text layer"), "{}", out.text);
		assert_eq!(out.images.len(), 1);
		assert!(out.images[0].png.starts_with(b"\x89PNG"));
		assert!(read_path(&path, &ReadFileArgs { page: Some(3), ..args(&path) }).unwrap_err().contains("has 2 pages"));
		std::fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn reads_a_docx_with_a_table() {
		let dir = temp_dir();
		let path = dir.join("quote.docx");
		let body = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
<w:p><w:r><w:t>Quote for </w:t></w:r><w:r><w:t xml:space="preserve">Smith &amp; Co</w:t></w:r></w:p>
<w:p/>
<w:tbl>
<w:tr><w:tc><w:p><w:r><w:t>Item</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Unit</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Price</w:t></w:r></w:p></w:tc></w:tr>
<w:tr><w:tc><w:p><w:r><w:t>Gypsum board</w:t></w:r></w:p><w:p><w:r><w:t>5/8" Type X</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>SF</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>$1.85</w:t></w:r></w:p></w:tc></w:tr>
</w:tbl>
<w:p><w:r><w:t>Old</w:t></w:r><w:del><w:r><w:delText>deleted</w:delText></w:r></w:del><w:r><w:tab/><w:t>Valid 30 days</w:t></w:r></w:p>
</w:body></w:document>"#;
		let mut z = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
		let opts = zip::write::SimpleFileOptions::default();
		z.start_file("[Content_Types].xml", opts).unwrap();
		z.write_all(b"<Types/>").unwrap();
		z.start_file("word/document.xml", opts).unwrap();
		z.write_all(body.as_bytes()).unwrap();
		z.finish().unwrap();

		let t = read_path(&path, &args(&path)).unwrap().text;
		assert!(t.starts_with("Document 'quote.docx': 5 lines."), "{t}");
		assert!(t.contains("1 | Quote for Smith & Co\n"), "{t}");
		assert!(t.contains("| Item | Unit | Price\n"), "{t}");
		assert!(t.contains("| Gypsum board 5/8\" Type X | SF | $1.85\n"), "{t}");
		assert!(t.contains("Old\tValid 30 days") && !t.contains("deleted"), "{t}");
		assert!(t.ends_with("End of file."), "{t}");

		// Renamed without its extension: still found by content.
		let bare = dir.join("quote-download");
		std::fs::copy(&path, &bare).unwrap();
		assert!(read_path(&bare, &args(&bare)).unwrap().text.contains("Gypsum board"));
		std::fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn reads_text_in_pages_and_refuses_binary() {
		let dir = temp_dir();
		let path = dir.join("prices.txt");
		let body: String = (1..=10).map(|i| format!("Item {i}    EA    {i}.00\n")).collect();
		std::fs::write(&path, body).unwrap();
		let t = read_path(&path, &ReadFileArgs { offset: Some(2), limit: Some(3), ..args(&path) }).unwrap().text;
		assert!(t.starts_with("Text file 'prices.txt': 10 lines."), "{t}");
		assert!(t.contains("3 | Item 3    EA    3.00") && t.contains("5 | Item 5") && !t.contains("6 | Item 6"), "{t}");
		assert!(t.ends_with("Showing lines 3-5 of 10. More: offset 5."), "{t}");
		assert!(read_path(&path, &args(&path)).unwrap().text.ends_with("End of file."));

		let html = dir.join("list.html");
		std::fs::write(
			&html,
			"<html><style>td{x}</style><table><tr><th>Item</th><th>Price</th></tr><tr><td>Door &amp; frame</td><td>450</td></tr></table></html>",
		)
		.unwrap();
		let t = read_path(&html, &args(&html)).unwrap().text;
		assert!(t.contains("| Item | Price\n") && t.contains("| Door & frame | 450\n") && !t.contains("td{x}"), "{t}");

		let bin = dir.join("archive.dwg");
		std::fs::write(&bin, [0u8, 1, 2, 3, 0xFF, 0xFE, 0, 0, 7]).unwrap();
		let e = read_path(&bin, &args(&bin)).unwrap_err();
		assert!(e.contains(".dwg files are not supported") && e.contains("PDF") && e.contains(".docx"), "{e}");
		std::fs::remove_dir_all(&dir).unwrap();
	}

	#[test]
	fn a_picture_comes_back_as_an_image() {
		let dir = temp_dir();
		let path = dir.join("photo.jpg");
		image::RgbImage::from_pixel(3000, 1000, image::Rgb([200, 200, 200])).save(&path).unwrap();
		let out = read_path(&path, &args(&path)).unwrap();
		assert_eq!(out.images.len(), 1);
		let img = &out.images[0];
		assert_eq!((img.width, img.height), (1600, 533));
		assert!(img.png.starts_with(&[0xFF, 0xD8, 0xFF]), "photos go as JPEG");
		assert!(out.text.contains("3000x1000"), "{}", out.text);
		std::fs::remove_dir_all(&dir).unwrap();
	}
}
