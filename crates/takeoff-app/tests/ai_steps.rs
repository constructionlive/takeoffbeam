//! How the AI chat shows the agent's tool calls: a finished turn's steps
//! from the saved conversation, and a turn still running (fed by hand).
//! `STEPS_SNAP_DIR=/tmp/snaps cargo test -p takeoff-app --test ai_steps -- --nocapture`
//! also writes screenshots.

use std::time::{Duration, Instant};

use eframe::egui::{self, Pos2};
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use serde_json::json;
use takeoff_agent::llm::ToolCall;
use takeoff_agent::session::Msg;
use takeoff_agent::AgentEvent;
use takeoff_app::app::TakeoffApp;
use takeoff_app::settings::{Settings, ThemeChoice};

type H = Harness<'static, Option<TakeoffApp>>;

/// A landscape page per sheet: a frame, a few boxes and the sheet number.
fn make_pdf(path: &std::path::Path, sheets: &[&str]) {
    let (w, h) = (792.0, 612.0);
    let mut objects: Vec<String> = vec![String::new(); 3];
    let mut kids = Vec::new();
    for number in sheets {
        let mut c = String::from("0 0 0 RG 1.5 w 18 18 756 576 re S 0.5 w\n");
        for k in 0..6 {
            c.push_str(&format!(
                "{:.1} {:.1} 90 70 re S\n",
                60.0 + k as f64 * 100.0,
                300.0 - (k % 2) as f64 * 120.0
            ));
        }
        c.push_str(&format!(
            "BT /F1 22 Tf {:.1} 40 Td ({number}) Tj ET\n",
            w - 140.0
        ));
        let content = objects.len();
        objects.push(format!("<< /Length {} >>\nstream\n{c}endstream", c.len()));
        kids.push(objects.len());
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Contents {content} 0 R /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>"));
    }
    objects[1] = "<< /Type /Catalog /Pages 2 0 R >>".into();
    objects[2] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.iter()
            .map(|k| format!("{k} 0 R"))
            .collect::<Vec<_>>()
            .join(" "),
        kids.len()
    );
    let mut out = String::from("%PDF-1.4\n");
    let mut offsets = vec![0usize; objects.len()];
    for (n, o) in objects.iter().enumerate().skip(1) {
        offsets[n] = out.len();
        out.push_str(&format!("{n} 0 obj\n{o}\nendobj\n"));
    }
    let xref = out.len();
    out.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", objects.len()));
    for off in offsets.iter().skip(1) {
        out.push_str(&format!("{off:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len()
    ));
    std::fs::write(path, out).unwrap();
}

/// A drawing-like picture, as a view tool returns.
fn render() -> image::RgbaImage {
    let mut img = image::RgbaImage::from_pixel(240, 160, image::Rgba([250, 250, 248, 255]));
    let ink = image::Rgba([40, 40, 48, 255]);
    for x in 10..230 {
        img.put_pixel(x, 10, ink);
        img.put_pixel(x, 149, ink);
    }
    for y in 10..150 {
        img.put_pixel(10, y, ink);
        img.put_pixel(229, y, ink);
        img.put_pixel(120, y, ink);
    }
    for x in (20..110).step_by(18) {
        for y in 30..60 {
            img.put_pixel(x, y, ink);
        }
    }
    img
}

fn png(img: &image::RgbaImage) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn harness() -> H {
    Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .with_pixels_per_point(1.0)
        .with_step_dt(1.0 / 60.0)
        .wgpu()
        .build_ui_state(
            move |ui, state: &mut Option<TakeoffApp>| {
                let Some(app) = state.as_mut() else {
                    let mut s = Settings::default();
                    s.theme = ThemeChoice::Dark;
                    s.markups_list = false;
                    *state = Some(TakeoffApp::new(ui.ctx(), s));
                    return;
                };
                app.frame(ui);
            },
            None,
        )
}

fn app(h: &mut H) -> &mut TakeoffApp {
    h.state_mut().as_mut().unwrap()
}

