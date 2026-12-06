//! A message sent while the built-in agent works joins the conversation at
//! the next safe point: after the step's tool results, before the next model
//! call, in an order OpenAI-style APIs accept (assistant tool calls → tool
//! results → user).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use pdfium_render::prelude::*;
use serde_json::{json, Value};
use takeoff_agent::session::Msg;
use takeoff_agent::{start_turn, AgentContext, AgentEvent, ChatSession, LateMessage, ProviderConfig, TurnHandle, MAX_STEPS};
use takeoff_core::{Document, TakeoffData};

const LATE: &str = "number 10 is also in wrong place";

fn fixture(tag: &str) -> std::path::PathBuf {
	let pdfium = takeoff_pdf::pdfium().unwrap();
	let mut doc = pdfium.create_new_pdf().unwrap();
	let mut page = doc.pages_mut().create_page_at_end(PdfPagePaperSize::Custom(PdfPoints::new(792.0), PdfPoints::new(612.0))).unwrap();
	let rect = PdfRect::new_from_values(300.0, 100.0, 340.0, 140.0);
	page.objects_mut().create_path_object_rect(rect, None, None, Some(PdfColor::new(0, 0, 0, 255))).unwrap();
	let path = std::env::temp_dir().join(format!("takeoff-late-{tag}-{}.pdf", std::process::id()));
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

/// A model that answers its chat requests with `replies` in turn (SSE); the
/// first waits for `go`. Every request is kept.
fn serve(replies: Vec<Value>, go: Arc<AtomicBool>) -> (u16, Arc<Mutex<Vec<Value>>>) {
	serve_at(replies, 0, go)
}

/// The same, with request number `wait_at` (from 0) the one that waits for `go`.
fn serve_at(replies: Vec<Value>, wait_at: usize, go: Arc<AtomicBool>) -> (u16, Arc<Mutex<Vec<Value>>>) {
	let listener = TcpListener::bind("127.0.0.1:0").unwrap();
	let port = listener.local_addr().unwrap().port();
	let seen = Arc::new(Mutex::new(Vec::new()));
	let kept = seen.clone();
	std::thread::spawn(move || {
		for conn in listener.incoming() {
			let Ok(mut s) = conn else { break };
			let Some(body) = read_request(&mut s) else { continue };
			let n = {
				let mut k = kept.lock();
				k.push(body);
				k.len() - 1
			};
			let t = Instant::now();
			while n >= wait_at && !go.load(Ordering::SeqCst) && t.elapsed() < Duration::from_secs(10) {
				std::thread::sleep(Duration::from_millis(5));
			}
			let reply = format!("data: {}\n\ndata: [DONE]\n\n", replies.get(n).cloned().unwrap_or_else(|| text("Nothing more.")));
			let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).as_bytes());
		}
	});
	(port, seen)
}

fn text(t: &str) -> Value {
	json!({"choices": [{"delta": {"content": t}, "finish_reason": "stop"}]})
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

fn late(id: u64) -> LateMessage {
	LateMessage { id, text: LATE.into(), current_page: 1, visible_region: Some((0.1, 0.2, 0.3, 0.3)), selected_ids: vec![], attachments: vec![], images: vec![] }
}

fn until_done(turn: &TurnHandle) -> Vec<AgentEvent> {
	let mut seen = Vec::new();
	while let Ok(e) = turn.events.recv_timeout(Duration::from_secs(30)) {
		let done = matches!(e, AgentEvent::Done { .. });
		seen.push(e);
		if done {
			return seen;
		}
	}
	panic!("the turn never ended; got {seen:?}");
}

#[test]
fn late_message_joins_after_the_steps_results() {
	let call = json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "type": "function", "function": {"name": "get_drawing", "arguments": "{}"}}]}, "finish_reason": "tool_calls"}]});
	let go = Arc::new(AtomicBool::new(false));
	let (port, requests) = serve(vec![call, text("Moving number 10.")], go.clone());
	let pdf = fixture("mid");
	let session = Arc::new(Mutex::new(ChatSession::new()));
	let turn = start_turn(session.clone(), context(pdf.clone(), port), "Mark the doors".into());
	assert!(turn.takes_late());
	turn.send_late(late(7)).unwrap();
	assert_eq!(turn.late_unread().len(), 1);
	go.store(true, Ordering::SeqCst);
	let events = until_done(&turn);

	// Live: the step's result, then the message, then the answer to it.
	let at = |f: &dyn Fn(&AgentEvent) -> bool| events.iter().position(f).unwrap_or_else(|| panic!("{events:?}"));
	let finished = at(&|e| matches!(e, AgentEvent::ToolFinished { name, .. } if name == "get_drawing"));
	let read = at(&|e| matches!(e, AgentEvent::Late(m) if m.id == 7));
	let answer = at(&|e| matches!(e, AgentEvent::TextDelta(t) if t.contains("Moving")));
	assert!(finished < read && read < answer, "{events:?}");
	assert!(!events.iter().any(|e| matches!(e, AgentEvent::Error(_))), "{events:?}");
	assert!(turn.take_back_all().is_empty(), "nothing left unread");

	// The session, in that order, the message with what the estimator saw.
	let s = session.lock();
	let kinds: Vec<&str> = s.messages.iter().map(|m| match m {
		Msg::User { .. } => "user",
		Msg::Assistant { .. } => "assistant",
		Msg::Tool { .. } => "tool",
	}).collect();
	assert_eq!(kinds, ["user", "assistant", "tool", "user", "assistant"]);
	match &s.messages[3] {
		Msg::User { text, context, .. } => {
			assert_eq!(text, LATE);
			let c = context.as_deref().unwrap_or_default();
			assert!(c.starts_with("[Viewer: page 1 of 1") && c.contains("zoomed to x=0.10"), "{c}");
		}
		m => panic!("{m:?}"),
	}
	drop(s);

	// The model got it once, on the call after the step, after the tool result.
	let reqs = requests.lock().clone();
	assert_eq!(reqs.len(), 2);
	assert!(!reqs[0].to_string().contains(LATE));
	assert_eq!(reqs[1].to_string().matches(LATE).count(), 1);
	let roles: Vec<&str> = reqs[1]["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
	assert_eq!(roles, ["system", "user", "assistant", "tool", "user"]);
	assert!(reqs[1]["messages"][4]["content"].as_str().unwrap().ends_with(LATE));
	let _ = std::fs::remove_file(pdf);
}

