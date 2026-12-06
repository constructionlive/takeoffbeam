//! Takeoff Desk's agentic harness: an LLM loop with tools that see, count,
//! mark, measure and read the ONE drawing loaded in the viewer.
//!
//! - [`start_turn`] runs one user turn on a background thread and streams
//!   [`AgentEvent`]s; the [`ChatSession`] is updated as it goes.
//! - [`tools`] is the tool registry on its own (used by the MCP server).
//! - Any OpenAI-compatible endpoint works: llama-server, the construction.live
//!   desktop gateway, or a hosted API.
//! - [`channel`] runs the turn on the person's own Claude Code or Codex
//!   subscription instead, with the same tools served to it over MCP.
//! - [`eval`] scores the agent on drawings with known answers.

mod agent;
pub mod channel;
pub mod eval;
pub mod llm;
pub mod mcp;
pub mod prompt;
pub mod session;
pub mod tools;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;

pub use agent::{start_turn, MAX_STEPS, STOPPED};
pub use session::{ChatSession, ExternalThread, Role, TranscriptEntry, UserImage, ViewAttachment};

/// Which model to talk to.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderConfig {
	/// OpenAI-compatible base, e.g. `http://127.0.0.1:8080/v1` or `https://x.convex.site/desktop/v1`.
	pub base_url: String,
	pub api_key: Option<String>,
	pub model: String,
	pub context_tokens: u32,
	pub vision: bool,
}

/// What the agent works on, and what the user is looking at right now.
pub struct AgentContext {
	pub doc: Arc<Mutex<takeoff_core::Document>>,
	pub pdf_path: PathBuf,
	pub current_page: u32,
	/// Visible part of the current page, in page fractions (x, y, w, h).
	pub visible_region: Option<(f64, f64, f64, f64)>,
	pub selected_ids: Vec<String>,
	pub provider: ProviderConfig,
	/// The agent's workspace folder (bash runs there); None = no shell.
	pub workspace: Option<PathBuf>,
	/// The estimator's other open drawings, which the agent can switch to.
	pub others: Vec<tools::OtherDrawing>,
	/// Areas attached to this message.
	pub attachments: Vec<ViewAttachment>,
	/// Pictures the estimator added to this message.
	pub images: Vec<UserImage>,
}

#[derive(Debug, Clone)]
pub enum AgentEvent {
	TextDelta(String),
	ReasoningDelta(String),
	ToolStarted { call_id: String, name: String, args: serde_json::Value },
	ToolFinished { call_id: String, name: String, ok: bool, summary: String, image: Option<image::RgbaImage> },
	/// Where the agent is looking or working (page fractions) — the viewer's ghost frame.
	/// `drawing`: which open drawing (None = the chat's own).
	Viewport { page: u32, region: (f64, f64, f64, f64), label: String, drawing: Option<PathBuf> },
	/// The takeoff changed (repaint, refresh lists).
	DocChanged,
	Usage { prompt_tokens: u64, completion_tokens: u64 },
	Error(String),
	/// The agent read a message sent while it worked ([`TurnHandle::send_late`]):
	/// it is in the session now, after the steps so far.
	Late(LateMessage),
	Done { steps: u32 },
}

/// A message the estimator sent while the turn was running. The built-in
/// agent reads it once the current step's tool results are in, before it
/// asks the model again.
#[derive(Debug, Clone, PartialEq)]
pub struct LateMessage {
	/// The app's own id for it (to take it back).
	pub id: u64,
	pub text: String,
	/// What the estimator was looking at when they wrote it.
	pub current_page: u32,
	pub visible_region: Option<(f64, f64, f64, f64)>,
	pub selected_ids: Vec<String>,
	pub attachments: Vec<ViewAttachment>,
	pub images: Vec<UserImage>,
}

/// Messages waiting for the agent to read them between steps.
pub(crate) type Inbox = Arc<Mutex<Vec<LateMessage>>>;

pub struct TurnHandle {
	pub events: crossbeam_channel::Receiver<AgentEvent>,
	cancel: Arc<AtomicBool>,
	/// None: this turn can't read messages while it runs (a CLI channel).
	inbox: Option<Inbox>,
}

impl TurnHandle {
	/// Stop after the current chunk / tool; the session stays consistent.
	pub fn cancel(&self) {
		// Under the inbox's lock: once stopped, the agent reads no more messages.
		let _inbox = self.inbox.as_ref().map(|i| i.lock());
		self.cancel.store(true, Ordering::Relaxed);
	}
	pub fn is_cancelled(&self) -> bool {
		self.cancel.load(Ordering::Relaxed)
	}
	/// The agent can still read a message sent now, before its next model call.
	pub fn takes_late(&self) -> bool {
		self.inbox.is_some() && !self.is_cancelled()
	}
	/// Hand the running agent a message; it comes back when the turn can't take it.
	pub fn send_late(&self, m: LateMessage) -> Result<(), Box<LateMessage>> {
		let Some(inbox) = &self.inbox else { return Err(Box::new(m)) };
		let mut q = inbox.lock();
		if self.is_cancelled() {
			return Err(Box::new(m));
		}
		q.push(m);
		Ok(())
	}
	/// Sent but not read yet, oldest first.
	pub fn late_unread(&self) -> Vec<LateMessage> {
		self.inbox.as_ref().map(|i| i.lock().clone()).unwrap_or_default()
	}
	/// Take a message back before the agent reads it (None: it already has).
	pub fn take_back(&self, id: u64) -> Option<LateMessage> {
		let mut q = self.inbox.as_ref()?.lock();
		let k = q.iter().position(|m| m.id == id)?;
		Some(q.remove(k))
	}
	/// Take back everything not read yet (the turn ended or was stopped).
	pub fn take_back_all(&self) -> Vec<LateMessage> {
		self.inbox.as_ref().map(|i| std::mem::take(&mut *i.lock())).unwrap_or_default()
	}
	pub(crate) fn new(events: crossbeam_channel::Receiver<AgentEvent>, cancel: Arc<AtomicBool>, inbox: Option<Inbox>) -> Self {
		Self { events, cancel, inbox }
	}
	/// A turn fed by hand (tests): send its events on the returned sender. It
	/// takes late messages like the built-in agent; read them with [`Self::take_back_all`].
	#[doc(hidden)]
	pub fn debug() -> (crossbeam_channel::Sender<AgentEvent>, Self) {
		let (tx, rx) = crossbeam_channel::unbounded();
		(tx, Self { events: rx, cancel: Arc::default(), inbox: Some(Inbox::default()) })
	}
}

static LOCAL_THINKING: AtomicBool = AtomicBool::new(false);

/// Let local models (llama-server: Qwen3, Gemma…) "think" before each step.
/// Off by default: on a laptop a 27B model thinks at ~8 tokens/s, so one
/// step can take minutes. Cloud models are never affected.
pub fn set_local_thinking(enabled: bool) {
	LOCAL_THINKING.store(enabled, Ordering::Relaxed);
}

pub fn local_thinking() -> bool {
	LOCAL_THINKING.load(Ordering::Relaxed)
}

/// llama-server, LM Studio, Ollama… on this machine.
pub fn is_local_endpoint(base_url: &str) -> bool {
	let u = base_url.to_lowercase();
	u.contains("127.0.0.1") || u.contains("localhost") || u.contains("0.0.0.0") || u.contains("[::1]")
}

/// Model ids a server offers (`GET {base}/models`).
pub fn probe_models(provider_base_url: &str, api_key: Option<&str>) -> Result<Vec<String>, String> {
	llm::models(provider_base_url, api_key)
}
