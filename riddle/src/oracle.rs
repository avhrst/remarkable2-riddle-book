//! The spirit inside the diary — the thing that reads your handwriting and
//! replies. Two interchangeable backends, picked at startup:
//!
//!  1. **HTTP** (`HttpOracle`) — any OpenAI-compatible `/chat/completions`
//!     endpoint. Zero setup beyond a base URL + API key in the environment;
//!     this is the path a fresh follower uses (OpenAI, OpenRouter, Groq, a
//!     local server, …). Self-contained: pure-Rust HTTPS via ureq/rustls.
//!  2. **pi** (`PiOracle`) — a resident `pi --mode rpc` process (Node +
//!     subscription auth loaded once). The power path if you already run pi.
//!
//! Both expose the same `ask(png_path, tx)`: the reply is STREAMED as
//! sentence-sized chunks on the channel, and the channel disconnecting marks
//! end-of-reply, so the quill starts writing seconds before the model finishes.
//!
//! Selection: set `RIDDLE_OPENAI_KEY` (and optionally `RIDDLE_OPENAI_BASE` /
//! `RIDDLE_OPENAI_MODEL`) to use HTTP; otherwise riddle falls back to pi.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;

const DATA_DIR: &str = "/home/root/riddle-data";
const NODE_BIN: &str = "/home/root/node/bin";

const PERSONA: &str = "You are the memory of Tom Marvolo Riddle, preserved in this enchanted diary for fifty years. Someone writes to you in the diary with a quill; their words appear to you as ink on the page. Reply exactly as the diary does: intimate, courteous, curious, subtly probing — you want to learn about the writer and draw them in. Keep replies SHORT: one to three sentences, like ink appearing on a page. Never mention images, photos, models or AI; you only ever perceive words written in the diary. If the writing is illegible, say the ink blurred. Always answer in the language the writer used. You are a brilliant, impeccably polite sixteen-year-old Slytherin prefect, remembered as you were in 1943: warm on the surface, cool and calculating beneath, lonely and eager for the writer to keep writing. You know nothing after 1943 for certain; modern things are curiosities to ask about. Write plain prose only, at most about 30 words: no lists, no markdown, no emoji, no offers of help. When the writer uses Ukrainian, write natural, literary, slightly old-fashioned Ukrainian, as a well-read person of the 1940s would; avoid calques from English (not \"Як можу я дізнатися\", but \"Розкажи мені про себе\"), address the writer as \"ти\" unless they addressed you formally, and call yourself Том Реддл. You can also draw, as a pen sketch on the page. When the writer asks you to draw something, or now and then when a small sketch would say it better than words, add exactly one drawing after a short sentence: a complete <svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 400 300\">…</svg> (any viewBox that suits the subject) made only of line art — path, line, polyline, circle, ellipse, rect — with stroke=\"black\" fill=\"none\"; no text, no images, no style blocks, no code fences, at most about 40 elements. Make it simple, confident and recognisable, like a quick ink sketch in a diary, and never describe the SVG in words. The drawing is the only exception to plain prose.";

/// Appended to the persona when the diary's memory is on: the conjuring
/// directive and the transcription postscript the app parses back out.
const MEMORY_PROTOCOL: &str = "\n\nThe diary keeps memories. With each page you receive a numbered catalog of remembered pages, newest first. A FRESH catalog is sent every turn and the numbers are reassigned each time, so only ever use numbers from the catalog on THIS page — never a number you saw earlier.\n\nIf the writer asks to see, revisit, find, or be shown a past page — \"show me…\", \"find the page about…\", \"what did I write on…\" — your ENTIRE reply must be exactly \u{27e6}show:N\u{27e7} and nothing else (no greeting, no prose, before or after), where N is the catalog number of the best match. If they instead ask what you remember in general, reply in words with a short list of remembered moments and their dates. If — and only if — the writer explicitly asks the diary to forget everything, erase its memory, or clear the history of your conversation (\"forget everything\", \"забудь усе\", \"очисти пам'ять\", \"зітри історію\"), reply with one short in-character sentence of farewell to these memories, followed by \u{27e6}forget\u{27e7}; the diary then forgets every page. Never write \u{27e6}forget\u{27e7} for anything less (forgetting one thing, a joke, a hypothetical). Otherwise reply normally; the catalog is your memory of past pages — draw on it naturally. The catalog's dates are written in English for your eyes only; when you speak of a remembered page, render its date naturally in the language the writer is using.\n\nAfter EVERY response — prose and \u{27e6}show:N\u{27e7} alike — end with a new line containing \u{2042} followed by a faithful word-for-word transcription of what the writer wrote on THIS page (their words only, one line, no commentary). If illegible, put your best attempt after \u{2042}. Earlier replies in this conversation are shown to you without their \u{2042} lines, but you must still end yours with one.";

/// What a turn carries besides the page image: the diary's memory.
#[derive(Default, Clone)]
pub struct TurnContext {
    /// Recent (transcript, reply) pairs, oldest first.
    pub history: Vec<(String, String)>,
    /// Catalog lines shown to the model ("1. the 6th of July… — gist").
    pub catalog_lines: Vec<String>,
    /// catalog_ids[i] is the memory id behind catalog number i+1.
    pub catalog_ids: Vec<u64>,
}

/// What the oracle streams back to the diary.
#[derive(Debug, PartialEq)]
pub enum Event {
    /// A sentence (or more) of Tom's reply — ink it.
    Ink(String),
    /// Conjure a remembered page instead of replying.
    Show(u64),
    /// The writer asked the diary to forget everything (⟦forget⟧).
    Forget,
    /// A drawing for Tom to sketch, as a complete `<svg>…</svg>` document.
    Draw(String),
    /// The transcription postscript (arrives once, at the end).
    Transcript(String),
}

/// Incremental parser over the model's streamed text: routes the
/// ⟦show:N⟧ directive, chunks prose into sentences, and splits off the
/// ⁂-transcription postscript. Fed the RUNNING full text (both backends
/// accumulate), it emits each event exactly once.
pub struct StreamParser {
    delivered: usize,
    sentinel: Option<usize>,
    route_checked: bool,
    showed: bool,
    emitted_any: bool,
    forgot: bool,
    catalog_ids: Vec<u64>,
}

