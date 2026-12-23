use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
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
    #[serde(rename = "total")]
    total_cents: i64,
    #[serde(rename = "refund")]
    refunded_cents: i64,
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
            amount <= order.total_cents - order.refunded_cents,
            "refund amount exceeds order total"
        );
        order.refunded_cents += amount;
        Ok(())
    }

    /// Runs one tool call; the text is the tool message's content, success or error.
    fn call(&mut self, call: &ToolCall) -> String {
        match call {
            ToolCall::GetOrder(p) => match self.orders.get(&p.id) {
                Some(order) => serde_json::to_string(order).unwrap_or_else(|e| e.to_string()),
                None => format!("error: order {} does not exist", p.id),
            },
            ToolCall::RefundOrder(p) => match self.refund_order(p.id, p.amount) {
                Ok(()) => format!("order {} refunded {} cents", p.id, p.amount),
                Err(e) => format!("error: {e}"),
            },
        }
    }
}

const MAX_REQUESTS: usize = 10;

struct ProviderOptions {
    base: String,
    key: String,
    model: String,
}

impl ProviderOptions {
    fn from_env() -> Result<ProviderOptions> {
        Ok(ProviderOptions {
            base: env::var("OPENAI_BASE_URL")
                .unwrap_or_else(|_| "https://api.openai.com/v1".to_string())
                .trim_end_matches('/')
                .to_string(),
            key: env::var("OPENAI_API_KEY").context("OPENAI_API_KEY must be set")?,
            model: env::var("OPENAI_MODEL").context("OPENAI_MODEL must be set")?,
        })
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
#[serde(tag = "name", content = "arguments", rename_all = "snake_case")]
enum ToolCall {
    GetOrder(GetOrderParams),
    RefundOrder(RefundOrderParams),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FunctionCall {
    name: String,
    /// The arguments as the model wrote them: a string holding JSON.
    arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolCallRequest {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    function: FunctionCall,
}

impl ToolCallRequest {
    fn parse(&self) -> Result<ToolCall, String> {
        let arguments: Value = serde_json::from_str(&self.function.arguments)
            .map_err(|e| format!("invalid arguments to {}: {e}", self.function.name))?;
        serde_json::from_value(json!({ "name": self.function.name, "arguments": arguments }))
            .map_err(|e| format!("invalid call to {}: {e}", self.function.name))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
enum Message {
    User {
        content: String,
    },
    Assistant {
        content: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_calls: Option<Vec<ToolCallRequest>>,
    },
    Tool {
        tool_call_id: String,
        content: String,
    },
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum FinishReason {
    Stop,
    ToolCalls,
    #[serde(untagged)]
    Other(String),
}

#[derive(Debug, Deserialize)]
struct Choice {
    message: Message,
    finish_reason: FinishReason,
}

#[derive(Debug, Deserialize)]
struct Response {
    choices: Vec<Choice>,
}

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    /// Chat Completions takes function tools only without reasoning on models that
    /// reason by default.
    reasoning_effort: &'a str,
    tools: Value,
    messages: &'a [Message],
}

fn print_message(message: &Message) {
    match message {
        Message::User { content } => println!("> {content}"),
        Message::Assistant {
            content,
            tool_calls,
        } => {
            if let Some(text) = content.as_deref().filter(|t| !t.is_empty()) {
                println!("> {text}");
            }
            for call in tool_calls.iter().flatten() {
                println!("> [{} {}]", call.function.name, call.function.arguments);
            }
        }
        Message::Tool { content, .. } => println!(">  {content}"),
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
            "type": "function",
            "function": {
                "name": "get_order",
                "description": "Fetch order details including id, status, total, and refunded amounts.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "id": {
                            "type": "integer",
                            "description": "Order id",
                        },
                    },
                    "required": ["id"],
                },
            },
        }, {
            "type": "function",
            "function": {
                "name": "refund_order",
                "description": "Refund an amount off of an order.",
                "parameters": {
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
            },
        }])
    }

    fn send(&self, history: &[Message]) -> Result<Choice> {
        let body = Request {
            model: &self.opts.model,
            reasoning_effort: "none",
            tools: Agent::tools(),
            messages: history,
        };

        let resp = self
            .client
            .post(format!("{}/chat/completions", self.opts.base))
            .bearer_auth(&self.opts.key)
            .json(&body)
            .send()?;

        let status = resp.status();
        let text = resp.text()?;
        if !status.is_success() {
            bail!("API error {status}: {text}");
        }
        let response: Response = serde_json::from_str(&text)
            .with_context(|| format!("could not parse response: {text}"))?;
        response
            .choices
            .into_iter()
            .next()
            .context("the response has no choices")
    }

    fn run(&mut self, prompt: &str) -> Result<()> {
        let first = Message::User {
            content: prompt.to_string(),
        };
        print_message(&first);
        let mut history = vec![first];

        for _ in 0..MAX_REQUESTS {
            let choice = self.send(&history)?;
            print_message(&choice.message);

            match choice.finish_reason {
                FinishReason::Stop => return Ok(()),
                FinishReason::ToolCalls => {}
                FinishReason::Other(reason) => bail!("unsupported finish_reason: {reason}"),
            }

            // Every tool call needs a tool message answering it.
            let calls = match &choice.message {
                Message::Assistant { tool_calls, .. } => tool_calls.clone().unwrap_or_default(),
                _ => Vec::new(),
            };
            ensure!(
                !calls.is_empty(),
                "finish_reason was tool_calls but the message has no tool calls"
            );
            history.push(choice.message);
            for call in calls {
                let content = match call.parse() {
                    Ok(parsed) => self.db.call(&parsed),
                    Err(e) => format!("error: {e}"),
                };
                let result = Message::Tool {
                    tool_call_id: call.id,
                    content,
                };
                print_message(&result);
                history.push(result);
            }
        }

        bail!("agent did not finish within {MAX_REQUESTS} requests")
    }
}

fn main() -> Result<()> {
    let mut agent = Agent::from_env()?;

    agent.db.insert_order(Order {
        id: 100,
        status: Status::Arrived,
        total_cents: 8000,
        refunded_cents: 0,
    })?;

    agent.run("refund half of order 100")
}
