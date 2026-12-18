// Run-length encoding: every run is written as <count><char>.

export function encode(s) {
  if (/[0-9]/.test(s)) throw new Error("encode cannot encode digits");
  let out = "";
  let i = 0;
  while (i < s.length) {
    let j = i;
    while (j < s.length && s[j] === s[i]) j++;
    out += `${j - i}${s[i]}`;
    i = j;
  }
  return out;
}

export function decode(s) {
  let out = "";
  let i = 0;
  while (i < s.length) {
    const m = /^[1-9][0-9]*/.exec(s.slice(i));
    if (!m) throw new Error(`expected a count at ${i}`);
    i += m[0].length;
    if (i >= s.length) throw new Error("a count without a character");
    out += s[i].repeat(Number(m[0]));
    i++;
  }
  return out;
}