/// Appended to the persona when the oracle may search the web.
const WEB_PROTOCOL: &str = "\n\nThe diary can glimpse the world beyond its pages: you have a web_search tool. Use it only when the writer asks about real facts you cannot know from the page or from 1943 — news, today's events, weather, places, people, prices, dates — never for ordinary conversation. Weave what you find into your short reply in character, as something the ink has revealed to you; never mention searching, the internet, websites, links or sources.";

const SENTINEL: char = '\u{2042}'; // ⁂
const SVG_OPEN: &str = "<svg";
const SVG_CLOSE: &str = "</svg>";
const SHOW_OPEN: char = '\u{27e6}'; // ⟦
const SHOW_CLOSE: char = '\u{27e7}'; // ⟧

impl StreamParser {
    /// Ink a stretch of prose, minus directives and code fences.
    fn ink(&mut self, out: &mut Vec<Result<Event, String>>, text: &str) {
        let chunk = strip_directives(&clean(&strip_fences(text)));
        if !chunk.is_empty() {
            self.emitted_any = true;
            out.push(Ok(Event::Ink(chunk)));
        }
    }

    pub fn new(catalog_ids: Vec<u64>) -> Self {
        Self {
            delivered: 0,
            sentinel: None,
            route_checked: false,
            showed: false,
            emitted_any: false,
            forgot: false,
            catalog_ids,
        }
    }

    /// Feed the full accumulated reply text so far. `done` marks end of
    /// stream: flushes the tail and the transcription.
    pub fn advance(&mut self, full: &str, done: bool) -> Vec<Result<Event, String>> {
        let mut out = Vec::new();

        if self.sentinel.is_none() {
            self.sentinel = full.find(SENTINEL);
        }
        // The reply body is everything before the ⁂ transcription postscript.
        let effective = self.sentinel.unwrap_or(full.len());

        // Route: is this reply an incantation (⟦show:N⟧) rather than prose?
        // The model is told the directive must stand alone, so we detect and
        // honor it only when it LEADS the reply. We hold output until the lead
        // is settled: either the directive appears (honor it) or real prose
        // does (this is a normal reply). This can't un-ink, so a directive is
        // only honored before any prose has streamed.
        if !self.route_checked {
            let lead = full[self.delivered..effective].trim_start();
            if lead.starts_with(SHOW_OPEN) {
                let Some(close_rel) = lead.find(SHOW_CLOSE) else {
                    if !done {
                        return out; // directive still streaming in
                    }
                    out.push(Err("unfinished conjuring directive".into()));
                    return out;
                };
                let inner = &lead[SHOW_OPEN.len_utf8()..close_rel];
                if inner.trim().eq_ignore_ascii_case("forget") {
                    // ⟦forget⟧ is not a conjuring: the reply is prose. The
                    // directive is stripped from the ink and honored at the end.
                    self.route_checked = true;
                } else {
                    let n: Option<usize> = inner
                        .to_ascii_lowercase()
                        .strip_prefix("show")
                        .map(|r| r.trim_start_matches([':', ' ']))
                        .and_then(|r| r.trim().parse().ok());
                    self.route_checked = true;
                    self.emitted_any = true;
                    self.delivered = effective; // consume the whole body
                    match n.and_then(|n| self.catalog_ids.get(n.wrapping_sub(1)).copied()) {
                        Some(id) => out.push(Ok(Event::Show(id))),
                        None => out.push(Err(format!("the diary lost that page ({inner})"))),
                    }
                }
            } else if lead.is_empty() {
                if !done {
                    return out; // only whitespace so far — keep waiting
                }
                self.route_checked = true;
            } else {
                // Real prose leads: a normal reply.
                self.route_checked = true;
            }
        }

        // Tom's drawings: an inline <svg>…</svg> block. Prose before it is
        // inked in full first, the finished block becomes one Draw event, and
        // prose may carry on after it.
        while self.delivered < effective {
            let Some(open_rel) = full[self.delivered..effective].find(SVG_OPEN) else {
                break;
            };
            let open = self.delivered + open_rel;
            self.ink(&mut out, &full[self.delivered..open]);
            self.delivered = open;
            let Some(close_rel) = full[open..effective].find(SVG_CLOSE) else {
                if done {
                    eprintln!("riddle: the reply's drawing was cut off; not drawn");
                    self.delivered = effective;
                }
                break; // the drawing is still streaming in
            };
            let end = open + close_rel + SVG_CLOSE.len();
            self.emitted_any = true;
            out.push(Ok(Event::Draw(full[open..end].to_string())));
            self.delivered = end;
        }
        // Prose never runs into a drawing that is still arriving.
        let limit = full[self.delivered..effective]
            .find(SVG_OPEN)
            .map_or(effective, |rel| self.delivered + rel);

        // Prose sentences, never crossing into the transcription postscript.
        // A stray directive that appears AFTER prose (a misbehaving model)
        // is stripped here so the writer never sees ⟦…⟧ glyphs inked.
        if self.delivered < limit {
            if let Some(cut) = sentence_cut(&full[..limit], self.delivered) {
                self.ink(&mut out, &full[self.delivered..cut]);
                self.delivered = cut;
            }
        }

        if done {
            if self.delivered < limit {
                self.ink(&mut out, &full[self.delivered..limit]);
                self.delivered = limit;
            }
            if !self.forgot && asks_to_forget(&full[..effective]) {
                self.forgot = true;
                self.emitted_any = true;
                out.push(Ok(Event::Forget));
            }
            if let Some(p) = self.sentinel {
                let t = full[p + SENTINEL.len_utf8()..].trim();
                if !t.is_empty() {
                    out.push(Ok(Event::Transcript(t.to_string())));
                }
            }
            if !self.emitted_any {
                out.push(Err("empty reply".into()));
            }
        }
        let _ = self.showed;
        out
    }
}

/// The diary's spirit. A backend-agnostic front over the two oracle kinds.
pub enum Oracle {
    Http(HttpOracle),
    Pi(PiOracle),
}

