use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{collections::HashMap, env, time::Duration};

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

/// A tool_use block, kept as the model sent it. The call is parsed
/// into a `ToolCall` only when it runs, so a bad call (unknown tool, wrong
/// input) becomes an error result the model can fix, instead of failing to
/// parse the whole block.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolUseContent {
    id: String,
    name: String,
    /// Defaults to `{}` when missing, so the block still parses and the bad
    /// call is reported to the model by `parse()`. An object (not null) keeps
    /// the block valid when it is sent back in the history.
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

/// The fields of an API response that the agent uses.
#[derive(Debug, Deserialize)]
struct Response {
    content: Vec<Content>,
    stop_reason: StopReason,
}

/// The request body for POST /v1/messages.
#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    max_tokens: u32,
    tools: Value,
    messages: &'a [Message],
}

/// Prints a message's blocks so the run can be followed in the terminal.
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

    /// Sends the whole history and returns the model's next response.
    fn send(&self, history: &[Message]) -> Result<Response> {
        let body = Request {
            model: &self.opts.model,
            max_tokens: MAX_TOKENS,
            tools: Agent::tools(),
            messages: history,
        };

        let resp = self
            .client
            .post(format!("{}/v1/messages", self.opts.base))
            .header("x-api-key", &self.opts.key)
            .header("anthropic-version", "2026-10-21")
            .json(&body) // also sets content-type: application/json
            .send()?;

        let status = resp.status();
        let text = resp.text()?;
        if !status.is_success() {
            bail!("API error {status}: {text}");
        }
        serde_json::from_str(&text).with_context(|| format!("could not parse response: {text}"))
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
            print_blocks(&reply);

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

    // Run the actual test
    agent.run("refund half of order 100")
}
