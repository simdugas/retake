use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashMap, env, fmt::Display, time::Duration};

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
        if self.orders.contains_key(&order.id) {
            bail!("order already exists");
        }

        self.orders.insert(order.id, order);

        Ok(())
    }

    fn get_order(&self, id: u64) -> Option<&Order> {
        self.orders.get(&id)
    }

    fn refund_order(&mut self, id: u64, amount: i64) -> Result<()> {
        if amount <= 0 {
            bail!("refund amount must be greater than 0");
        }

        let order = if let Some(order) = self.orders.get_mut(&id) {
            order
        } else {
            bail!("order does not exist");
        };

        if order.status != Status::Arrived {
            bail!("order has not yet arrived");
        }

        let allowed = order.total - order.refund;
        if amount <= allowed {
            order.refund += amount;
        } else {
            bail!("refund amount exceeds order total");
        }

        Ok(())
    }
}

struct ProviderOptions {
    base: String,
    key: String,
    model: String,
    max_tokens: u32,
}

impl ProviderOptions {
    fn from_env() -> Result<ProviderOptions> {
        let mut opts = ProviderOptions::default();

        opts.base = env::var("ANTHROPIC_BASE_URL")
            .unwrap_or_else(|_| "https://api.anthropic.com".to_string())
            .trim_end_matches('/')
            .to_string();
        opts.key = env::var("ANTHROPIC_API_KEY").context("ANTHROPIC_API_KEY must be set")?;
        opts.model = env::var("ANTHROPIC_MODEL").context("ANTHROPIC_MODEL must be set")?;

        Ok(opts)
    }
}