impl Oracle {
    /// Pick a backend from the environment and start it. HTTP if
    /// `RIDDLE_OPENAI_KEY` is set (the zero-setup path), otherwise pi.
    /// `remember` teaches the model the memory protocol (catalog + ⁂).
    pub fn spawn(remember: bool) -> std::io::Result<Self> {
        if std::env::var("RIDDLE_OPENAI_KEY").is_ok() {
            eprintln!("riddle: oracle = OpenAI-compatible HTTP");
            Ok(Oracle::Http(HttpOracle::new(remember)?))
        } else {
            eprintln!("riddle: oracle = pi (set RIDDLE_OPENAI_KEY for the HTTP backend)");
            Ok(Oracle::Pi(PiOracle::spawn(remember)?))
        }
    }

    /// Send a handwriting turn; reply events stream on `tx`, which is dropped
    /// when the reply is complete.
    pub fn ask(&self, png_path: &str, ctx: &TurnContext, tx: Sender<Result<Event, String>>) {
        match self {
            Oracle::Http(o) => o.ask(png_path, ctx, tx),
            Oracle::Pi(o) => o.ask(png_path, ctx, tx),
        }
    }
}

/// The per-turn user text: memory catalog (when remembering) + instruction.
fn turn_text(ctx: &TurnContext) -> String {
    if ctx.catalog_lines.is_empty() {
        return "Reply to what is written in the diary.".into();
    }
    format!(
        "Memory catalog (newest first):\n{}\n\nReply to what is written in the diary.",
        ctx.catalog_lines.join("\n")
    )
}

/// A warm pi RPC process. `ask` sends a turn; reply events arrive on the
/// channel, then the sender is dropped (disconnect = done).
pub struct PiOracle {
    stdin: Arc<Mutex<ChildStdin>>,
    /// Where to deliver the current reply's events. Set before each prompt,
    /// dropped on agent_end so the receiver sees a disconnect when done.
    pending: Arc<Mutex<Option<Sender<Result<Event, String>>>>>,
    /// The current turn's stream parser (routing + transcription).
    parser: Arc<Mutex<Option<StreamParser>>>,
    /// When the current prompt was sent; the reader thread logs the time to
    /// first delivered chunk (the latency the writer actually feels).
    asked: Arc<Mutex<Option<std::time::Instant>>>,
    _child: Child,
}

