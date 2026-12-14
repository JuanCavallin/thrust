// Golden-output normalizer. A line-for-line twin of `xtask/src/golden.rs`: both run the shared
// vectors in `tests/golden/normalize-cases.json`, so a change here needs the same change there.
//
// Three passes, in this order:
//   1. temp paths -> `<repo>`, `<wt1>`, `<db>`, `<tmp>` ... (ASCII case-insensitive; native,
//      forward-slash, JSON-escaped and doubly JSON-escaped spellings), and literals such as
//      the CLI prefix -> `<cli>` (case-sensitive; raw or JSON-escaped), longest candidate
//      first. Backslash separators right after a matched path become `/`;
//   2. `x_<uuid>` ids -> `<x1>`, `<x2>` numbered per prefix by first appearance in the scenario;
//      other uuids -> `<uuid>`;
//   3. ISO-8601 timestamps -> `<ts>`.

const PATH_CHAR = /^[A-Za-z0-9._\-~/+@]$/;
const HEX = /^[0-9a-fA-F]$/;
const LOWER_HEX = /^[0-9a-f]$/;
const DIGIT = /^[0-9]$/;
const WORD = /^[A-Za-z0-9_]$/;
const ALNUM = /^[A-Za-z0-9]$/;

/** A context for one scenario: paths and literals to replace, and the id table it fills. */
export function makeCtx() {
  return { candidates: [], ids: new Map(), rev: new Map(), counters: new Map(), names: new Map() };
}

/** Registers a path under `name` (placeholder `<name>`). */
export function addPath(ctx, name, path) {
  const placeholder = `<${name}>`;
  ctx.names.set(name, path);
  const variants = [{ text: path, sep: path.includes('\\') ? '\\' : '/' }];
  if (path.includes('\\')) {
    variants.push({ text: path.replaceAll('\\', '/'), sep: '/' });
    variants.push({ text: path.replaceAll('\\', '\\\\'), sep: '\\\\' });
    // JSON inside a JSON string, e.g. hook input kept as text in an event's data.
    variants.push({ text: path.replaceAll('\\', '\\\\\\\\'), sep: '\\\\\\\\' });
  }
  for (const v of variants) ctx.candidates.push({ ...v, placeholder, path: true });
  sortCandidates(ctx);
}

/** Registers a literal string (e.g. the CLI prefix) under `name`. */
export function addLiteral(ctx, name, text) {
  const placeholder = `<${name}>`;
  ctx.names.set(name, text);
  const json = JSON.stringify(text).slice(1, -1);
  ctx.candidates.push({ text, sep: '', placeholder, path: false });
  if (json !== text) ctx.candidates.push({ text: json, sep: '', placeholder, path: false });
  sortCandidates(ctx);
}

function sortCandidates(ctx) {
  // Stable: equal lengths keep registration order, the same as Rust's sort_by.
  ctx.candidates.sort((a, b) => b.text.length - a.text.length);
}

const lowerAscii = (c) => (c >= 'A' && c <= 'Z' ? String.fromCharCode(c.charCodeAt(0) + 32) : c);

function matchesAt(s, i, cand) {
  if (i + cand.text.length > s.length) return false;
  for (let k = 0; k < cand.text.length; k++) {
    const a = s[i + k];
    const b = cand.text[k];
    if (cand.path ? lowerAscii(a) !== lowerAscii(b) : a !== b) return false;
  }
  return true;
}

function replacePaths(s, ctx) {
  let out = '';
  let i = 0;
  outer: while (i < s.length) {
    for (const cand of ctx.candidates) {
      if (!matchesAt(s, i, cand)) continue;
      out += cand.placeholder;
      i += cand.text.length;
      if (cand.path) {
        for (;;) {
          if (cand.sep !== '/' && s.startsWith(cand.sep, i)) {
            out += '/';
            i += cand.sep.length;
          } else if (i < s.length && PATH_CHAR.test(s[i])) {
            out += s[i];
            i++;
          } else break;
        }
      }
      continue outer;
    }
    out += s[i];
    i++;
  }
  return out;
}

function isUuidAt(s, i, hex) {
  if (i + 36 > s.length) return false;
  for (let k = 0; k < 36; k++) {
    const c = s[i + k];
    if (k === 8 || k === 13 || k === 18 || k === 23) {
      if (c !== '-') return false;
    } else if (!hex.test(c)) return false;
  }
  return true;
}

function replaceIds(s, ctx) {
  let out = '';
  let i = 0;
  while (i < s.length) {
    const boundary = i === 0 || !WORD.test(s[i - 1]);
    const c = s[i];
    if (
      boundary &&
      c >= 'a' &&
      c <= 'z' &&
      s[i + 1] === '_' &&
      isUuidAt(s, i + 2, LOWER_HEX) &&
      !(i + 38 < s.length && ALNUM.test(s[i + 38]))
    ) {
      const raw = s.slice(i, i + 38);
      let ph = ctx.ids.get(raw);
      if (!ph) {
        const n = (ctx.counters.get(c) ?? 0) + 1;
        ctx.counters.set(c, n);
        ph = `<${c}${n}>`;
        ctx.ids.set(raw, ph);
        ctx.rev.set(ph.slice(1, -1), raw);
      }
      out += ph;
      i += 38;
      continue;
    }
    if (
      (i === 0 || !ALNUM.test(s[i - 1])) &&
      isUuidAt(s, i, HEX) &&
      !(i + 36 < s.length && ALNUM.test(s[i + 36]))
    ) {
      out += '<uuid>';
      i += 36;
      continue;
    }
    out += c;
    i++;
  }
  return out;
}

function digitsAt(s, i, n) {
  for (let k = 0; k < n; k++) if (!(i + k < s.length && DIGIT.test(s[i + k]))) return false;
  return true;
}

/** Length of an ISO-8601 timestamp starting at `i`, or 0. */
function timestampAt(s, i) {
  if (i > 0 && DIGIT.test(s[i - 1])) return 0;
  const shape = 'dddd-dd-ddTdd:dd:dd';
  for (let k = 0; k < shape.length; k++) {
    const c = s[i + k];
    if (c === undefined) return 0;
    if (shape[k] === 'd' ? !DIGIT.test(c) : c !== shape[k]) return 0;
  }
  let j = i + shape.length;
  if (s[j] === '.' && digitsAt(s, j + 1, 1)) {
    j++;
    while (j < s.length && DIGIT.test(s[j])) j++;
  }
  if (s[j] === 'Z') j++;
  else if ((s[j] === '+' || s[j] === '-') && digitsAt(s, j + 1, 2) && s[j + 3] === ':' && digitsAt(s, j + 4, 2))
    j += 6;
  return j - i;
}

function replaceTimestamps(s) {
  let out = '';
  let i = 0;
  while (i < s.length) {
    const n = timestampAt(s, i);
    if (n) {
      out += '<ts>';
      i += n;
    } else {
      out += s[i];
      i++;
    }
  }
  return out;
}

/** Normalizes one output. Ids seen for the first time are numbered and remembered in `ctx`. */
export function normalize(raw, ctx) {
  return replaceTimestamps(replaceIds(replacePaths(raw, ctx), ctx));
}

/** Replaces `<name>` placeholders of known paths, literals and ids with their raw values. */
export function expand(s, ctx) {
  return s.replace(/<([a-z][a-z0-9]*)>/g, (m, name) => ctx.names.get(name) ?? ctx.rev.get(name) ?? m);
}
