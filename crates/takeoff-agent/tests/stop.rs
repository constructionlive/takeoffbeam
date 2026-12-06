//! Stop takes effect at once, even in the middle of a long tool or a model
//! reply: the turn ends within a few hundred ms, the requests in flight are
//! dropped (their connections close, so a local server stops generating),
//! and no further model calls are made.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use pdfium_render::prelude::*;
use serde_json::{json, Value};
use takeoff_agent::session::Msg;
use takeoff_agent::{start_turn, AgentContext, AgentEvent, ChatSession, ProviderConfig, TurnHandle};
use takeoff_core::{Document, TakeoffData};

fn fixture(tag: &str) -> std::path::PathBuf {
	let pdfium = takeoff_pdf::pdfium().unwrap();
	let mut doc = pdfium.create_new_pdf().unwrap();
	let mut page = doc.pages_mut().create_page_at_end(PdfPagePaperSize::Custom(PdfPoints::new(792.0), PdfPoints::new(612.0))).unwrap();
	let rect = PdfRect::new_from_values(300.0, 100.0, 340.0, 140.0);
	page.objects_mut().create_path_object_rect(rect, None, None, Some(PdfColor::new(0, 0, 0, 255))).unwrap();
	let path = std::env::temp_dir().join(format!("takeoff-stop-{tag}-{}.pdf", std::process::id()));
	doc.save_to_file(&path).unwrap();
	path
}

fn read_request(stream: &mut TcpStream) -> Option<Value> {
	let mut reader = BufReader::new(stream.try_clone().ok()?);
	let mut len = 0;
	loop {
		let mut line = String::new();
		if reader.read_line(&mut line).ok()? == 0 {
			return None;
		}
		if line == "\r\n" {
			break;
		}
		if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
			len = v.trim().parse().ok()?;
		}
	}
	let mut body = vec![0u8; len];
	reader.read_exact(&mut body).ok()?;
	serde_json::from_slice(&body).ok()
}

/// Hold the connection open until the client drops it; then count it closed.
fn hold(mut s: TcpStream, closed: &AtomicUsize) {
	let mut buf = [0u8; 256];
	s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
	while matches!(s.read(&mut buf), Ok(n) if n > 0) {}
	closed.fetch_add(1, Ordering::SeqCst);
}

#[derive(Default)]
struct Server {
	chat: AtomicUsize,
	vision: AtomicUsize,
	closed: AtomicUsize,
}

/// A model server: the first chat reply asks for `first` (SSE), later chat
/// replies stream a few words and then stall; vision calls never answer.
fn serve(first: Option<String>) -> (u16, Arc<Server>) {
	let listener = TcpListener::bind("127.0.0.1:0").unwrap();
	let port = listener.local_addr().unwrap().port();
	let st = Arc::new(Server::default());
	let s2 = st.clone();
	std::thread::spawn(move || {
		for conn in listener.incoming() {
			let Ok(mut s) = conn else { break };
			let st = s2.clone();
			let first = first.clone();
			std::thread::spawn(move || {
				let Some(body) = read_request(&mut s) else { return };
				if body["stream"] == json!(true) {
					let n = st.chat.fetch_add(1, Ordering::SeqCst);
					if let (0, Some(reply)) = (n, first) {
						let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).as_bytes());
						return;
					}
					// Stream a little, then think forever.
					let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n");
					let _ = s.write_all(format!("data: {}\n\n", json!({"choices": [{"delta": {"content": "Let me sweep the page for doors"}}]})).as_bytes());
					let _ = s.flush();
					hold(s, &st.closed);
				} else {
					st.vision.fetch_add(1, Ordering::SeqCst);
					hold(s, &st.closed);
				}
			});
		}
	});
	(port, st)
}

fn context(pdf: std::path::PathBuf, port: u16) -> AgentContext {
	AgentContext {
		doc: Arc::new(Mutex::new(Document::new(TakeoffData::default(), vec![(792.0, 612.0)], "tester"))),
		pdf_path: pdf,
		current_page: 1,
		visible_region: None,
		selected_ids: vec![],
		provider: ProviderConfig { base_url: format!("http://127.0.0.1:{port}/v1"), api_key: Some("k".into()), model: "test-model".into(), context_tokens: 32_768, vision: true },
		workspace: None,
		others: vec![],
		attachments: vec![],
		images: vec![],
	}
}