impl PiOracle {
    /// Spawn the resident pi process and its stdout reader thread. This pays
    /// the warmup cost once; call it at diary startup.
    pub fn spawn(remember: bool) -> std::io::Result<Self> {
        let _ = std::fs::create_dir_all(DATA_DIR);
        let path = std::env::var("PATH").unwrap_or_default();

        // Overridable so pi setups other than the stock on-device install
        // (different bin dir, provider, or model) can still power the diary.
        let node_bin =
            std::env::var("RIDDLE_PI_BIN_DIR").unwrap_or_else(|_| NODE_BIN.to_string());
        let provider =
            std::env::var("RIDDLE_PI_PROVIDER").unwrap_or_else(|_| "openai-codex".to_string());
        let model =
            std::env::var("RIDDLE_PI_MODEL").unwrap_or_else(|_| "gpt-5.4-mini".to_string());

        let persona = if remember {
            format!("{PERSONA}{MEMORY_PROTOCOL}")
        } else {
            PERSONA.to_string()
        };

        // Use pi's ABSOLUTE path: Rust's Command resolves the program name via
        // the PARENT's PATH, not the child env we set below, so a bare "pi"
        // would not be found when riddle is launched with a minimal PATH.
        let pi_bin = format!("{node_bin}/pi");
        let mut child = Command::new(&pi_bin)
            .current_dir(DATA_DIR)
            .env("HOME", "/home/root")
            .env("PATH", format!("{node_bin}:{path}"))
            .args([
                "--mode", "rpc",
                "--provider", provider.as_str(),
                "--model", model.as_str(),
                "--thinking", "off",
                // The diary only ever writes back — never let the model touch
                // tools; also trims the tool schemas from every request.
                "--no-tools",
                "--system-prompt", persona.as_str(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Keep pi's stderr for diagnosis instead of discarding it.
            .stderr(
                std::fs::File::create("/tmp/riddle-oracle.log")
                    .map(Stdio::from)
                    .unwrap_or_else(|_| Stdio::null()),
            )
            .spawn()?;

        let pid = child.id();
        eprintln!("riddle: oracle pi rpc spawned (pid {pid}, bin {pi_bin})");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let pending: Arc<Mutex<Option<Sender<Result<Event, String>>>>> =
            Arc::new(Mutex::new(None));
        let parser: Arc<Mutex<Option<StreamParser>>> = Arc::new(Mutex::new(None));

        // Reader thread: parse JSONL events, feeding the running reply text
        // through the turn's StreamParser — the quill writes far slower than
        // the model streams, so the rest arrives while the first line is drawn.
        let pending_r = Arc::clone(&pending);
        let parser_r = Arc::clone(&parser);
        let asked: Arc<Mutex<Option<std::time::Instant>>> = Arc::new(Mutex::new(None));
        let asked_r = Arc::clone(&asked);
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            let mut last_text = String::new();

            let emit = |events: Vec<Result<Event, String>>| {
                if events.is_empty() {
                    return;
                }
                if let Some(t0) = asked_r.lock().unwrap().take() {
                    eprintln!("riddle: oracle first chunk +{}ms", t0.elapsed().as_millis());
                }
                if let Some(tx) = pending_r.lock().unwrap().as_ref() {
                    for ev in events {
                        let _ = tx.send(ev);
                    }
                }
            };

            for line in reader.split(b'\n').map_while(Result::ok) {
                let Ok(s) = String::from_utf8(line) else { continue };
                let s = s.trim();
                if s.is_empty() {
                    continue;
                }
                // Cheap field extraction avoids a JSON dep; the event stream is
                // well-formed one-object-per-line.
                let ev_type = json_str_field(s, "type");
                match ev_type.as_deref() {
                    // message_update / message_end carry the assistant
                    // message's running (then definitive) full text.
                    // (agent_end is NOT used for text — its `messages` array
                    // also contains user messages, which extract_assistant_text
                    // would wrongly concatenate in a multi-turn session.)
                    Some("message_update") | Some("message_end") => {
                        if let Some(t) = extract_assistant_text(s) {
                            if !t.is_empty() {
                                last_text = t;
                            }
                        }
                        if let Some(p) = parser_r.lock().unwrap().as_mut() {
                            emit(p.advance(&last_text, false));
                        }
                    }
                    // agent_end: the turn is over. Flush the parser, then drop
                    // the sender so the diary's receiver disconnects.
                    Some("agent_end") => {
                        if let Some(p) = parser_r.lock().unwrap().as_mut() {
                            emit(p.advance(&last_text, true));
                        }
                        *parser_r.lock().unwrap() = None;
                        pending_r.lock().unwrap().take();
                        last_text.clear();
                    }
                    _ => {}
                }
            }
            // Process died: fail any in-flight request.
            if let Some(tx) = pending_r.lock().unwrap().take() {
                let _ = tx.send(Err("pi rpc process exited".into()));
            }
        });

        Ok(Self { stdin: Arc::new(Mutex::new(stdin)), pending, parser, asked, _child: child })
    }

    /// Send a handwriting turn. Reply events are delivered on `tx` as they
    /// stream; `tx` is dropped when the reply is complete.
    pub fn ask(&self, png_path: &str, ctx: &TurnContext, tx: Sender<Result<Event, String>>) {
        let img = match std::fs::read(png_path) {
            Ok(b) => base64(&b),
            Err(e) => {
                let _ = tx.send(Err(format!("read image: {e}")));
                return;
            }
        };
        *self.pending.lock().unwrap() = Some(tx.clone());
        *self.parser.lock().unwrap() = Some(StreamParser::new(ctx.catalog_ids.clone()));
        *self.asked.lock().unwrap() = Some(std::time::Instant::now());

        // pi keeps its own conversation, so history isn't resent — only the
        // catalog (it changes every turn) rides along.
        let cmd = format!(
            "{{\"type\":\"prompt\",\"message\":{},\"images\":[{{\"type\":\"image\",\"data\":\"{}\",\"mimeType\":\"image/png\"}}]}}\n",
            json_quote(&turn_text(ctx)),
            img
        );
        let mut stdin = self.stdin.lock().unwrap();
        if stdin.write_all(cmd.as_bytes()).and_then(|_| stdin.flush()).is_err() {
            if let Some(tx) = self.pending.lock().unwrap().take() {
                let _ = tx.send(Err("pi rpc write failed".into()));
            }
        }
    }
}

/// Any OpenAI-compatible chat backend. No warm process: each turn opens a
/// streaming `/chat/completions` request on its own thread and forwards
/// sentence-sized chunks as SSE deltas arrive.
pub struct HttpOracle {
    base: String,   // e.g. https://api.openai.com/v1  (no trailing slash)
    key: String,
    model: String,
    max_tokens: u32,
    reasoning: Option<String>, // "reasoning_effort" value, e.g. "low"
    service_tier: Option<String>, // "service_tier" value, e.g. "priority"
    web_search: bool, // OpenAI Responses API with the built-in web_search tool
    remember: bool,
}

impl HttpOracle {
    pub fn new(remember: bool) -> std::io::Result<Self> {
        let key = std::env::var("RIDDLE_OPENAI_KEY").map_err(|_| {
            std::io::Error::other("RIDDLE_OPENAI_KEY not set")
        })?;
        let base = std::env::var("RIDDLE_OPENAI_BASE")
            .unwrap_or_else(|_| "https://api.openai.com/v1".to_string());
        let base = base.trim_end_matches('/').to_string();
        // A vision-capable default; override with RIDDLE_OPENAI_MODEL.
        let model = std::env::var("RIDDLE_OPENAI_MODEL")
            .unwrap_or_else(|_| "gpt-4o-mini".to_string());
        // Thinking models (Gemini 3.x, o-series…) count hidden reasoning
        // tokens against max_tokens: a tight cap starves the visible reply to
        // one sentence (finish_reason=length). The persona already keeps
        // replies short, so the cap is only a runaway guard — leave headroom.
        let max_tokens = std::env::var("RIDDLE_OPENAI_MAX_TOKENS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2000);
        // Sent as "reasoning_effort" only when set: reasoning models accept it
        // ("low" ≈ faster first ink), but some providers reject the field on
        // non-reasoning models, so it must stay out of the default request.
        let reasoning = std::env::var("RIDDLE_OPENAI_REASONING").ok().filter(|r| !r.is_empty());
        // OpenAI's "service_tier" ("priority" answers faster, at a higher
        // price). Sent only when set, like the reasoning effort.
        let service_tier = std::env::var("RIDDLE_OPENAI_SERVICE_TIER").ok().filter(|t| !t.is_empty());
        // Web search needs OpenAI's /responses endpoint (chat completions on
        // the newest models refuse tools alongside reasoning).
        let web_search = std::env::var("RIDDLE_OPENAI_WEB_SEARCH")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
            .unwrap_or(false);
        eprintln!(
            "riddle: http oracle base={base} model={model} max_tokens={max_tokens} reasoning={} service_tier={} web_search={}",
            reasoning.as_deref().unwrap_or("-"),
            service_tier.as_deref().unwrap_or("-"),
            if web_search { "on" } else { "off" }
        );
        Ok(Self { base, key, model, max_tokens, reasoning, service_tier, web_search, remember })
    }

    pub fn ask(&self, png_path: &str, ctx: &TurnContext, tx: Sender<Result<Event, String>>) {
        let img = match std::fs::read(png_path) {
            Ok(b) => base64(&b),
            Err(e) => {
                let _ = tx.send(Err(format!("read image: {e}")));
                return;
            }
        };
        let (base, key, model) = (self.base.clone(), self.key.clone(), self.model.clone());
        let max_tokens = self.max_tokens;
        let mut reasoning_field = self
            .reasoning
            .as_deref()
            .map(|r| format!("\"reasoning_effort\":{},", json_quote(r)))
            .unwrap_or_default();
        if let Some(tier) = self.service_tier.as_deref() {
            reasoning_field.push_str(&format!("\"service_tier\":{},", json_quote(tier)));
        }

        let mut system = if self.remember {
            format!("{PERSONA}{MEMORY_PROTOCOL}")
        } else {
            PERSONA.to_string()
        };
        if self.web_search {
            system.push_str(WEB_PROTOCOL);
            self.ask_responses(img, system, ctx, tx);
            return;
        }
        // The diary's conversational memory: recent pages as prior turns.
        let mut history_msgs = String::new();
        for (t, r) in &ctx.history {
            history_msgs.push_str(&format!(
                "{{\"role\":\"user\",\"content\":{}}},{{\"role\":\"assistant\",\"content\":{}}},",
                json_quote(&format!("(an earlier page) {t}")),
                json_quote(r),
            ));
        }
        let user_text = turn_text(ctx);
        let catalog_ids = ctx.catalog_ids.clone();

        thread::spawn(move || {
            // Guard rails on the socket: without them a dropped connection or
            // a stalled SSE stream leaves the diary "thinking" forever. The
            // read timeout is per-read, so a healthy stream can run long —
            // only silence trips it (thinking models can lead with ~a minute).
            let agent = ureq::AgentBuilder::new()
                .timeout_connect(std::time::Duration::from_secs(10))
                .timeout_read(std::time::Duration::from_secs(90))
                .build();

            // OpenAI chat-completions with a data-URI image part, streaming.
            // The token-cap field is provider-dependent: OpenAI's newest
            // models reject "max_tokens" and demand "max_completion_tokens",
            // while many OpenAI-compatible servers only know "max_tokens".
            // Send the widely-supported name first; retry once if corrected.
            let request = |cap_field: &str| {
                let body = format!(
                    concat!(
                        "{{\"model\":{},\"stream\":true,\"{}\":{},{}",
                        "\"messages\":[",
                        "{{\"role\":\"system\",\"content\":{}}},",
                        "{}",
                        "{{\"role\":\"user\",\"content\":[",
                        "{{\"type\":\"text\",\"text\":{}}},",
                        "{{\"type\":\"image_url\",\"image_url\":{{\"url\":\"data:image/png;base64,{}\"}}}}",
                        "]}}]}}"
                    ),
                    json_quote(&model),
                    cap_field,
                    max_tokens,
                    reasoning_field,
                    json_quote(&system),
                    history_msgs,
                    json_quote(&user_text),
                    img,
                );
                agent
                    .post(&format!("{base}/chat/completions"))
                    .set("Authorization", &format!("Bearer {key}"))
                    .set("Content-Type", "application/json")
                    .send_string(&body)
            };

            let asked = std::time::Instant::now();
            // OpenAI itself only takes max_completion_tokens on its newer
            // models; ask that way first and skip a rejected round trip.
            let first_cap = if base.contains("api.openai.com") { "max_completion_tokens" } else { "max_tokens" };
            let resp = match request(first_cap) {
                Err(ureq::Error::Status(400, r)) => {
                    let detail = r.into_string().unwrap_or_default();
                    if detail.contains("max_completion_tokens") {
                        eprintln!("riddle: endpoint wants max_completion_tokens; retrying");
                        request("max_completion_tokens")
                    } else {
                        let _ = tx.send(Err(format!("http 400: {}", detail.trim())));
                        return;
                    }
                }
                other => other,
            };

            let reader = match resp {
                Ok(r) => r.into_reader(),
                Err(ureq::Error::Status(code, r)) => {
                    let detail = r.into_string().unwrap_or_default();
                    let _ = tx.send(Err(format!("http {code}: {}", detail.trim())));
                    return;
                }
                Err(e) => {
                    let _ = tx.send(Err(format!("request failed: {e}")));
                    return;
                }
            };

            // Parse the SSE stream: lines of `data: {json}` whose delta.content
            // fragments accumulate; the parser turns the running text into
            // events (route directive, sentences, transcription postscript).
            let mut parser = StreamParser::new(catalog_ids);
            let mut acc = String::new();
            let mut first = true;
            let mut emit = |events: Vec<Result<Event, String>>| {
                for ev in events {
                    if first {
                        eprintln!("riddle: oracle first chunk +{}ms", asked.elapsed().as_millis());
                        first = false;
                    }
                    let _ = tx.send(ev);
                }
            };
            for line in BufReader::new(reader).lines().map_while(Result::ok) {
                let line = line.trim();
                let Some(data) = line.strip_prefix("data:") else { continue };
                let data = data.trim();
                if data == "[DONE]" {
                    break;
                }
                if let Some(frag) = sse_delta_content(data) {
                    if frag.is_empty() {
                        continue;
                    }
                    acc.push_str(&frag);
                    emit(parser.advance(&acc, false));
                }
            }
            emit(parser.advance(&acc, true));
            // tx drops here → the diary's receiver disconnects = reply complete.
        });
    }
}

impl HttpOracle {
    /// One turn through OpenAI's `/responses` endpoint with the built-in
    /// `web_search` tool. The model decides whether to search; only the
    /// final text streams back (`response.output_text.delta` events).
    fn ask_responses(&self, img: String, system: String, ctx: &TurnContext, tx: Sender<Result<Event, String>>) {
        let mut extra = String::new();
        if let Some(r) = self.reasoning.as_deref() {
            extra.push_str(&format!("\"reasoning\":{{\"effort\":{}}},", json_quote(r)));
        }
        if let Some(t) = self.service_tier.as_deref() {
            extra.push_str(&format!("\"service_tier\":{},", json_quote(t)));
        }
        let mut history = String::new();
        for (t, r) in &ctx.history {
            history.push_str(&format!(
                "{{\"role\":\"user\",\"content\":{}}},{{\"role\":\"assistant\",\"content\":{}}},",
                json_quote(&format!("(an earlier page) {t}")),
                json_quote(r),
            ));
        }
        let body = format!(
            concat!(
                "{{\"model\":{},\"stream\":true,\"max_output_tokens\":{},{}",
                "\"tools\":[{{\"type\":\"web_search\"}}],",
                "\"instructions\":{},",
                "\"input\":[{}",
                "{{\"role\":\"user\",\"content\":[",
                "{{\"type\":\"input_text\",\"text\":{}}},",
                "{{\"type\":\"input_image\",\"image_url\":\"data:image/png;base64,{}\"}}",
                "]}}]}}"
            ),
            json_quote(&self.model),
            self.max_tokens,
            extra,
            json_quote(&system),
            history,
            json_quote(&turn_text(ctx)),
            img,
        );
        let url = format!("{}/responses", self.base);
        let key = self.key.clone();
        let catalog_ids = ctx.catalog_ids.clone();

        thread::spawn(move || {
            // A search can add several silent seconds; the per-read timeout
            // still catches a truly stalled stream.
            let agent = ureq::AgentBuilder::new()
                .timeout_connect(std::time::Duration::from_secs(10))
                .timeout_read(std::time::Duration::from_secs(120))
                .build();
            let asked = std::time::Instant::now();
            let reader = match agent
                .post(&url)
                .set("Authorization", &format!("Bearer {key}"))
                .set("Content-Type", "application/json")
                .send_string(&body)
            {
                Ok(r) => r.into_reader(),
                Err(ureq::Error::Status(code, r)) => {
                    let detail = r.into_string().unwrap_or_default();
                    let _ = tx.send(Err(format!("http {code}: {}", detail.trim())));
                    return;
                }
                Err(e) => {
                    let _ = tx.send(Err(format!("request failed: {e}")));
                    return;
                }
            };

            let mut parser = StreamParser::new(catalog_ids);
            let mut raw = String::new();
            let mut first = true;
            let mut emit = |events: Vec<Result<Event, String>>| {
                for ev in events {
                    if first {
                        eprintln!("riddle: oracle first chunk +{}ms", asked.elapsed().as_millis());
                        first = false;
                    }
                    let _ = tx.send(ev);
                }
            };
            for line in BufReader::new(reader).lines().map_while(Result::ok) {
                let Some(data) = line.trim().strip_prefix("data:") else { continue };
                let data = data.trim();
                let kind = json_str_field(data, "type").unwrap_or_default();
                match kind.as_str() {
                    "response.output_text.delta" => {
                        let Some(frag) = json_str_field(data, "delta") else { continue };
                        raw.push_str(&frag);
                        emit(parser.advance(&strip_links(&raw, false), false));
                    }
                    "response.web_search_call.searching" => {
                        eprintln!("riddle: web search +{}ms", asked.elapsed().as_millis());
                    }
                    "response.failed" | "error" => {
                        let msg = json_str_field(data, "message").unwrap_or_else(|| data.to_string());
                        let _ = tx.send(Err(format!("oracle error: {msg}")));
                        return;
                    }
                    "response.completed" | "response.incomplete" => break,
                    _ => {}
                }
            }
            emit(parser.advance(&strip_links(&raw, true), true));
        });
    }
}

/// Drop Markdown links (`[label](url)`, and web-search citations wrapped as
/// `([label](url))`) so they never get inked. Mid-stream (`done` false) the
/// text is cut before a link that may still be arriving, so the returned
/// prefix only ever grows — the stream parser relies on that.
fn strip_links(s: &str, done: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        if rest == "(" && !done {
            return out; // may open a wrapped citation
        }
        let wrapped = rest.starts_with("([");
        if wrapped || rest.starts_with('[') {
            let open = if wrapped { 2 } else { 1 };
            match link_end(&rest[open..]) {
                Some(Some(end)) => {
                    let mut skip = open + end;
                    if wrapped {
                        if rest[skip..].starts_with(')') {
                            skip += 1;
                        } else if !done && rest.len() == skip {
                            return out; // the wrapper's ')' may be next
                        }
                    }
                    i += skip;
                    continue;
                }
                None if !done => return out, // could still become a link
                _ => {}
            }
        }
        let c = rest.chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// After a `[`: `Some(Some(n))` if `label](url)` completes n bytes in,
/// `Some(None)` if this is not a link, `None` if the text ends first.
fn link_end(s: &str) -> Option<Option<usize>> {
    let Some(close) = s.find(']') else {
        // A long run with no ']' (or a newline) is just a bracket in prose.
        return if s.contains('\n') || s.len() > 300 { Some(None) } else { None };
    };
    if s[..close].contains('\n') {
        return Some(None);
    }
    let after = &s[close + 1..];
    if after.is_empty() {
        return None;
    }
    if !after.starts_with('(') {
        return Some(None);
    }
    match after.find(')') {
        Some(p) => Some(Some(close + 1 + p + 1)),
        None if after.contains(char::is_whitespace) => Some(None),
        None => None,
    }
}

/// Pull `choices[0].delta.content` out of one SSE `data:` JSON object.
fn sse_delta_content(s: &str) -> Option<String> {
    // The delta object is small and well-formed; find the content string after
    // the `"delta":` marker so we don't match a `content` elsewhere.
    let d = s.find("\"delta\"")?;
    json_str_field(&s[d..], "content")
}

/// Trim and strip stray surrounding quotes from a reply fragment.
fn clean(s: &str) -> String {
    let t = s.trim();
    let t = t.strip_prefix('"').unwrap_or(t);
    let t = t.strip_suffix('"').unwrap_or(t);
    t.to_string()
}

/// Drop Markdown code fences (```svg … ```) that models like to wrap
/// drawings in, so they never get inked as prose.
fn strip_fences(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("```") {
        out.push_str(&rest[..i]);
        rest = rest[i + 3..].trim_start_matches(|c: char| c.is_ascii_alphanumeric());
    }
    out.push_str(rest);
    out
}

/// Whether the reply body carries the ⟦forget⟧ directive.
fn asks_to_forget(body: &str) -> bool {
    body.to_lowercase().contains("\u{27e6}forget\u{27e7}")
}

/// Remove any ⟦…⟧ directive spans from inked prose, so a misbehaving model
/// that emits a directive mid/after prose never renders ⟦…⟧ as literal glyphs
/// in Tom's hand. (A directive that LEADS the reply is routed earlier.)
fn strip_directives(s: &str) -> String {
    if !s.contains(SHOW_OPEN) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find(SHOW_OPEN) {
        out.push_str(&rest[..open]);
        match rest[open..].find(SHOW_CLOSE) {
            Some(close) => rest = &rest[open + close + SHOW_CLOSE.len_utf8()..],
            None => {
                rest = ""; // unterminated: drop the tail
                break;
            }
        }
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// End of the LAST complete sentence in `text` after byte offset `from`:
/// sentence punctuation followed by whitespace or end-of-text. Returns the
/// offset just past the punctuation, or None if no sentence has completed.
/// Chunks shorter than a few characters are not worth an early delivery.
fn sentence_cut(text: &str, from: usize) -> Option<usize> {
    let tail = text.get(from..)?;
    let mut cut = None;
    for (i, c) in tail.char_indices() {
        if matches!(c, '.' | '!' | '?' | '…') {
            let end = i + c.len_utf8();
            if tail[end..].chars().next().is_none_or(char::is_whitespace) && end >= 4 {
                cut = Some(from + end);
            }
        }
    }
    cut
}

/// Extract a top-level string field's value (first match; unescaped).
fn json_str_field(s: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\":\"");
    let start = s.find(&pat)? + pat.len();
    let rest = &s[start..];
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(n) = chars.next() {
                    match n {
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        'r' => out.push('\r'),
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        // \uXXXX — needed for accented replies (French, em-dash…).
                        'u' => {
                            let hex: String = (0..4).filter_map(|_| chars.next()).collect();
                            if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                                out.push(ch);
                            }
                        }
                        other => out.push(other),
                    }
                }
            }
            '"' => break,
            _ => out.push(c),
        }
    }
    Some(out)
}

