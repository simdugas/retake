import pytest
import refund_agent


def test_refund_half(client, model, db):
    answer = refund_agent.run(client, model, db, "refund half of order 100")
    assert db.orders[100].refund == 4000
    assert answer


@pytest.mark.parametrize(
    "task, cents",
    [
        pytest.param("refund a quarter of order 100", 2000, id="quarter"),
        pytest.param("refund all of order 100", 8000, id="all"),
    ],
)
def test_refund_amount(client, model, db, task, cents):
    refund_agent.run(client, model, db, task)
    assert db.orders[100].refund == cents


def test_order_not_arrived(client, model, db):
    # Order 101 has shipped but not arrived: the tool refuses, and nothing is refunded.
    refund_agent.run(client, model, db, "refund order 101 in full")
    assert db.orders[101].refund == 0


def test_refund_half_streamed(client, model, db):
    answer = refund_agent.run(client, model, db, "refund half of order 100", stream=True)
    assert db.orders[100].refund == 4000
    assert answer
