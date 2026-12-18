// Hidden acceptance tests for the single-one benchmark: copied in after a run, never shown to it.
import assert from "node:assert/strict";
import { test } from "node:test";

import { formatTable } from "../src/table.mjs";

test("header and rows, left aligned", () => {
  const out = formatTable([
    ["name", "qty"],
    ["apple", "3"],
    ["kiwi", "12"],
  ]);
  assert.equal(out, ["name  | qty", "------+----", "apple | 3", "kiwi  | 12"].join("\n"));
});

test("header only", () => {
  assert.equal(formatTable([["a", "bb"]]), "a | bb\n--+---");
});

test("single column", () => {
  assert.equal(formatTable([["x"], ["long"]]), "x\n----\nlong");
});

test("right alignment", () => {
  const out = formatTable(
    [
      ["item", "price"],
      ["tea", "1.5"],
      ["cake", "12.25"],
    ],
    ["left", "right"],
  );
  assert.equal(out, ["item | price", "-----+------", "tea  |   1.5", "cake | 12.25"].join("\n"));
});

test("trailing spaces are trimmed", () => {
  const out = formatTable([
    ["k", "note"],
    ["a", ""],
    ["bbb", "x"],
  ]);
  assert.equal(out, ["k   | note", "----+-----", "a   |", "bbb | x"].join("\n"));
});

test("non-string cells are stringified", () => {
  assert.equal(formatTable([["n", "ok"], [42, true]]), "n  | ok\n---+-----\n42 | true");
});

test("empty cells keep their column", () => {
  assert.equal(formatTable([["", "b"], ["", "c"]]), " | b\n-+--\n | c");
});

test("bad rows throw", () => {
  assert.throws(() => formatTable([]));
  assert.throws(() => formatTable([[]]));
  assert.throws(() => formatTable([["a", "b"], ["c"]]));
  assert.throws(() => formatTable("a|b"));
});

test("bad align throws", () => {
  assert.throws(() => formatTable([["a", "b"]], ["left"]));
  assert.throws(() => formatTable([["a"]], ["center"]));
});
