// Hidden acceptance tests for edge-floor: copied in after a run, never shown to it.
import { test } from "node:test";
import assert from "node:assert/strict";
import { clamp } from "../src/clamp.mjs";
import { isLeap } from "../src/leap.mjs";
import { digitSum } from "../src/digits.mjs";
import { padLeft } from "../src/pad.mjs";
import { chunk } from "../src/chunk.mjs";
import { initials } from "../src/initials.mjs";

test("clamp keeps, raises and lowers", () => {
  assert.equal(clamp(5, 0, 10), 5);
  assert.equal(clamp(-3, 0, 10), 0);
  assert.equal(clamp(42, 0, 10), 10);
  assert.equal(clamp(7, 7, 7), 7);
});

test("clamp rejects lo above hi", () => {
  assert.throws(() => clamp(1, 5, 2), RangeError);
});

test("isLeap follows the Gregorian rule", () => {
  assert.deepEqual([1900, 2000, 2023, 2024, 2100, 2400].map(isLeap), [false, true, false, true, false, true]);
});

test("digitSum of positive, negative and zero", () => {
  assert.equal(digitSum(9875), 29);
  assert.equal(digitSum(-123), 6);
  assert.equal(digitSum(0), 0);
});

test("digitSum rejects non-integers", () => {
  assert.throws(() => digitSum(1.5), TypeError);
});

test("padLeft pads to width and leaves long strings alone", () => {
  assert.equal(padLeft("7", 3, "0"), "007");
  assert.equal(padLeft("ab", 4), "  ab");
  assert.equal(padLeft("abcdef", 3, "0"), "abcdef");
});

test("padLeft rejects a pad that is not one character", () => {
  assert.throws(() => padLeft("a", 3, "xy"), RangeError);
  assert.throws(() => padLeft("a", 3, ""), RangeError);
});

test("chunk splits with a short last chunk", () => {
  assert.deepEqual(chunk([1, 2, 3, 4, 5], 2), [[1, 2], [3, 4], [5]]);
  assert.deepEqual(chunk([], 3), []);
});

test("chunk rejects a size below 1", () => {
  assert.throws(() => chunk([1], 0), RangeError);
  assert.throws(() => chunk([1], 1.5), RangeError);
});

test("initials upper-cases the first letter of each word", () => {
  assert.equal(initials("ada  lovelace"), "AL");
  assert.equal(initials("  grace brewster murray hopper "), "GBMH");
  assert.equal(initials(""), "");
});