/// When the model answers without another step, the message is left for the
/// app (which sends it as a turn of its own); after Stop none is taken.
#[test]
fn late_message_after_the_last_answer_is_left_unread() {
	let go = Arc::new(AtomicBool::new(false));
	let (port, requests) = serve(vec![text("Marked 9 doors.")], go.clone());
	let pdf = fixture("end");
	let session = Arc::new(Mutex::new(ChatSession::new()));
	let turn = start_turn(session.clone(), context(pdf.clone(), port), "Mark the doors".into());
	turn.send_late(late(3)).unwrap();
	go.store(true, Ordering::SeqCst);
	let events = until_done(&turn);
	assert!(!events.iter().any(|e| matches!(e, AgentEvent::Late(_))), "{events:?}");
	assert_eq!(requests.lock().len(), 1);
	assert!(!session.lock().messages.iter().any(|m| matches!(m, Msg::User { text, .. } if text == LATE)));
	assert_eq!(turn.take_back_all(), vec![late(3)], "the app gets it back");

	turn.cancel();
	assert!(!turn.takes_late());
	assert_eq!(turn.send_late(late(4)), Err(Box::new(late(4))), "a stopped turn takes no more");
	let _ = std::fs::remove_file(pdf);
}

/// After the last step the agent is allowed, no model call follows to answer
/// a message: it is left unread (the app holds it), not put in the chat.
#[test]
fn late_message_on_the_last_allowed_step_is_left_unread() {
	let steps = MAX_STEPS as usize;
	let call = |n: usize| json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": format!("c{n}"), "type": "function", "function": {"name": "get_drawing", "arguments": "{}"}}]}, "finish_reason": "tool_calls"}]});
	let go = Arc::new(AtomicBool::new(false));
	let (port, requests) = serve_at((0..steps).map(call).collect(), steps - 1, go.clone());
	let pdf = fixture("cap");
	let session = Arc::new(Mutex::new(ChatSession::new()));
	let mut ctx = context(pdf.clone(), port);
	// Room for every step, so the agent never asks the model to sum up older ones.
	ctx.provider.context_tokens = 4_000_000;
	let turn = start_turn(session.clone(), ctx, "Mark the doors".into());

	// The estimator writes while the model works out the last step.
	let t = Instant::now();
	while requests.lock().len() < steps {
		assert!(t.elapsed() < Duration::from_secs(120), "only {} of {steps} steps asked for", requests.lock().len());
		std::thread::sleep(Duration::from_millis(5));
	}
	turn.send_late(late(5)).unwrap();
	go.store(true, Ordering::SeqCst);
	let events = until_done(&turn);

	assert!(matches!(events.last(), Some(AgentEvent::Done { steps }) if *steps == MAX_STEPS), "{:?}", events.last());
	assert!(events.iter().any(|e| matches!(e, AgentEvent::Error(e) if e.contains("Stopped after"))), "it says why it stopped");
	assert!(!events.iter().any(|e| matches!(e, AgentEvent::Late(_))), "not read: nothing would answer it");
	assert_eq!(requests.lock().len(), steps);
	assert!(!session.lock().messages.iter().any(|m| matches!(m, Msg::User { text, .. } if text == LATE)));
	assert_eq!(turn.take_back_all(), vec![late(5)], "the app gets it back");
	let _ = std::fs::remove_file(pdf);
}