fn wait_for(turn: &TurnHandle, what: impl Fn(&AgentEvent) -> bool) -> Vec<AgentEvent> {
	let mut seen = Vec::new();
	while let Ok(e) = turn.events.recv_timeout(Duration::from_secs(30)) {
		let hit = what(&e);
		seen.push(e);
		if hit {
			return seen;
		}
	}
	panic!("never saw the event; got {seen:?}");
}

/// Stop, then time how long until the turn's Done.
fn stop_and_time(turn: &TurnHandle) -> (Duration, Vec<AgentEvent>) {
	let t = Instant::now();
	turn.cancel();
	let rest = wait_for(turn, |e| matches!(e, AgentEvent::Done { .. }));
	(t.elapsed(), rest)
}

#[test]
fn stop_in_the_middle_of_a_vision_sweep() {
	let call = json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "type": "function", "function": {"name": "detect", "arguments": json!({"category": "Doors", "symbol_hint": "a door swing", "page": 1}).to_string()}}]}, "finish_reason": "tool_calls"}]});
	let (port, st) = serve(Some(format!("data: {call}\n\ndata: [DONE]\n\n")));
	let pdf = fixture("sweep");
	let session = Arc::new(Mutex::new(ChatSession::new()));
	let turn = start_turn(session.clone(), context(pdf.clone(), port), "Count the doors".into());
	wait_for(&turn, |e| matches!(e, AgentEvent::ToolStarted { name, .. } if name == "detect"));
	// The sweep's first tiles are with the "model" (which never answers).
	let t = Instant::now();
	while st.vision.load(Ordering::SeqCst) == 0 && t.elapsed() < Duration::from_secs(20) {
		std::thread::sleep(Duration::from_millis(10));
	}
	let in_flight = st.vision.load(Ordering::SeqCst);
	assert!(in_flight > 0, "the sweep asked the model");

	let (took, rest) = stop_and_time(&turn);
	assert!(took < Duration::from_millis(400), "Stop ended the turn in {took:?}");
	assert!(rest.iter().any(|e| matches!(e, AgentEvent::ToolFinished { ok: false, summary, .. } if summary.starts_with("Stopped"))), "{rest:?}");

	// Nothing more goes to the server, and the calls in flight were dropped.
	std::thread::sleep(Duration::from_millis(400));
	assert_eq!(st.vision.load(Ordering::SeqCst), in_flight, "no more tiles were sent after Stop");
	assert_eq!(st.chat.load(Ordering::SeqCst), 1, "no further model turn after Stop");
	assert_eq!(st.closed.load(Ordering::SeqCst), in_flight, "the requests in flight were closed");

	// The session is consistent: the call has its result, saying it was stopped.
	let s = session.lock();
	assert!(matches!(s.messages.last(), Some(Msg::Tool { ok: false, text, .. }) if text.starts_with("Stopped")), "{:?}", s.messages.last());
	drop(s);
	let _ = std::fs::remove_file(pdf);
}

#[test]
fn stop_while_the_model_is_answering_keeps_what_it_said() {
	let (port, st) = serve(None);
	let pdf = fixture("reply");
	let session = Arc::new(Mutex::new(ChatSession::new()));
	let turn = start_turn(session.clone(), context(pdf.clone(), port), "Count the doors".into());
	wait_for(&turn, |e| matches!(e, AgentEvent::TextDelta(_)));
	let (took, _) = stop_and_time(&turn);
	assert!(took < Duration::from_millis(400), "Stop ended the turn in {took:?}");
	std::thread::sleep(Duration::from_millis(300));
	assert_eq!(st.closed.load(Ordering::SeqCst), 1, "the streaming request was closed");
	assert_eq!(st.chat.load(Ordering::SeqCst), 1);
	let s = session.lock();
	assert!(matches!(s.messages.last(), Some(Msg::Assistant { text, .. }) if text.contains("sweep the page")), "{:?}", s.messages.last());
	drop(s);

	// A new message right after works (the next reply stalls too; stop it again).
	let turn = start_turn(session.clone(), context(pdf.clone(), port), "Try again".into());
	wait_for(&turn, |e| matches!(e, AgentEvent::TextDelta(_)));
	let (took, _) = stop_and_time(&turn);
	assert!(took < Duration::from_millis(400));
	assert_eq!(st.chat.load(Ordering::SeqCst), 2);
	let _ = std::fs::remove_file(pdf);
}