impl Default for ProviderOptions {
    fn default() -> Self {
        Self {
            base: Default::default(),
            key: Default::default(),
            model: Default::default(),
            max_tokens: 1024,
        }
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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolUseContent {
    id: String,
    #[serde(flatten)]
    call: ToolCall,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    caller: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolResultContent {
    tool_use_id: String,
    content: Vec<Content>,
    is_error: bool,
}

impl ToolResultContent {
    fn ok(tool_use_id: String, text: String) -> ToolResultContent {
        ToolResultContent {
            tool_use_id,
            content: vec![Content::Text(TextContent { text })],
            is_error: false,
        }
    }

    fn err(tool_use_id: String, text: String) -> ToolResultContent {
        ToolResultContent {
            tool_use_id,
            content: vec![Content::Text(TextContent { text })],
            is_error: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Content {
    Text(TextContent),
    ToolUse(ToolUseContent),
    ToolResult(ToolResultContent),
    Thinking(Value),
    /// Any other block type (e.g. redacted_thinking), kept as is so it can be
    /// sent back unchanged in the history.
    #[serde(untagged)]
    Other(Value),
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum StopReason {
    EndTurn,
    ToolUse,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Serialize, Deserialize)]
struct Message {
    #[serde(rename = "type")]
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop_reason: Option<StopReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<Role>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    content: Vec<Content>,
}

impl Message {
    fn text(text: String) -> Message {
        Message {
            kind: None,
            stop_reason: None,
            role: Some(Role::User),
            content: vec![Content::Text(TextContent { text })],
        }
    }

    /// All results for one assistant turn must go back in a single message.
    fn tool_results(results: Vec<ToolResultContent>) -> Message {
        Message {
            kind: None,
            stop_reason: None,
            role: Some(Role::User),
            content: results.into_iter().map(Content::ToolResult).collect(),
        }
    }

    fn assistant(content: Vec<Content>) -> Message {
        Message {
            kind: None,
            stop_reason: None,
            role: Some(Role::Assistant),
            content,
        }
    }
}

impl Display for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut first = true;
        for content in &self.content {
            if !first {
                write!(f, "\n")?;
            }
            match content {
                Content::Text(text) => write!(f, "> {}", text.text)?,
                Content::ToolUse(tool) => write!(f, "> [{:?}]", tool.call)?,
                Content::ToolResult(tool) => write!(f, ">  {:?}", tool.content)?,
                Content::Thinking(_) => write!(f, "> ...")?,
                Content::Other(_) => write!(f, "> [other]")?,
            }
            first = false;
        }
        Ok(())
    }
}

#[derive(Debug)]
enum Action {
    /// Every tool call from one response, as (tool_use_id, call).
    CallTools(Vec<(String, ToolCall)>),
    Stop,
}

/// Upper bound on API round-trips per run, so a model stuck retrying tools
/// can't keep making paid calls forever.
const MAX_TURNS: usize = 10;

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

    fn parse_response(resp: Message) -> Result<Action> {
        if resp.kind.as_deref() != Some("message") {
            bail!("only response of type message is implemented");
        }

        let stop_reason = if let Some(stop_reason) = resp.stop_reason {
            stop_reason
        } else {
            bail!("response must have a stop_reason");
        };

        match stop_reason {
            StopReason::ToolUse => (),
            StopReason::EndTurn => return Ok(Action::Stop),
            StopReason::Unknown => bail!("stop reason is not implemented"),
        }

        // Collect every tool call: the model may call several tools in one
        // turn, and each one needs a tool_result. Text, thinking and other
        // blocks are already printed and kept in the history.
        let calls: Vec<(String, ToolCall)> = resp
            .content
            .into_iter()
            .filter_map(|content| match content {
                Content::ToolUse(tool) => Some((tool.id, tool.call)),
                _ => None,
            })
            .collect();

        if calls.is_empty() {
            bail!("stop_reason was tool_use but the response has no tool_use blocks");
        }

        Ok(Action::CallTools(calls))
    }

    fn send_message(&self, msg: Message, history: Vec<Message>) -> Result<(Action, Vec<Message>)> {
        println!("{}", msg);
        let mut msgs = history;
        msgs.push(msg);

        let body = json!({
            "model": self.opts.model,
            "max_tokens": self.opts.max_tokens,
            "tools": Agent::tools(),
            "messages": msgs,
        });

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
        let val: Message = serde_json::from_str(&text)
            .with_context(|| format!("could not parse response: {text}"))?;

        println!("{}", val);

        // copy the response to the history
        msgs.push(Message::assistant(val.content.clone()));

        let action = Agent::parse_response(val)?;
        Ok((action, msgs))
    }

    fn run_to_completion(&mut self, prompt: String) -> Result<()> {
        let (mut action, mut history) = self.send_message(Message::text(prompt), vec![])?;
        // The first request has been sent; each pass sends one more.
        for requests_sent in 1.. {
            let calls = match action {
                Action::CallTools(calls) => calls,
                Action::Stop => break,
            };

            if requests_sent >= MAX_TURNS {
                bail!("agent did not finish within {MAX_TURNS} turns");
            }

            let mut results = Vec::with_capacity(calls.len());
            for (tool_use_id, call) in calls {
                results.push(self.run_tool(tool_use_id, call)?);
            }

            (action, history) = self.send_message(Message::tool_results(results), history)?;
        }
        Ok(())
    }

    fn run_tool(&mut self, tool_use_id: String, call: ToolCall) -> Result<ToolResultContent> {
        let result = match call {
            ToolCall::GetOrder(params) => match self.db.get_order(params.id) {
                Some(order) => ToolResultContent::ok(tool_use_id, serde_json::to_string(order)?),
                None => ToolResultContent::err(
                    tool_use_id,
                    format!("Order {} does not exist.", params.id),
                ),
            },
            ToolCall::RefundOrder(params) => match self.db.refund_order(params.id, params.amount) {
                Ok(()) => ToolResultContent::ok(
                    tool_use_id,
                    format!("Order id {} successfully refunded {}", params.id, params.amount),
                ),
                Err(err) => ToolResultContent::err(tool_use_id, err.to_string()),
            },
        };
        Ok(result)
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
    agent.run_to_completion("refund half of order 100".to_string())
}
