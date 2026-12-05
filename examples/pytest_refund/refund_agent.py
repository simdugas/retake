"""A small Anthropic agent that looks up and refunds orders with two tools.

The Python counterpart of `examples/refund/main.rs`, used by the tests next to it.
"""

from __future__ import annotations

import json
from dataclasses import asdict, dataclass

import anthropic

MAX_TOKENS = 1024
#: Upper bound on API requests per task, so a model stuck retrying tools cannot keep
#: making paid calls forever.
MAX_TURNS = 10

TOOLS = [
    {
        "name": "get_order",
        "description": "Fetch order details including id, status, total, and refunded amounts.",
        "input_schema": {
            "type": "object",
            "properties": {"id": {"type": "integer", "description": "Order id"}},
            "required": ["id"],
        },
    },
    {
        "name": "refund_order",
        "description": "Refund an amount off of an order.",
        "input_schema": {
            "type": "object",
            "properties": {
                "id": {"type": "integer", "description": "Order id"},
                "amount": {"type": "integer", "description": "Amount to refund in cents."},
            },
            "required": ["id", "amount"],
        },
    },
]


@dataclass
class Order:
    id: int
    status: str  # "Pending", "Shipped" or "Arrived"
    total: int  # cents
    refund: int = 0  # cents refunded so far


class ToolError(Exception):
    """An error reported back to the model as a tool result."""


class Database:
    def __init__(self, *orders: Order) -> None:
        self.orders = {o.id: o for o in orders}

    def get_order(self, id: int) -> str:
        if id not in self.orders:
            raise ToolError(f"order {id} does not exist")
        return json.dumps(asdict(self.orders[id]))

    def refund_order(self, id: int, amount: int) -> str:
        order = self.orders.get(id)
        if amount <= 0:
            raise ToolError("refund amount must be greater than 0")
        if order is None:
            raise ToolError("order does not exist")
        if order.status != "Arrived":
            raise ToolError("order has not yet arrived")
        if amount > order.total - order.refund:
            raise ToolError("refund amount exceeds order total")
        order.refund += amount
        return f"order {id} refunded {amount} cents"

    def call(self, name: str, args: dict) -> str:
        if name == "get_order":
            return self.get_order(int(args["id"]))
        if name == "refund_order":
            return self.refund_order(int(args["id"]), int(args["amount"]))
        raise ToolError(f"unknown tool {name}")


def run(
    client: anthropic.Anthropic, model: str, db: Database, task: str, *, stream: bool = False
) -> str:
    """Runs `task` to completion and returns the model's final text."""
    messages: list[dict] = [{"role": "user", "content": task}]
    for _ in range(MAX_TURNS):
        request = dict(model=model, max_tokens=MAX_TOKENS, tools=TOOLS, messages=messages)
        if stream:
            with client.messages.stream(**request) as s:
                reply = s.get_final_message()
        else:
            reply = client.messages.create(**request)
        messages.append(
            {
                "role": "assistant",
                "content": [b.model_dump(exclude_none=True) for b in reply.content],
            }
        )
        calls = [b for b in reply.content if b.type == "tool_use"]
        if not calls:
            return "".join(b.text for b in reply.content if b.type == "text")
        results = []
        for call in calls:
            try:
                content, is_error = db.call(call.name, call.input), False
            except (ToolError, KeyError, TypeError, ValueError) as e:
                content, is_error = str(e), True
            results.append(
                {
                    "type": "tool_result",
                    "tool_use_id": call.id,
                    "content": content,
                    "is_error": is_error,
                }
            )
        messages.append({"role": "user", "content": results})
    raise RuntimeError(f"agent did not finish within {MAX_TURNS} requests")