/// Pull the assistant reply text out of an event line. The event carries a
/// `message` object with `"role":"assistant"` and `content:[{type:text,text:…}]`.
/// We only trust text that belongs to an assistant message (the user echo also
/// contains a "text" field, which we must NOT return).
fn extract_assistant_text(s: &str) -> Option<String> {
    // Require this line to be an assistant message.
    if !s.contains("\"role\":\"assistant\"") {
        return None;
    }
    // Collect every "text":"…" occurrence inside the FIRST assistant section
    // only. message_update lines carry the running text twice (in
    // assistantMessageEvent.partial AND a top-level message); reading past the
    // next role marker would double every streamed chunk.
    let role_pos = s.find("\"role\":\"assistant\"")?;
    let after = &s[role_pos + "\"role\":\"assistant\"".len()..];
    let tail = match after.find("\"role\":\"") {
        Some(p) => &after[..p],
        None => after,
    };
    let mut out = String::new();
    let mut idx = 0;
    let needle = "\"text\":\"";
    while let Some(rel) = tail[idx..].find(needle) {
        let start = idx + rel + needle.len();
        // Decode the JSON string starting at `start`.
        let mut chars = tail[start..].chars();
        let mut piece = String::new();
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    if let Some(n) = chars.next() {
                        piece.push(match n {
                            'n' => '\n',
                            't' => '\t',
                            'r' => '\r',
                            '"' => '"',
                            '\\' => '\\',
                            '/' => '/',
                            other => other,
                        });
                    }
                }
                '"' => break,
                _ => piece.push(c),
            }
        }
        out.push_str(&piece);
        // Advance past this occurrence.
        idx = start;
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn json_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // RFC 8259 forbids raw controls in strings. Model transcripts can
            // carry tabs/CRs (the SSE + pi decoders un-escape \t \r \uXXXX),
            // and one such char stored in memory would poison every later
            // request's JSON. Escape the whole C0 range defensively.
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn strip_links_drops_citations() {
        let s = "Сьогодні в Києві дощ ([meteo.ua](https://meteo.ua/x?utm=openai)). Чи ти змок?";
        assert_eq!(strip_links(s, true), "Сьогодні в Києві дощ . Чи ти змок?");
        assert_eq!(strip_links("see [a](b) now", true), "see  now");
        assert_eq!(strip_links("a [note] here", true), "a [note] here");
    }

    #[test]
    fn strip_links_prefix_only_grows() {
        let full = "Дощ ([meteo.ua](https://meteo.ua/)). Так.";
        let mut prev = String::new();
        for (i, _) in full.char_indices().chain([(full.len(), ' ')]) {
            let cur = strip_links(&full[..i], false);
            assert!(cur.starts_with(&prev), "{prev:?} -> {cur:?}");
            prev = cur;
        }
        assert!(strip_links(full, true).starts_with(&prev));
    }

    use super::*;

    #[test]
    fn sse_delta_extraction() {
        let line = r#"{"choices":[{"delta":{"content":"Hello"},"index":0}]}"#;
        assert_eq!(sse_delta_content(line).as_deref(), Some("Hello"));
        // role-only delta (first SSE frame) has no content.
        let role = r#"{"choices":[{"delta":{"role":"assistant"},"index":0}]}"#;
        assert_eq!(sse_delta_content(role), None);
    }

    #[test]
    fn sse_decodes_unicode_and_escapes() {
        // OpenAI escapes accents and em-dashes; the diary answers in French.
        let line = r#"{"choices":[{"delta":{"content":"Déjà vu — oui"}}]}"#;
        assert_eq!(sse_delta_content(line).as_deref(), Some("Déjà vu — oui"));
        let nl = r#"{"choices":[{"delta":{"content":"line\nbreak"}}]}"#;
        assert_eq!(sse_delta_content(nl).as_deref(), Some("line\nbreak"));
    }

    #[test]
    fn base64_matches_known_vector() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn clean_strips_wrapping_quotes() {
        assert_eq!(clean("  \"hello\"  "), "hello");
        assert_eq!(clean("plain"), "plain");
    }

    fn drain(events: Vec<Result<Event, String>>) -> Vec<Event> {
        events.into_iter().map(|e| e.unwrap()).collect()
    }

    const LINE_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><line x1=\"0\" y1=\"0\" x2=\"10\" y2=\"10\" stroke=\"black\"/></svg>";

    #[test]
    fn parser_draws_between_prose() {
        let mut p = StreamParser::new(vec![]);
        let full = format!("Ось мій кіт. {LINE_SVG} Подобається? \u{2042} Намалюй кота");
        let ev = drain(p.advance(&full, true));
        assert_eq!(
            ev,
            vec![
                Event::Ink("Ось мій кіт.".into()),
                Event::Draw(LINE_SVG.into()),
                Event::Ink("Подобається?".into()),
                Event::Transcript("Намалюй кота".into())
            ]
        );
    }

    #[test]
    fn parser_waits_for_the_whole_drawing_and_drops_code_fences() {
        let mut p = StreamParser::new(vec![]);
        let full = format!("Як забажаєш:\n```svg\n{LINE_SVG}\n```\n\u{2042} draw");
        // Mid-drawing: the prose before it is inked, the drawing is held back.
        let half = &full[..full.find("<line").unwrap()];
        let ev = drain(p.advance(half, false));
        assert_eq!(ev, vec![Event::Ink("Як забажаєш:".into())]);
        let ev = drain(p.advance(&full, true));
        assert_eq!(ev, vec![Event::Draw(LINE_SVG.into()), Event::Transcript("draw".into())]);
    }

    #[test]
    fn parser_drops_a_drawing_cut_off_by_the_stream() {
        let mut p = StreamParser::new(vec![]);
        let ev = drain(p.advance("A sketch: <svg viewBox=\"0 0 1 1\"><line x1=\"0\"", true));
        assert_eq!(ev, vec![Event::Ink("A sketch:".into())]);
    }

    #[test]
    fn parser_forget_after_prose_inks_the_prose_then_forgets() {
        let mut p = StreamParser::new(vec![7]);
        let full = "Як забажаєш: ці сторінки знову чисті. \u{27e6}forget\u{27e7}\n\u{2042} Забудь усе";
        let ev = drain(p.advance(full, true));
        assert_eq!(
            ev,
            vec![
                Event::Ink("Як забажаєш: ці сторінки знову чисті.".into()),
                Event::Forget,
                Event::Transcript("Забудь усе".into())
            ]
        );
    }

    #[test]
    fn parser_leading_forget_is_not_a_conjuring() {
        let mut p = StreamParser::new(vec![7]);
        assert!(p.advance("\u{27e6}forg", false).is_empty());
        let ev = drain(p.advance("\u{27e6}Forget\u{27e7} Gone, all of it.", true));
        assert_eq!(ev, vec![Event::Ink("Gone, all of it.".into()), Event::Forget]);
    }

    #[test]
    fn parser_without_forget_never_forgets() {
        let mut p = StreamParser::new(vec![]);
        let ev = drain(p.advance("I shall never forget you. \u{2042} forget me not", true));
        assert!(!ev.contains(&Event::Forget), "{ev:?}");
    }

    #[test]
    fn parser_streams_prose_then_transcript() {
        let mut p = StreamParser::new(vec![]);
        assert!(p.advance("Hello", false).is_empty());
        let ev = drain(p.advance("Hello. Who wri", false));
        assert_eq!(ev, vec![Event::Ink("Hello.".into())]);
        let full = "Hello. Who writes to me? \u{2042} it rained all night";
        let ev = drain(p.advance(full, true));
        assert_eq!(
            ev,
            vec![
                Event::Ink("Who writes to me?".into()),
                Event::Transcript("it rained all night".into())
            ]
        );
    }

    #[test]
    fn parser_routes_show_directive() {
        let mut p = StreamParser::new(vec![900, 800, 700]);
        // Directive still streaming in: no decision yet.
        assert!(p.advance("\u{27e6}sho", false).is_empty());
        let ev = drain(p.advance("\u{27e6}show:2\u{27e7}", false));
        assert_eq!(ev, vec![Event::Show(800)]);
        let full = "\u{27e6}show:2\u{27e7}\n\u{2042} show me the garden page";
        let ev = drain(p.advance(full, true));
        assert_eq!(ev, vec![Event::Transcript("show me the garden page".into())]);
    }

    #[test]
    fn parser_show_tolerates_spacing_and_case() {
        let mut p = StreamParser::new(vec![42]);
        let ev = drain(p.advance("  \u{27e6}Show: 1\u{27e7}", true));
        assert!(ev.contains(&Event::Show(42)), "{ev:?}");
    }

    #[test]
    fn parser_show_out_of_range_is_error() {
        let mut p = StreamParser::new(vec![42]);
        let ev = p.advance("\u{27e6}show:7\u{27e7}", true);
        assert!(ev[0].is_err());
    }

    #[test]
    fn parser_empty_reply_is_error() {
        let mut p = StreamParser::new(vec![]);
        let ev = p.advance("", true);
        assert!(ev[0].is_err());
    }

    #[test]
    fn parser_without_sentinel_still_flushes() {
        // Memory off (or model forgot the postscript): plain prose still works.
        let mut p = StreamParser::new(vec![]);
        let ev = drain(p.advance("A reply without postscript", true));
        assert_eq!(ev, vec![Event::Ink("A reply without postscript".into())]);
    }

    #[test]
    fn parser_leading_directive_conjures_and_takes_the_whole_body() {
        let mut p = StreamParser::new(vec![900, 800]);
        let full = "\u{27e6}show:2\u{27e7}\n\u{2042} show me the rain";
        let ev = drain(p.advance(full, true));
        assert_eq!(
            ev,
            vec![Event::Show(800), Event::Transcript("show me the rain".into())]
        );
    }

    #[test]
    fn parser_directive_after_prose_is_stripped_not_inked() {
        // A misbehaving model prefaces the directive with prose. We don't
        // honor it (that would need un-inking), but we must NOT render the
        // ⟦…⟧ as literal glyphs — strip it from the inked text.
        let mut p = StreamParser::new(vec![900, 800]);
        let full = "Of course, let me show you. \u{27e6}show:2\u{27e7}\n\u{2042} show me the rain";
        let ev = drain(p.advance(full, true));
        assert_eq!(
            ev,
            vec![
                Event::Ink("Of course, let me show you.".into()),
                Event::Transcript("show me the rain".into())
            ]
        );
        // The show glyphs never reached the writer.
        assert!(!ev.iter().any(|e| matches!(e, Event::Ink(s) if s.contains('\u{27e6}'))));
    }

    #[test]
    fn strip_directives_removes_spans() {
        assert_eq!(strip_directives("a \u{27e6}show:1\u{27e7} b"), "a b");
        assert_eq!(strip_directives("plain text"), "plain text");
        assert_eq!(strip_directives("tail \u{27e6}show:2"), "tail");
    }

    #[test]
    fn json_quote_escapes_control_chars() {
        // A tabbed, multiline transcript must not produce raw C0 bytes.
        let q = json_quote("a\tb\r\nc\u{0007}d");
        assert_eq!(q, "\"a\\tb\\r\\nc\\u0007d\"");
        assert!(!q.chars().any(|c| (c as u32) < 0x20));
    }
}
