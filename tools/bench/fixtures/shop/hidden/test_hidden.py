"""Hidden tests for the shop fixture: the Python API directly, the JavaScript modules through node."""
import json
import os
import subprocess
import sys

import pytest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "api"))

from shop.api import handle  # noqa: E402
from shop.catalog import CATALOG  # noqa: E402
from shop.pricing import quote  # noqa: E402


# ---- Python: pricing


def test_catalog_entries():
    assert CATALOG == {
        "A1": {"name": "Apple", "unit_cents": 50},
        "B2": {"name": "Bread", "unit_cents": 325},
        "C3": {"name": "Cheese", "unit_cents": 1299},
        "D4": {"name": "Dates", "unit_cents": 899},
        "E5": {"name": "Eggs", "unit_cents": 449},
    }


def test_quote_contract_example():
    q = quote({"items": [{"sku": "A1", "qty": 3}]}, CATALOG)
    assert q == {
        "currency": "USD",
        "lines": [{"sku": "A1", "name": "Apple", "qty": 3, "unit_cents": 50, "line_cents": 150}],
        "subtotal_cents": 150,
        "discount_cents": 0,
        "tax_cents": 12,
        "total_cents": 162,
    }


def test_quote_merges_repeated_sku_in_first_order():
    q = quote({"items": [{"sku": "B2", "qty": 1}, {"sku": "A1", "qty": 2}, {"sku": "B2", "qty": 2}]}, CATALOG)
    assert [(l["sku"], l["qty"], l["line_cents"]) for l in q["lines"]] == [("B2", 3, 975), ("A1", 2, 100)]
    assert q["subtotal_cents"] == 1075


def test_quote_save10_rounds_down():
    q = quote({"items": [{"sku": "C3", "qty": 1}]}, CATALOG, "SAVE10")
    assert q["discount_cents"] == 129
    assert q["tax_cents"] == (1170 * 8 + 50) // 100
    assert q["total_cents"] == 1299 - 129 + q["tax_cents"]


def test_quote_flat500_caps_at_subtotal():
    q = quote({"items": [{"sku": "A1", "qty": 2}]}, CATALOG, "FLAT500")
    assert q["discount_cents"] == 100
    assert q["tax_cents"] == 0
    assert q["total_cents"] == 0


def test_quote_empty_coupon_is_none():
    assert quote({"items": [{"sku": "A1", "qty": 1}]}, CATALOG, "")["discount_cents"] == 0


def test_quote_tax_rounds_half_up():
    # 899 * 8 = 7192 -> 71.92 -> 72
    assert quote({"items": [{"sku": "D4", "qty": 1}]}, CATALOG)["tax_cents"] == 72
    # 1 Bread: 325 * 8 = 2600 -> 26
    assert quote({"items": [{"sku": "B2", "qty": 1}]}, CATALOG)["tax_cents"] == 26


@pytest.mark.parametrize(
    "items,msg",
    [
        ([{"sku": "A1", "qty": 0}], "bad qty: A1"),
        ([{"sku": "A1", "qty": True}], "bad qty: A1"),
        ([{"sku": "A1", "qty": 1.5}], "bad qty: A1"),
        ([{"sku": "ZZ", "qty": 1}], "unknown sku: ZZ"),
        ([], "empty cart"),
    ],
)
def test_quote_errors(items, msg):
    with pytest.raises(ValueError) as e:
        quote({"items": items}, CATALOG)
    assert str(e.value) == msg


def test_quote_unknown_coupon_is_case_sensitive():
    with pytest.raises(ValueError) as e:
        quote({"items": [{"sku": "A1", "qty": 1}]}, CATALOG, "save10")
    assert str(e.value) == "unknown coupon: save10"


# ---- Python: api


def test_api_catalog_sorted():
    status, body = handle("GET", "/catalog")
    assert status == 200
    assert json.loads(body) == [
        {"name": "Apple", "sku": "A1", "unit_cents": 50},
        {"name": "Bread", "sku": "B2", "unit_cents": 325},
        {"name": "Cheese", "sku": "C3", "unit_cents": 1299},
        {"name": "Dates", "sku": "D4", "unit_cents": 899},
        {"name": "Eggs", "sku": "E5", "unit_cents": 449},
    ]
    assert body == json.dumps(json.loads(body), sort_keys=True)


def test_api_quote_ok():
    status, body = handle("POST", "/quote", json.dumps({"cart": {"items": [{"sku": "E5", "qty": 2}]}, "coupon": "SAVE10"}))
    assert status == 200
    q = json.loads(body)
    assert q["subtotal_cents"] == 898 and q["discount_cents"] == 89 and q["total_cents"] == 809 + (809 * 8 + 50) // 100


@pytest.mark.parametrize("body", ["{not json", "[1, 2]", json.dumps({"coupon": "SAVE10"}), json.dumps({"cart": 3})])
def test_api_quote_bad_request(body):
    assert handle("POST", "/quote", body) == (400, json.dumps({"error": "bad request"}))


def test_api_quote_value_error():
    status, body = handle("POST", "/quote", json.dumps({"cart": {"items": [{"sku": "QQ", "qty": 1}]}}))
    assert (status, json.loads(body)) == (400, {"error": "unknown sku: QQ"})