fn pump(h: &mut H, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

fn snap(h: &mut H, name: &str) {
    if let Ok(dir) = std::env::var("STEPS_SNAP_DIR") {
        let img = h.render().expect("render");
        let path = format!("{dir}/{name}.png");
        img.save(&path).unwrap();
        println!("wrote {path}");
    }
}

/// Click the widget whose accessible label contains `label`, if there is one.
fn click(h: &mut H, label: &str) -> bool {
    let Some(node) = h.query_all_by_label_contains(label).next() else {
        return false;
    };
    let pos: Pos2 = node.rect().center();
    h.event(egui::Event::PointerMoved(pos));
    h.event(egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    h.event(egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    pump(h, 12);
    true
}

fn call(id: &str, name: &str, args: serde_json::Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: args.to_string(),
    }
}

fn tool(id: &str, name: &str, ok: bool, text: &str, thumb: Option<Vec<u8>>) -> Msg {
    Msg::Tool {
        call_id: id.into(),
        name: name.into(),
        text: text.into(),
        ok,
        images: vec![],
        image_captions: vec![],
        thumb: thumb.map(std::sync::Arc::new),
    }
}

#[test]
fn tool_calls_in_the_chat() {
    let dir = std::env::temp_dir().join(format!("takeoff-ai-steps-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pdf = dir.join("Tender set.pdf");
    make_pdf(&pdf, &["A-101", "S221"]);

    let mut h = harness();
    pump(&mut h, 2);
    let ctx = h.ctx.clone();
    app(&mut h).open(pdf.clone(), &ctx);
    let t = Instant::now();
    while !app(&mut h).debug_doc().is_some_and(|d| d.loaded)
        && t.elapsed() < Duration::from_secs(20)
    {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    let path = app(&mut h).debug_doc().unwrap().path.clone();

    // An earlier turn: calibrate, look, count, a failed trace, read the title block.
    let session = app(&mut h).debug_session(&path);
    {
        let mut s = session.lock();
        s.clear();
        s.messages.push(Msg::User {
            text: "Set the scale and count the doors on A-101".into(),
            context: None,
            attachments: vec![],
            images: vec![],
        });
        s.messages.push(Msg::Assistant {
			text: String::new(),
			reasoning: String::new(),
			tool_calls: vec![
				call("c1", "calibrate", json!({"page": 1})),
				call("c2", "view", json!({"page": 1, "region": {"x": 0.05, "y": 0.1, "w": 0.5, "h": 0.5}})),
				call("c3", "detect", json!({"category": "Doors", "symbol_hint": "door leaf with a quarter-circle swing", "page": 1})),
				call("c4", "trace", json!({"kind": "length", "target": "exterior wall", "page": 1})),
				call("c5", "read_text", json!({"page": 1, "region": {"x": 0.8, "y": 0.7, "w": 0.2, "h": 0.3}})),
			],
		});
        s.messages.push(tool("c1", "calibrate", true, "Calibrated page 1 from \"24'-0\"\" = 24 ft (text layer; 3 dimension(s) measured, 3 agree on this scale). Cross-check against \"12'-6\"\": 0.8% — agrees. Matches the sheet's printed scale 1:48 (measured 1:48.2).", None));
        s.messages.push(tool(
            "c2",
            "view",
            true,
            "v1 · page 1 · 50% × 50% of the sheet at 1600 px\nIndex: 0 marks, 0 measurements.",
            Some(png(&render())),
        ));
        s.messages.push(tool("c3", "detect", true, "Swept 12 tile(s) on page 1. 15 raw find(s) → 12 after dedup.\n  Doors: +12 pending mark(s)\nA count you have not looked at is not a count: check the render below, zoom into dense areas, add what was missed and delete false finds (by location).", None));
        s.messages.push(tool("c4", "trace", false, "Error: page 1 has no layer named \"A-WALL-EXT\"; the vision model returned no runs for \"exterior wall\" on 9 tiles (timeout after 60 s on tile 4, 2 tiles empty). Try a smaller region, a clearer description, or hide the hatch layers that cover the walls.", None));
        s.messages.push(tool("c5", "read_text", true, "Title block, page 1:\nPROJECT: RIVERSIDE CLINIC\nSHEET: A-101 FLOOR PLAN — LEVEL 1\nSCALE: 1/4\" = 1'-0\"\nDATE: 2026-10-14\nREV: 3\nDRAWN: JK\nCHECKED: MR\nJOB NO: 24-117\nNOTES: SEE A-501 FOR DOOR DETAILS", None));
        s.messages.push(Msg::Assistant { text: "Page 1 is calibrated at **1/4\" = 1'-0\"** (cross-checked, 0.8% off). I found **12 doors**, all marked *to review*. Tracing the exterior wall failed; I can try again on a smaller area.".into(), reasoning: String::new(), tool_calls: vec![] });
    }
    app(&mut h).debug_left_tab(2);
    app(&mut h).debug_right_tab(2);
    pump(&mut h, 6);
    snap(&mut h, "1-finished-turn");
    // Open the group, then a step's details: arguments, and a long result clipped.
    assert!(
        click(&mut h, "Ran 5 steps"),
        "the five steps fold into one line"
    );
    snap(&mut h, "2-group-open");
    assert!(
        h.query_by_label_contains("Found 12 doors on page 1")
            .is_some(),
        "steps read as what they did"
    );
    assert!(
        h.query_by_label_contains("Couldn't trace exterior wall on page 1")
            .is_some(),
        "a failed step says what failed"
    );
    assert!(click(&mut h, "Read the text on part of page 1"));
    snap(&mut h, "3-step-details");
    assert!(
        click(&mut h, "Show more"),
        "a long result clips with Show more"
    );
    assert!(click(&mut h, "Read the text on part of page 1"));
    assert!(click(&mut h, "Ran 5 steps"));

    // A turn still running: two steps done, the third under way.
    let tx = app(&mut h).debug_ai_turn(&path, "Now look at sheet S221 and count the beams");
    tx.send(AgentEvent::ToolStarted {
        call_id: "d1".into(),
        name: "view".into(),
        args: json!({"page": 2}),
    })
    .unwrap();
    tx.send(AgentEvent::Viewport {
        page: 2,
        region: (0.0, 0.0, 1.0, 1.0),
        label: "v2".into(),
        drawing: None,
    })
    .unwrap();
    tx.send(AgentEvent::ToolFinished {
        call_id: "d1".into(),
        name: "view".into(),
        ok: true,
        summary: "v2 · page 2 · whole sheet at 1600 px".into(),
        image: Some(render()),
    })
    .unwrap();
    tx.send(AgentEvent::ToolStarted {
        call_id: "d2".into(),
        name: "calibrate".into(),
        args: json!({"page": 2}),
    })
    .unwrap();
    tx.send(AgentEvent::ToolFinished { call_id: "d2".into(), name: "calibrate".into(), ok: true, summary: "Calibrated page 2 from \"30'-0\"\" = 30 ft (text layer; 2 dimension(s) measured, 2 agree on this scale).".into(), image: None }).unwrap();
    tx.send(AgentEvent::ToolStarted {
        call_id: "d3".into(),
        name: "detect".into(),
        args: json!({"category": "Beams", "page": 2}),
    })
    .unwrap();
    pump(&mut h, 8);
    snap(&mut h, "4-running");
    assert!(
        h.query_by_label_contains("Looking for beams on page 2")
            .is_some(),
        "the running step stays in sight"
    );
    assert!(
        h.query_by_label_contains("Ran 2 steps").is_some(),
        "the finished ones fold"
    );

    // It finishes: the steps fold into one line.
    {
        let mut s = session.lock();
        s.messages.push(Msg::User {
            text: "Now look at sheet S221 and count the beams".into(),
            context: None,
            attachments: vec![],
            images: vec![],
        });
        s.messages.push(Msg::Assistant {
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![
                call("d1", "view", json!({"page": 2})),
                call("d2", "calibrate", json!({"page": 2})),
                call("d3", "detect", json!({"category": "Beams", "page": 2})),
            ],
        });
        s.messages.push(tool(
            "d1",
            "view",
            true,
            "v2 · page 2 · whole sheet at 1600 px",
            Some(png(&render())),
        ));
        s.messages.push(tool("d2", "calibrate", true, "Calibrated page 2 from \"30'-0\"\" = 30 ft (text layer; 2 dimension(s) measured, 2 agree on this scale).", None));
        s.messages.push(tool("d3", "detect", true, "Swept 9 tile(s) on page 2. 8 raw find(s) → 7 after dedup.\n  Beams: +7 pending mark(s)", None));
        s.messages.push(Msg::Assistant {
            text: "S221 has **7 beams**, marked to review.".into(),
            reasoning: String::new(),
            tool_calls: vec![],
        });
    }
    tx.send(AgentEvent::ToolFinished {
        call_id: "d3".into(),
        name: "detect".into(),
        ok: true,
        summary: "Swept 9 tile(s) on page 2. 8 raw find(s) → 7 after dedup.".into(),
        image: None,
    })
    .unwrap();
    tx.send(AgentEvent::TextDelta(
        "S221 has **7 beams**, marked to review.".into(),
    ))
    .unwrap();
    tx.send(AgentEvent::Done { steps: 3 }).unwrap();
    pump(&mut h, 8);
    snap(&mut h, "5-done");
    assert!(
        h.query_by_label_contains("Ran 3 steps").is_some(),
        "the finished turn's steps fold away"
    );
    assert!(h.query_by_label_contains("Looking for beams").is_none());

    // The picture a step looked at takes the canvas to that page.
    assert!(click(&mut h, "Ran 3 steps"));
    snap(&mut h, "6-done-open");
    app(&mut h).debug_doc().unwrap().page = 1;
    assert!(
        click(&mut h, "Show page 2 on the canvas"),
        "the view step's picture is clickable"
    );
    pump(&mut h, 10);
    assert_eq!(
        app(&mut h).debug_doc().unwrap().page,
        2,
        "it took the canvas to page 2"
    );

    session.lock().clear();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Some widget's label contains `label`.
fn has(h: &H, label: &str) -> bool {
    h.query_all_by_label_contains(label).next().is_some()
}

/// Top edge of the widget whose label contains `label`.
fn top(h: &H, label: &str) -> f32 {
    h.query_by_label_contains(label)
        .unwrap_or_else(|| panic!("{label:?} is shown"))
        .rect()
        .top()
}

fn assert_in_order(h: &H, labels: &[&str]) {
    let tops: Vec<f32> = labels.iter().map(|l| top(h, l)).collect();
    for k in 1..labels.len() {
        assert!(
            tops[k - 1] < tops[k],
            "{:?} ({}) comes before {:?} ({})",
            labels[k - 1],
            tops[k - 1],
            labels[k],
            tops[k]
        );
    }
}

/// Text and tool steps show in the order they happened, while the turn
/// streams and after it ends (from the saved conversation).
#[test]
fn text_and_steps_interleave() {
    let dir = std::env::temp_dir().join(format!("takeoff-ai-interleave-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pdf = dir.join("Framing.pdf");
    make_pdf(&pdf, &["A-101", "S221"]);
    let mut h = harness();
    pump(&mut h, 2);
    let ctx = h.ctx.clone();
    app(&mut h).open(pdf.clone(), &ctx);
    let t = Instant::now();
    while !app(&mut h).debug_doc().is_some_and(|d| d.loaded)
        && t.elapsed() < Duration::from_secs(20)
    {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    let path = app(&mut h).debug_doc().unwrap().path.clone();
    let session = app(&mut h).debug_session(&path);
    session.lock().clear();
    app(&mut h).debug_left_tab(2);
    app(&mut h).debug_right_tab(2);
    pump(&mut h, 2);

    let asked = "Count the beams on S221";
    let tx = app(&mut h).debug_ai_turn(&path, asked);
    let text1 = "I'll start by getting an overview of the set.";
    let text2 = "This is S221, the level 2 framing plan.";
    let text3 = "Scale is set. Now the beams.";
    let send = |e: AgentEvent| tx.send(e).unwrap();
    send(AgentEvent::TextDelta("I'll start by getting ".into()));
    send(AgentEvent::TextDelta("an overview of the set.".into()));
    send(AgentEvent::ToolStarted {
        call_id: "e1".into(),
        name: "get_drawing".into(),
        args: json!({}),
    });
    send(AgentEvent::ToolFinished {
        call_id: "e1".into(),
        name: "get_drawing".into(),
        ok: true,
        summary: "2 pages".into(),
        image: None,
    });
    send(AgentEvent::TextDelta(text2.into()));
    send(AgentEvent::ToolStarted {
        call_id: "e2".into(),
        name: "view".into(),
        args: json!({"page": 2}),
    });
    send(AgentEvent::ToolFinished {
        call_id: "e2".into(),
        name: "view".into(),
        ok: true,
        summary: "v1 · page 2".into(),
        image: None,
    });
    send(AgentEvent::ToolStarted {
        call_id: "e3".into(),
        name: "calibrate".into(),
        args: json!({"page": 2}),
    });
    send(AgentEvent::ToolFinished {
        call_id: "e3".into(),
        name: "calibrate".into(),
        ok: true,
        summary: "Calibrated page 2".into(),
        image: None,
    });
    send(AgentEvent::TextDelta(text3.into()));
    send(AgentEvent::ToolStarted {
        call_id: "e4".into(),
        name: "detect".into(),
        args: json!({"category": "Beams", "page": 2}),
    });
    pump(&mut h, 8);
    snap(&mut h, "7-interleaved-running");
    let order = [
        asked,
        text1,
        "Read the drawing's overview",
        text2,
        "Ran 2 steps",
        text3,
    ];
    assert_in_order(&h, &[&order[..], &["Looking for beams on page 2"]].concat());

    // The turn ends: the saved conversation shows the same order.
    {
        let mut s = session.lock();
        s.messages.push(Msg::User {
            text: asked.into(),
            context: None,
            attachments: vec![],
            images: vec![],
        });
        s.messages.push(Msg::Assistant {
            text: text1.into(),
            reasoning: String::new(),
            tool_calls: vec![call("e1", "get_drawing", json!({}))],
        });
        s.messages
            .push(tool("e1", "get_drawing", true, "2 pages", None));
        s.messages.push(Msg::Assistant {
            text: text2.into(),
            reasoning: String::new(),
            tool_calls: vec![
                call("e2", "view", json!({"page": 2})),
                call("e3", "calibrate", json!({"page": 2})),
            ],
        });
        s.messages
            .push(tool("e2", "view", true, "v1 · page 2", None));
        s.messages
            .push(tool("e3", "calibrate", true, "Calibrated page 2", None));
        s.messages.push(Msg::Assistant {
            text: text3.into(),
            reasoning: String::new(),
            tool_calls: vec![call(
                "e4",
                "detect",
                json!({"category": "Beams", "page": 2}),
            )],
        });
        s.messages.push(tool(
            "e4",
            "detect",
            true,
            "Swept 4 tile(s) on page 2. 9 raw find(s) → 7 after dedup.",
            None,
        ));
        s.messages.push(Msg::Assistant {
            text: "S221 has 7 beams.".into(),
            reasoning: String::new(),
            tool_calls: vec![],
        });
    }
    send(AgentEvent::ToolFinished {
        call_id: "e4".into(),
        name: "detect".into(),
        ok: true,
        summary: "7 after dedup".into(),
        image: None,
    });
    send(AgentEvent::TextDelta("S221 has 7 beams.".into()));
    send(AgentEvent::Done { steps: 4 });
    pump(&mut h, 8);
    snap(&mut h, "8-interleaved-done");
    assert_in_order(
        &h,
        &[
            &order[..],
            &["Found 7 beams on page 2", "S221 has 7 beams."],
        ]
        .concat(),
    );

    session.lock().clear();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Stop shows at once: the running step greys out as "Stopped", Send is
/// back, and the turn ends with a short note.
#[test]
fn stop_shows_at_once() {
    let dir = std::env::temp_dir().join(format!("takeoff-ai-stop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pdf = dir.join("Beams.pdf");
    make_pdf(&pdf, &["A-101", "S221"]);
    let mut h = harness();
    pump(&mut h, 2);
    let ctx = h.ctx.clone();
    app(&mut h).open(pdf.clone(), &ctx);
    let t = Instant::now();
    while !app(&mut h).debug_doc().is_some_and(|d| d.loaded)
        && t.elapsed() < Duration::from_secs(20)
    {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    let path = app(&mut h).debug_doc().unwrap().path.clone();
    let session = app(&mut h).debug_session(&path);
    session.lock().clear();
    app(&mut h).debug_left_tab(2);
    app(&mut h).debug_right_tab(2);
    pump(&mut h, 2);

    let asked = "Count the beams on S221";
    let tx = app(&mut h).debug_ai_turn(&path, asked);
    tx.send(AgentEvent::TextDelta("Sweeping the framing plan.".into()))
        .unwrap();
    tx.send(AgentEvent::ToolStarted {
        call_id: "s1".into(),
        name: "detect".into(),
        args: json!({"category": "Beams", "page": 2}),
    })
    .unwrap();
    pump(&mut h, 6);
    assert!(!has(&h, "Send"), "while it runs, Stop replaces Send");
    assert!(click(&mut h, "Stop"));
    // Before the agent has even answered: the step shows stopped and Send is back.
    snap(&mut h, "9-stopping");
    assert!(has(&h, "Looking for beams on page 2"));
    assert!(has(&h, "Stopped"), "the step and the turn say Stopped");
    assert!(has(&h, "Send"), "Send is back at once");
    assert!(
        !app(&mut h).debug_ai_busy(),
        "the app no longer counts the AI as busy"
    );

    // The agent winds down: the saved step says it was stopped.
    {
        let mut s = session.lock();
        s.messages.push(Msg::User {
            text: asked.into(),
            context: None,
            attachments: vec![],
            images: vec![],
        });
        s.messages.push(Msg::Assistant {
            text: "Sweeping the framing plan.".into(),
            reasoning: String::new(),
            tool_calls: vec![call(
                "s1",
                "detect",
                json!({"category": "Beams", "page": 2}),
            )],
        });
        s.messages
            .push(tool("s1", "detect", false, takeoff_agent::STOPPED, None));
    }
    tx.send(AgentEvent::ToolFinished {
        call_id: "s1".into(),
        name: "detect".into(),
        ok: false,
        summary: takeoff_agent::STOPPED.into(),
        image: None,
    })
    .unwrap();
    tx.send(AgentEvent::Done { steps: 1 }).unwrap();
    pump(&mut h, 6);
    snap(&mut h, "10-stopped");
    assert!(
        has(&h, "Looking for beams on page 2"),
        "the saved step reads as stopped, not failed"
    );
    assert!(!has(&h, "Couldn't"));
    assert!(has(&h, "Stopped"));
    assert!(has(&h, "Send"));

    session.lock().clear();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Compaction mid-turn (a long chat on a model with a small window) drops
/// the oldest messages: the message being answered still shows once, not
/// once from the saved chat and once from the running turn.
#[test]
fn asked_once_after_compaction() {
    let dir = std::env::temp_dir().join(format!("takeoff-ai-compact-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pdf = dir.join("Doors.pdf");
    make_pdf(&pdf, &["A-101", "A-102"]);
    let mut h = harness();
    pump(&mut h, 2);
    let ctx = h.ctx.clone();
    app(&mut h).open(pdf.clone(), &ctx);
    let t = Instant::now();
    while !app(&mut h).debug_doc().is_some_and(|d| d.loaded)
        && t.elapsed() < Duration::from_secs(20)
    {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    let path = app(&mut h).debug_doc().unwrap().path.clone();
    let session = app(&mut h).debug_session(&path);
    {
        let mut s = session.lock();
        s.clear();
        for (q, a) in [("Count the windows", "12 windows."), ("Now the sinks", "4 sinks.")] {
            s.messages.push(Msg::User {
                text: q.into(),
                context: None,
                attachments: vec![],
                images: vec![],
            });
            s.messages.push(Msg::Assistant {
                text: a.into(),
                reasoning: String::new(),
                tool_calls: vec![],
            });
        }
    }
    app(&mut h).debug_left_tab(2);
    app(&mut h).debug_right_tab(2);
    pump(&mut h, 2);

    let asked = "check here, the doors are not marked";
    let tx = app(&mut h).debug_ai_turn(&path, asked);
    // The agent saves the message, then compacts the older turns away.
    session.lock().messages.push(Msg::User {
        text: asked.into(),
        context: None,
        attachments: vec![],
        images: vec![],
    });
    pump(&mut h, 6);
    let shown = |h: &H| h.query_all_by_label_contains(asked).count();
    assert_eq!(shown(&h), 1, "the message shows once while the turn runs");
    session.lock().compact(4, "Counted 12 windows and 4 sinks.".into());
    tx.send(AgentEvent::TextDelta(String::new())).unwrap();
    pump(&mut h, 6);
    snap(&mut h, "11-compacted");
    assert_eq!(shown(&h), 1, "still once after compaction");
    assert!(!has(&h, "Count the windows"), "the compacted turns are gone");

    tx.send(AgentEvent::Done { steps: 1 }).unwrap();
    pump(&mut h, 6);
    assert_eq!(shown(&h), 1, "once after the turn ends");

    session.lock().clear();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A small OpenAI-compatible model: keeps every chat request and answers
/// each with a short streamed "Done." (no tools).
fn model_server() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = seen.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut s) = conn else { break };
            let kept = kept.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(s.try_clone().unwrap());
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; len];
                let _ = reader.read_exact(&mut body);
                let Ok(body) = serde_json::from_slice::<serde_json::Value>(&body) else {
                    let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    return;
                };
                kept.lock().unwrap().push(body);
                let reply = format!(
                    "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                    json!({"choices": [{"delta": {"content": "Done."}}]}),
                    json!({"choices": [{"delta": {}, "finish_reason": "stop"}]})
                );
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).as_bytes());
            });
        }
    });
    (port, seen)
}

/// The app on a custom endpoint at `port`, with `pdf` open in the AI tab.
fn queue_setup(port: u16, pdf: &std::path::Path) -> (H, std::path::PathBuf) {
    let mut s = Settings::default();
    s.theme = ThemeChoice::Dark;
    s.markups_list = false;
    s.model = "custom".into();
    s.custom_base_url = format!("http://127.0.0.1:{port}/v1");
    s.custom_model = "test-model".into();
    s.ai_workspace_on = false;
    let mut h = Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .with_pixels_per_point(1.0)
        .with_step_dt(1.0 / 60.0)
        .wgpu()
        .build_ui_state(
            move |ui, state: &mut Option<TakeoffApp>| {
                let Some(app) = state.as_mut() else {
                    *state = Some(TakeoffApp::new(ui.ctx(), s.clone()));
                    return;
                };
                app.frame(ui);
            },
            None,
        );
    pump(&mut h, 2);
    let ctx = h.ctx.clone();
    app(&mut h).open(pdf.to_path_buf(), &ctx);
    let t = Instant::now();
    while !app(&mut h).debug_doc().is_some_and(|d| d.loaded)
        && t.elapsed() < Duration::from_secs(20)
    {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    let path = app(&mut h).debug_doc().unwrap().path.clone();
    app(&mut h).debug_session(&path).lock().clear();
    app(&mut h).debug_left_tab(2);
    app(&mut h).debug_right_tab(2);
    pump(&mut h, 2);
    (h, path)
}

/// Type into the AI composer (its message box is the panel's multiline field).
fn type_message(h: &mut H, text: &str) {
    let pos = h
        .query_all_by_role(egui::accesskit::Role::MultilineTextInput)
        .last()
        .expect("the composer's message box")
        .rect()
        .center();
    h.event(egui::Event::PointerMoved(pos));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    }
    h.event(egui::Event::Text(text.into()));
    pump(h, 2);
}

fn press_enter(h: &mut H) {
    for pressed in [true, false] {
        h.event(egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
    }
    pump(h, 3);
}

/// The Queue button (not a "Queued: …" row).
fn click_queue(h: &mut H) {
    // The button's label: the send icon, then the word.
    let pos = h
        .query_by_label("\u{e155}  Queue")
        .expect("Queue shows while the AI works")
        .rect()
        .center();
    h.event(egui::Event::PointerMoved(pos));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    }
    pump(h, 3);
}

fn user_texts(session: &parking_lot::Mutex<takeoff_agent::ChatSession>) -> Vec<String> {
    session
        .lock()
        .messages
        .iter()
        .filter_map(|m| match m {
            Msg::User { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn wait_idle(h: &mut H) {
    let t = Instant::now();
    while app(h).debug_ai_busy() && t.elapsed() < Duration::from_secs(20) {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!app(h).debug_ai_busy(), "the turn ended");
    pump(h, 4);
}

/// A message written while the AI works is queued (Enter or Queue), shows
/// above the composer, and goes out as its own turn when the running one
/// ends without reading it (a CLI channel never reads mid-turn).
#[test]
fn queued_message_goes_out_after_the_turn() {
    let dir = std::env::temp_dir().join(format!("takeoff-ai-queue-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pdf = dir.join("Doors.pdf");
    make_pdf(&pdf, &["A-101", "A-107"]);
    let (port, requests) = model_server();
    let (mut h, path) = queue_setup(port, &pdf);
    let session = app(&mut h).debug_session(&path);

    let asked = "Mark the doors on A-107";
    let tx = app(&mut h).debug_ai_turn(&path, asked);
    session.lock().messages.push(Msg::User {
        text: asked.into(),
        context: None,
        attachments: vec![],
        images: vec![],
    });
    pump(&mut h, 4);
    assert!(has(&h, "Stop"));
    let late = "number 10 is also in wrong place";
    type_message(&mut h, late);
    press_enter(&mut h);
    snap(&mut h, "12-queued");
    assert!(has(&h, &format!("Queued: {late}")), "the queued row shows");
    assert!(has(&h, "Stop"), "Stop stays while it works");
    assert!(app(&mut h).debug_ai_busy());
    assert_eq!(h.query_all_by_label(late).count(), 0, "not in the chat yet");
    let composer = h
        .query_all_by_role(egui::accesskit::Role::MultilineTextInput)
        .last()
        .unwrap()
        .value()
        .unwrap_or_default();
    assert!(composer.is_empty(), "the box cleared: {composer:?}");

    // The turn ends without reading it: it starts a turn of its own.
    tx.send(AgentEvent::TextDelta("Marked 9 doors.".into())).unwrap();
    tx.send(AgentEvent::Done { steps: 1 }).unwrap();
    pump(&mut h, 3);
    assert!(app(&mut h).debug_ai_busy(), "the queued message went out at once");
    assert!(!has(&h, "Queued: "), "the row is gone");
    wait_idle(&mut h);
    snap(&mut h, "13-queued-sent");
    assert_eq!(user_texts(&session), vec![asked.to_string(), late.to_string()]);
    let reqs = requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 1, "one model call for the queued turn");
    let sent = serde_json::to_string(&reqs[0]["messages"]).unwrap();
    assert_eq!(sent.matches(late).count(), 1, "the model got it once");
    assert_eq!(h.query_all_by_label_contains(late).count(), 1, "the chat shows it once");
    assert!(has(&h, "Done."));

    session.lock().clear();
    let _ = std::fs::remove_dir_all(&dir);
}

/// × takes a queued message back; Stop holds the rest (nothing goes out on
/// its own) until the estimator sends it.
#[test]
fn queued_messages_can_be_removed_and_stop_holds_them() {
    let dir = std::env::temp_dir().join(format!("takeoff-ai-queue-stop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pdf = dir.join("Doors.pdf");
    make_pdf(&pdf, &["A-101", "A-107"]);
    let (port, requests) = model_server();
    let (mut h, path) = queue_setup(port, &pdf);
    let session = app(&mut h).debug_session(&path);

    let tx = app(&mut h).debug_ai_turn(&path, "Mark the doors");
    pump(&mut h, 4);
    type_message(&mut h, "first thought");
    click_queue(&mut h);
    type_message(&mut h, "second thought");
    press_enter(&mut h);
    assert_in_order(&h, &["Queued: first thought", "Queued: second thought"]);
    assert!(click(&mut h, "Remove queued message: first thought"));
    assert!(!has(&h, "first thought"), "removed");
    assert!(has(&h, "Queued: second thought"));

    assert!(click(&mut h, "Stop"));
    assert!(
        has(&h, "Held, not sent: second thought"),
        "Stop keeps it, held"
    );
    tx.send(AgentEvent::Done { steps: 1 }).unwrap();
    pump(&mut h, 6);
    assert!(!app(&mut h).debug_ai_busy(), "nothing went out after Stop");
    assert!(has(&h, "Held, not sent: second thought"));
    assert!(requests.lock().unwrap().is_empty());
    assert!(user_texts(&session).is_empty());

    // Send on the held row: it goes now.
    assert!(click(&mut h, "Send queued message: second thought"));
    assert!(!has(&h, "Held, not sent"));
    wait_idle(&mut h);
    assert_eq!(user_texts(&session), vec!["second thought".to_string()]);
    assert_eq!(requests.lock().unwrap().len(), 1);

    session.lock().clear();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Send on a held message right after Stop, while the stopped turn is still
/// winding down: the click waits for that turn to end, then the message goes.
#[test]
fn held_message_sent_while_the_stopped_turn_winds_down() {
    let dir = std::env::temp_dir().join(format!("takeoff-ai-queue-wind-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pdf = dir.join("Doors.pdf");
    make_pdf(&pdf, &["A-101", "A-107"]);
    let (port, requests) = model_server();
    let (mut h, path) = queue_setup(port, &pdf);
    let session = app(&mut h).debug_session(&path);

    let tx = app(&mut h).debug_ai_turn(&path, "Mark the doors");
    pump(&mut h, 4);
    type_message(&mut h, "second thought");
    press_enter(&mut h);
    assert!(click(&mut h, "Stop"));
    assert!(has(&h, "Held, not sent: second thought"));

    // The stopped turn has not ended (no Done from it yet): Send still works.
    assert!(click(&mut h, "Send queued message: second thought"));
    assert!(!has(&h, "Held, not sent"), "it went out");
    wait_idle(&mut h);
    assert_eq!(user_texts(&session), vec!["second thought".to_string()]);
    assert_eq!(requests.lock().unwrap().len(), 1);
    drop(tx);

    session.lock().clear();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The built-in agent reads a queued message between steps: the chat shows
/// it once, after the steps it followed, while running and after.
#[test]
fn queued_message_read_mid_turn_shows_once_in_place() {
    let dir = std::env::temp_dir().join(format!("takeoff-ai-queue-mid-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pdf = dir.join("Doors.pdf");
    make_pdf(&pdf, &["A-101", "A-107"]);
    let (port, requests) = model_server();
    let (mut h, path) = queue_setup(port, &pdf);
    let session = app(&mut h).debug_session(&path);

    let asked = "Mark the doors on A-107";
    let tx = app(&mut h).debug_ai_turn(&path, asked);
    tx.send(AgentEvent::ToolStarted {
        call_id: "q1".into(),
        name: "get_drawing".into(),
        args: json!({}),
    })
    .unwrap();
    pump(&mut h, 4);
    let late = "number 10 is also in wrong place";
    type_message(&mut h, late);
    press_enter(&mut h);
    assert!(has(&h, &format!("Queued: {late}")));

    // The agent finishes the step, then reads the message.
    let read = app(&mut h).debug_ai_read_late();
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].text, late);
    {
        let mut s = session.lock();
        s.messages.push(Msg::User {
            text: asked.into(),
            context: None,
            attachments: vec![],
            images: vec![],
        });
        s.messages.push(Msg::Assistant {
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![call("q1", "get_drawing", json!({}))],
        });
        s.messages.push(tool("q1", "get_drawing", true, "2 pages", None));
        s.messages.push(Msg::User {
            text: late.into(),
            context: None,
            attachments: vec![],
            images: vec![],
        });
    }
    tx.send(AgentEvent::ToolFinished {
        call_id: "q1".into(),
        name: "get_drawing".into(),
        ok: true,
        summary: "2 pages".into(),
        image: None,
    })
    .unwrap();
    tx.send(AgentEvent::Late(read[0].clone())).unwrap();
    tx.send(AgentEvent::TextDelta("Moving number 10.".into()))
        .unwrap();
    pump(&mut h, 6);
    snap(&mut h, "14-read-mid-turn");
    assert!(!has(&h, "Queued: "), "the row is gone once read");
    assert_eq!(h.query_all_by_label_contains(late).count(), 1);
    assert_in_order(&h, &[asked, "drawing's overview", late, "Moving number 10."]);

    session.lock().messages.push(Msg::Assistant {
        text: "Moving number 10.".into(),
        reasoning: String::new(),
        tool_calls: vec![],
    });
    tx.send(AgentEvent::Done { steps: 2 }).unwrap();
    pump(&mut h, 6);
    assert!(!app(&mut h).debug_ai_busy(), "nothing left to send");
    assert!(requests.lock().unwrap().is_empty());
    assert_eq!(h.query_all_by_label_contains(late).count(), 1);
    assert_in_order(&h, &[asked, "drawing's overview", late, "Moving number 10."]);

    session.lock().clear();
    let _ = std::fs::remove_dir_all(&dir);
}
