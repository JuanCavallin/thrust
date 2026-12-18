// Hidden acceptance tests for the board-w4 benchmark: copied in after a run, never shown to it.
import assert from "node:assert/strict";
import { test } from "node:test";

import { splitWords, toCamel, toSnake } from "../src/case.mjs";
import { luhnCheckDigit, luhnValid } from "../src/luhn.mjs";
import { decode, encode } from "../src/rle.mjs";
import { formatIPv4, parseIPv4 } from "../src/ipv4.mjs";

const show = (x) => JSON.stringify(x);

for (const [input, want] of [
  ["parseHTTPResponse2Fast", ["parse", "HTTPResponse2", "Fast"]],
  ["--hello__world  again", ["hello", "world", "again"]],
  ["v2Beta", ["v2", "Beta"]],
  ["!!!", []],
]) {
  test(`case: splitWords ${show(input)}`, () => assert.deepEqual(splitWords(input), want));
}

for (const [input, want] of [
  ["hello world", "helloWorld"],
  ["Hello_WORLD-again", "helloWorldAgain"],
  ["", ""],
]) {
  test(`case: toCamel ${show(input)}`, () => assert.equal(toCamel(input), want));
}

for (const [input, want] of [
  ["helloWorld", "hello_world"],
  ["Already_snake case", "already_snake_case"],
  ["item2Count", "item2_count"],
]) {
  test(`case: toSnake ${show(input)}`, () => assert.equal(toSnake(input), want));
}

for (const [input, want] of [
  ["4539 3195 0343 6467", true],
  ["79927398713", true],
  ["059", true],
  ["0 0", true],
  ["79927398710", false],
  ["0", false],
  [" 0 ", false],
  ["", false],
  ["059a", false],
  ["05-9", false],
]) {
  test(`luhn: luhnValid ${show(input)}`, () => assert.equal(luhnValid(input), want));
}

test("luhn: luhnCheckDigit", () => {
  assert.equal(luhnCheckDigit("7992739871"), "3");
  assert.equal(luhnCheckDigit("05"), "9");
  assert.equal(luhnCheckDigit("0"), "0");
});

test("luhn: luhnCheckDigit errors", () => {
  assert.throws(() => luhnCheckDigit(""));
  assert.throws(() => luhnCheckDigit("12 3"));
});

for (const [input, want] of [
  ["aaab", "3a1b"],
  ["", ""],
  ["abba", "1a2b1a"],
  ["  !!!!!!!!!!!!", "2 12!"],
]) {
  test(`rle: encode ${show(input)}`, () => assert.equal(encode(input), want));
}

test("rle: encode rejects digits", () => assert.throws(() => encode("a1")));

test("rle: decode", () => {
  assert.equal(decode("3a1b"), "aaab");
  assert.equal(decode(""), "");
  assert.equal(decode("12x"), "xxxxxxxxxxxx");
  assert.equal(decode(encode("hello  world")), "hello  world");
});

for (const bad of ["a", "3", "0a", "2a3", "01a"]) {
  test(`rle: decode rejects ${show(bad)}`, () => assert.throws(() => decode(bad)));
}

for (const [input, want] of [
  ["0.0.0.0", 0],
  ["192.168.1.1", 3232235777],
  ["255.255.255.255", 4294967295],
  ["10.0.0.1", 167772161],
]) {
  test(`ipv4: parseIPv4 ${show(input)}`, () => assert.equal(parseIPv4(input), want));
}

test("ipv4: parseIPv4 errors", () => {
  for (const bad of ["", "1.2.3", "1.2.3.4.5", "256.0.0.1", "01.2.3.4", "1.2.3.-4", "1..2.3", " 1.2.3.4", "1.2.3.4 ", "+1.2.3.4", "a.b.c.d"]) {
    assert.throws(() => parseIPv4(bad), undefined, bad);
  }
});

test("ipv4: formatIPv4", () => {
  assert.equal(formatIPv4(0), "0.0.0.0");
  assert.equal(formatIPv4(3232235777), "192.168.1.1");
  assert.equal(formatIPv4(4294967295), "255.255.255.255");
});

test("ipv4: formatIPv4 errors", () => {
  assert.throws(() => formatIPv4(-1));
  assert.throws(() => formatIPv4(4294967296));
  assert.throws(() => formatIPv4(1.5));
});