def test_api_not_found_and_method():
    assert handle("GET", "/nope") == (404, json.dumps({"error": "not found"}))
    assert handle("POST", "/catalog", "{}") == (405, json.dumps({"error": "method not allowed"}))
    assert handle("GET", "/quote") == (405, json.dumps({"error": "method not allowed"}))


# ---- JavaScript, through node


def js(module, expr):
    """Evaluates `expr` with the module's exports in scope; returns {"ok": value} or {"err": [name, message]}."""
    url = "file:///" + os.path.join(ROOT, "web", module).replace("\\", "/").lstrip("/")
    script = (
        f"const m = await import({json.dumps(url)});"
        "let out;"
        f"const f = new Function(...Object.keys(m), {json.dumps('return (' + expr + ');')});"
        "try { out = {ok: f(...Object.values(m))}; }"
        "catch (e) { out = {err: [e.constructor.name, e.message]}; }"
        "process.stdout.write(JSON.stringify(out));"
    )
    r = subprocess.run(["node", "--input-type=module", "-e", script], capture_output=True, text=True, timeout=60)
    assert r.returncode == 0, r.stderr
    return json.loads(r.stdout)


QUOTE = {
    "currency": "USD",
    "lines": [
        {"sku": "C3", "name": "Cheese", "qty": 2, "unit_cents": 1299, "line_cents": 2598},
        {"sku": "A1", "name": "Apple", "qty": 1, "unit_cents": 50, "line_cents": 50},
    ],
    "subtotal_cents": 2648,
    "discount_cents": 264,
    "tax_cents": 191,
    "total_cents": 2575,
}


@pytest.mark.parametrize(
    "cents,text",
    [(1234, "$12.34"), (0, "$0.00"), (5, "$0.05"), (123456789, "$1,234,567.89"), (-105, "-$1.05"), (100000, "$1,000.00")],
)
def test_js_format_cents(cents, text):
    assert js("format.mjs", f"formatCents({cents})") == {"ok": text}


def test_js_format_cents_rejects_non_integer():
    assert js("format.mjs", "formatCents(1.5)")["err"][0] == "TypeError"


def test_js_render_quote_with_discount():
    out = js("format.mjs", f"renderQuote({json.dumps(QUOTE)})")["ok"]
    assert out == "\n".join(
        [
            "2 x Cheese @ $12.99 = $25.98",
            "1 x Apple @ $0.50 = $0.50",
            "Subtotal: $26.48",
            "Discount: -$2.64",
            "Tax: $1.91",
            "Total: $25.75",
        ]
    )


def test_js_render_quote_without_discount():
    q = dict(QUOTE, lines=QUOTE["lines"][1:], subtotal_cents=50, discount_cents=0, tax_cents=4, total_cents=54)
    assert js("format.mjs", f"renderQuote({json.dumps(q)})")["ok"] == "1 x Apple @ $0.50 = $0.50\nSubtotal: $0.50\nTax: $0.04\nTotal: $0.54"


def test_js_validate_ok():
    assert js("validate.mjs", f"validateQuote({json.dumps(QUOTE)})") == {"ok": []}


@pytest.mark.parametrize("value", ["null", "[]", "3", '"x"'])
def test_js_validate_not_object(value):
    assert js("validate.mjs", f"validateQuote({value})") == {"ok": ["not an object"]}


def test_js_validate_missing_and_types():
    q = {"lines": [], "subtotal_cents": 1.5, "tax_cents": 0, "total_cents": "0"}
    assert js("validate.mjs", f"validateQuote({json.dumps(q)})") == {
        "ok": ["missing currency", "missing discount_cents", "subtotal_cents not an integer", "total_cents not an integer"]
    }


def test_js_validate_mismatches():
    q = json.loads(json.dumps(QUOTE))
    q["lines"][1]["line_cents"] = 51
    q["total_cents"] = 1
    assert js("validate.mjs", f"validateQuote({json.dumps(q)})") == {
        "ok": ["line 1: line_cents mismatch", "subtotal_cents mismatch", "total_cents mismatch"]
    }


def test_js_build_quote_request():
    out = js("client.mjs", 'buildQuoteRequest([{sku: "A1", qty: 2, extra: 1}], "SAVE10")')["ok"]
    assert json.loads(out) == {"cart": {"items": [{"sku": "A1", "qty": 2}]}, "coupon": "SAVE10"}


@pytest.mark.parametrize("coupon", ["undefined", "null", '""'])
def test_js_build_quote_request_drops_empty_coupon(coupon):
    out = js("client.mjs", f'buildQuoteRequest([{{sku: "B2", qty: 1}}], {coupon})')["ok"]
    assert json.loads(out) == {"cart": {"items": [{"sku": "B2", "qty": 1}]}}


@pytest.mark.parametrize(
    "items,msg", [('[{sku: "A1", qty: 0}]', "bad qty: A1"), ('[{sku: "A1", qty: 1.5}]', "bad qty: A1"), ("[]", "empty cart")]
)
def test_js_build_quote_request_errors(items, msg):
    assert js("client.mjs", f"buildQuoteRequest({items})") == {"err": ["Error", msg]}


def test_round_trip_python_quote_validates_in_js():
    status, body = handle("POST", "/quote", json.dumps({"cart": {"items": [{"sku": "D4", "qty": 3}, {"sku": "A1", "qty": 1}]}, "coupon": "FLAT500"}))
    assert status == 200
    assert js("validate.mjs", f"validateQuote({body})") == {"ok": []}
