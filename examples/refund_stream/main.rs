//! The refund agent from `examples/refund`, with `"stream": true` on every request.
//!
//! The response arrives as server-sent events (SSE). The agent prints text as it
//! arrives, rebuilds the assistant message from the events, and runs the same tool
//! loop as the non-streaming example.
//!
//! Reading order: the order database and tools, the message types, the SSE reader,
//! the `StreamedMessage` that rebuilds a message from events, and the agent loop.

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::{collections::HashMap, env, time::Duration};

// ---------------------------------------------------------------------------
// The orders and the tools that act on them (same as examples/refund)
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Serialize, Deserialize)]
enum Status {
    Pending,
    Shipped,
    Arrived,
}

#[derive(Debug, Serialize, Deserialize)]
struct Order {
    id: u64,
    status: Status,
    /// Order total in cents
    total: i64,
    /// Total refunded in cents
    refund: i64,
}

struct Database {
    orders: HashMap<u64, Order>,
}

impl Database {
    fn new() -> Database {
        Database {
            orders: HashMap::new(),
        }
    }

    fn insert_order(&mut self, order: Order) -> Result<()> {
        ensure!(!self.orders.contains_key(&order.id), "order already exists");
        self.orders.insert(order.id, order);
        Ok(())
    }

    fn refund_order(&mut self, id: u64, amount: i64) -> Result<()> {
        ensure!(amount > 0, "refund amount must be greater than 0");
        let Some(order) = self.orders.get_mut(&id) else {
            bail!("order does not exist");
        };
        ensure!(order.status == Status::Arrived, "order has not yet arrived");
        ensure!(
            amount <= order.total - order.refund,
            "refund amount exceeds order total"
        );
        order.refund += amount;
        Ok(())
    }

    /// Runs one tool call. `Ok` is the result for the model, `Err` is an
    /// error message for the model; neither stops the agent.
    fn call(&mut self, call: &ToolCall) -> Result<String, String> {
        match call {
            ToolCall::GetOrder(p) => match self.orders.get(&p.id) {
                Some(order) => serde_json::to_string(order).map_err(|e| e.to_string()),
                None => Err(format!("order {} does not exist", p.id)),
            },
            ToolCall::RefundOrder(p) => self
                .refund_order(p.id, p.amount)
                .map(|()| format!("order {} refunded {} cents", p.id, p.amount))
                .map_err(|e| e.to_string()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GetOrderParams {
    id: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RefundOrderParams {
    id: u64,
    amount: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "name", content = "input", rename_all = "snake_case")]
enum ToolCall {
    GetOrder(GetOrderParams),
    RefundOrder(RefundOrderParams),
}

fn tools() -> Value {
    json!([{
        "name": "get_order",
        "description": "Fetch order details including id, status, total, and refunded amounts.",
        "input_schema": {
            "type": "object",
            "properties": {
                "id": {
                    "type": "integer",
                    "description": "Order id",
                },
            },
            "required": ["id"],
        },
    }, {
        "name": "refund_order",
        "description": "Refund an amount off of an order.",
        "input_schema": {
            "type": "object",
            "properties": {
                "id": {
                    "type": "integer",
                    "description": "Order id",
                },
                "amount": {
                    "type": "integer",
                    "description": "Amount to refund in cents.",
                },
            },
            "required": ["id", "amount"],
        },
    }])
}

// ---------------------------------------------------------------------------
// Messages, as sent to and received from the API (same as examples/refund)
// ---------------------------------------------------------------------------

const MAX_TOKENS: u32 = 1024;

/// Upper bound on API requests per run, so a model stuck retrying tools
/// can't keep making paid calls forever.
const MAX_TURNS: usize = 10;

struct ProviderOptions {
    base: String,
    key: String,
    model: String,
}

impl ProviderOptions {
    fn from_env() -> Result<ProviderOptions> {
        Ok(ProviderOptions {
            base: env::var("ANTHROPIC_BASE_URL")
                .unwrap_or_else(|_| "https://api.anthropic.com".to_string())
                .trim_end_matches('/')
                .to_string(),
            key: env::var("ANTHROPIC_API_KEY").context("ANTHROPIC_API_KEY must be set")?,
            model: env::var("ANTHROPIC_MODEL").context("ANTHROPIC_MODEL must be set")?,
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TextContent {
    text: String,
    /// Fields this example doesn't use (e.g. citations), kept so the block
    /// is sent back in the history. Null values are dropped, as the API
    /// omits unset fields.
    #[serde(flatten, serialize_with = "without_nulls")]
    extra: Map<String, Value>,
}

/// A tool_use block, kept as the model sent it. The call is parsed into a
/// `ToolCall` only when it runs, so a bad call (unknown tool, wrong input)
/// becomes an error result the model can fix.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolUseContent {
    id: String,
    name: String,
    #[serde(default = "empty_object")]
    input: Value,
    /// Any other fields (e.g. caller), kept so the block is sent back in the
    /// history. Null values are dropped, as the API omits unset fields.
    #[serde(flatten, serialize_with = "without_nulls")]
    extra: Map<String, Value>,
}

fn empty_object() -> Value {
    Value::Object(Map::new())
}

/// Serializes a map of extra fields, leaving out the ones that are null.
fn without_nulls<S: serde::Serializer>(map: &Map<String, Value>, s: S) -> Result<S::Ok, S::Error> {
    s.collect_map(map.iter().filter(|(_, v)| !v.is_null()))
}

impl ToolUseContent {
    fn parse(&self) -> Result<ToolCall, String> {
        serde_json::from_value(json!({ "name": self.name, "input": self.input }))
            .map_err(|e| format!("invalid call to {}: {e}", self.name))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolResultContent {
    tool_use_id: String,
    content: String,
    is_error: bool,
}

impl ToolResultContent {
    fn new(tool_use_id: &str, result: Result<String, String>) -> ToolResultContent {
        let (content, is_error) = match result {
            Ok(text) => (text, false),
            Err(text) => (text, true),
        };
        ToolResultContent {
            tool_use_id: tool_use_id.to_string(),
            content,
            is_error,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Content {
    Text(TextContent),
    ToolUse(ToolUseContent),
    ToolResult(ToolResultContent),
    /// Any other block type (thinking, redacted_thinking, ...). The agent
    /// doesn't read these, but they must be sent back unchanged in the history.
    #[serde(untagged)]
    Other(Value),
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum StopReason {
    EndTurn,
    ToolUse,
    /// A server-side tool paused a long turn; send the history again to resume.
    PauseTurn,
    /// Any other reason (max_tokens, refusal, ...), kept for the error message.
    #[serde(untagged)]
    Other(String),
}

/// A message in the conversation history, as sent to the API.
#[derive(Debug, Serialize)]
struct Message {
    role: Role,
    content: Vec<Content>,
}

/// The request body for POST /v1/messages. The only difference from
/// examples/refund is `stream: true`.
#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    max_tokens: u32,
    tools: Value,
    messages: &'a [Message],
    stream: bool,
}

/// Prints the blocks of a message we send (the prompt, tool results). The
/// model's own blocks are printed while they stream, by `StreamedMessage`.
fn print_blocks(message: &Message) {
    for block in &message.content {
        match block {
            Content::Text(text) => println!("> {}", text.text),
            Content::ToolUse(tool) => println!("> [{} {}]", tool.name, tool.input),
            Content::ToolResult(tool) => println!(">  {}", tool.content),
            Content::Other(block) => {
                println!("> ({})", block["type"].as_str().unwrap_or("unknown block"))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Reading server-sent events
// ---------------------------------------------------------------------------

/// One server-sent event. An Anthropic stream sends, for example:
///
/// ```text
/// event: content_block_delta
/// data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hi"}}
///
/// ```
///
/// The name repeats the data's `type`, and a blank line ends the event.
#[derive(Debug)]
struct SseEvent {
    name: String,
    data: String,
}

/// Reads events from a response body, line by line. Each call to `next`
/// blocks until a whole event has arrived, so events are handled as soon as
/// the server sends them.
struct SseReader<R> {
    lines: std::io::Lines<BufReader<R>>,
}

impl<R: Read> SseReader<R> {
    fn new(body: R) -> SseReader<R> {
        SseReader {
            lines: BufReader::new(body).lines(),
        }
    }
}

impl<R: Read> Iterator for SseReader<R> {
    type Item = Result<SseEvent>;

    /// Returns the next event, or `None` when the body ends.
    fn next(&mut self) -> Option<Result<SseEvent>> {
        let mut name = String::new();
        let mut data: Vec<String> = Vec::new();
        loop {
            let line = match self.lines.next() {
                Some(Ok(line)) => line,
                Some(Err(e)) => return Some(Err(e.into())),
                // The body ended; an unfinished event is discarded.
                None => return None,
            };
            let line = line.strip_suffix('\r').unwrap_or(&line);
            if line.is_empty() {
                if name.is_empty() && data.is_empty() {
                    continue; // a stray blank line, not the end of an event
                }
                return Some(Ok(SseEvent {
                    name,
                    data: data.join("\n"),
                }));
            }
            // A line is `field: value` (the space is optional); lines starting
            // with `:` are comments.
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" => name = value.to_string(),
                "data" => data.push(value.to_string()),
                _ => {} // comments, `id:` and `retry:` are not used here
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Rebuilding the assistant message from the events
// ---------------------------------------------------------------------------

/// A content block being streamed. `block` starts as the `content_block` of
/// its `content_block_start` event (e.g. `{"type":"text","text":""}`) and each
/// delta adds to it, so fields this example doesn't know about are kept.
struct StreamedBlock {
    block: Value,
    /// A tool_use block's input arrives as pieces of JSON text
    /// (`input_json_delta`), which only parse once all have arrived.
    partial_json: String,
}

/// The assistant message being streamed. A stream looks like:
///
/// ```text
/// message_start
/// content_block_start (index 0)      e.g. a thinking block
/// content_block_delta (index 0) ...  thinking text, then its signature
/// content_block_stop  (index 0)
/// content_block_start (index 1)      e.g. a tool_use block
/// content_block_delta (index 1) ...  pieces of the input JSON
/// content_block_stop  (index 1)
/// message_delta                      the stop_reason
/// message_stop
/// ```
///
/// with `ping` events anywhere, and an `error` event if something goes wrong
/// after the response has started.
#[derive(Default)]
struct StreamedMessage {
    blocks: Vec<StreamedBlock>,
    stop_reason: Option<StopReason>,
    finished: bool,
}

/// The fields of the streamed message that the agent uses.
struct Response {
    content: Vec<Content>,
    stop_reason: StopReason,
}

/// Prints part of a line and shows it right away: stdout is otherwise only
/// written out at the end of each line.
fn print_now(text: &str) {
    print!("{text}");
    let _ = std::io::stdout().flush();
}

/// Appends `text` to the string field `field` of `block`.
fn append(block: &mut Value, field: &str, text: &str) -> Result<()> {
    match block.get_mut(field) {
        Some(Value::String(s)) => s.push_str(text),
        _ => bail!("delta for `{field}` on a block without it: {block}"),
    }
    Ok(())
}

impl StreamedMessage {
    /// Updates the message with one event, printing text as it arrives.
    fn handle(&mut self, event: &SseEvent) -> Result<()> {
        let data: Value = serde_json::from_str(&event.data)
            .with_context(|| format!("could not parse {} event: {}", event.name, event.data))?;

        match event.name.as_str() {
            "message_start" | "ping" => {}

            "content_block_start" => {
                ensure!(
                    data["index"] == self.blocks.len(),
                    "content block out of order: {data}"
                );
                let block = data["content_block"].clone();
                match block["type"].as_str() {
                    Some("text") => print_now("> "),
                    Some("tool_use") => {} // printed once its input is complete
                    Some(other) => println!("> ({other})"),
                    None => bail!("content block without a type: {data}"),
                }
                self.blocks.push(StreamedBlock {
                    block,
                    partial_json: String::new(),
                });
            }

            "content_block_delta" => {
                let current = self.block(&data)?;
                let delta = &data["delta"];
                let str_field = |name: &str| delta[name].as_str().unwrap_or_default();
                match delta["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        append(&mut current.block, "text", str_field("text"))?;
                        print_now(str_field("text"));
                    }
                    "thinking_delta" => {
                        append(&mut current.block, "thinking", str_field("thinking"))?
                    }
                    // The signature must be sent back with the thinking block.
                    "signature_delta" => {
                        current.block["signature"] = json!(str_field("signature"));
                    }
                    "input_json_delta" => current.partial_json.push_str(str_field("partial_json")),
                    "citations_delta" => {
                        let citations = &mut current.block["citations"];
                        if !citations.is_array() {
                            *citations = json!([]);
                        }
                        if let Some(list) = citations.as_array_mut() {
                            list.push(delta["citation"].clone());
                        }
                    }
                    other => bail!("unsupported delta type {other:?}: {data}"),
                }
            }

            "content_block_stop" => {
                let current = self.block(&data)?;
                match current.block["type"].as_str() {
                    Some("text") => println!(),
                    Some("tool_use") => {
                        // No pieces at all means a call with no arguments.
                        if !current.partial_json.is_empty() {
                            current.block["input"] = serde_json::from_str(&current.partial_json)
                                .with_context(|| {
                                    format!("tool input is not JSON: {}", current.partial_json)
                                })?;
                        }
                        println!(
                            "> [{} {}]",
                            current.block["name"].as_str().unwrap_or_default(),
                            current.block["input"]
                        );
                    }
                    _ => {}
                }
            }

            "message_delta" => {
                if let Some(reason) = data["delta"].get("stop_reason").filter(|r| !r.is_null()) {
                    self.stop_reason = Some(serde_json::from_value(reason.clone())?);
                }
            }

            "message_stop" => self.finished = true,

            // The API hit a problem after the response started (for example
            // `overloaded_error`). The stream ends here; there is no message.
            "error" => {
                if self.in_text() {
                    println!(); // end the half-printed line
                }
                bail!("API error in the stream: {}", data["error"]);
            }

            // New event types may be added to the API; skip ones we don't know.
            _ => {}
        }
        Ok(())
    }

    /// The block that a `content_block_delta` or `content_block_stop` is for.
    fn block(&mut self, data: &Value) -> Result<&mut StreamedBlock> {
        let index = data["index"].as_u64().context("event without an index")?;
        self.blocks
            .get_mut(index as usize)
            .with_context(|| format!("event for a block that was never started: {data}"))
    }

    /// Whether the last block is text, partly printed.
    fn in_text(&self) -> bool {
        self.blocks
            .last()
            .is_some_and(|b| b.block["type"] == "text")
    }

    /// The finished message, once `message_stop` has arrived.
    fn finish(self) -> Result<Response> {
        ensure!(self.finished, "the stream ended before message_stop");
        let stop_reason = self.stop_reason.context("the stream had no stop_reason")?;
        let content = self
            .blocks
            .into_iter()
            .map(|b| serde_json::from_value(b.block))
            .collect::<Result<_, _>>()?;
        Ok(Response {
            content,
            stop_reason,
        })
    }
}

// ---------------------------------------------------------------------------
// The agent
// ---------------------------------------------------------------------------

struct Agent {
    opts: ProviderOptions,
    db: Database,
    client: reqwest::blocking::Client,
}

impl Agent {
    fn from_env() -> Result<Agent> {
        Ok(Agent {
            opts: ProviderOptions::from_env()?,
            db: Database::new(),
            client: reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(600))
                .build()?,
        })
    }

    /// Sends the whole history and streams the model's next response,
    /// printing it as it arrives.
    fn send(&self, history: &[Message]) -> Result<Response> {
        let body = Request {
            model: &self.opts.model,
            max_tokens: MAX_TOKENS,
            tools: tools(),
            messages: history,
            stream: true,
        };

        let resp = self
            .client
            .post(format!("{}/v1/messages", self.opts.base))
            .header("x-api-key", &self.opts.key)
            .header("anthropic-version", "2026-10-21")
            .json(&body) // also sets content-type: application/json
            .send()?;

        // Errors found before the stream starts (bad request, rate limit, ...)
        // come back as a plain JSON response, not as events.
        let status = resp.status();
        if !status.is_success() {
            bail!("API error {status}: {}", resp.text()?);
        }

        let mut message = StreamedMessage::default();
        for event in SseReader::new(resp) {
            message.handle(&event?)?;
        }
        message.finish()
    }

    /// The agent loop: send the history, run any tools the model asks for,
    /// send their results back, and repeat until the model ends its turn.
    fn run(&mut self, prompt: &str) -> Result<()> {
        let first = Message {
            role: Role::User,
            content: vec![Content::Text(TextContent {
                text: prompt.to_string(),
                extra: Map::new(),
            })],
        };
        print_blocks(&first);
        let mut history = vec![first];

        for _ in 0..MAX_TURNS {
            let resp = self.send(&history)?;
            let reply = Message {
                role: Role::Assistant,
                content: resp.content,
            };

            match resp.stop_reason {
                StopReason::EndTurn => return Ok(()),
                StopReason::ToolUse => {}
                StopReason::PauseTurn => {
                    history.push(reply);
                    continue;
                }
                StopReason::Other(reason) => bail!("unsupported stop_reason: {reason}"),
            }

            // Every tool_use needs a tool_result, all in one user message.
            let results: Vec<Content> = reply
                .content
                .iter()
                .filter_map(|block| match block {
                    Content::ToolUse(tool) => Some(tool),
                    _ => None,
                })
                .map(|tool| {
                    let result = tool.parse().and_then(|call| self.db.call(&call));
                    Content::ToolResult(ToolResultContent::new(&tool.id, result))
                })
                .collect();
            ensure!(
                !results.is_empty(),
                "stop_reason was tool_use but the response has no tool_use blocks"
            );

            let results = Message {
                role: Role::User,
                content: results,
            };
            print_blocks(&results);
            history.push(reply);
            history.push(results);
        }

        bail!("agent did not finish within {MAX_TURNS} requests")
    }
}

fn main() -> Result<()> {
    let mut agent = Agent::from_env()?;

    // Configure the db for the test
    agent.db.insert_order(Order {
        id: 100,
        status: Status::Arrived,
        total: 8000,
        refund: 0,
    })?;

    // Run the actual test. An error (including an `error` event in the
    // stream) is printed by `main` and exits with status 1.
    agent.run("refund half of order 100")
}
