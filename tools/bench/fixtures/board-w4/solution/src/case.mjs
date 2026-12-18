// Identifier case conversion.

export function splitWords(s) {
  const words = [];
  for (const chunk of s.split(/[^A-Za-z0-9]+/)) {
    if (chunk === "") continue;
    // A new word starts at an upper-case letter that follows a lower-case letter or a digit.
    words.push(...chunk.split(/(?<=[a-z0-9])(?=[A-Z])/));
  }
  return words;
}

export function toCamel(s) {
  return splitWords(s)
    .map((w, i) => (i === 0 ? w.toLowerCase() : w[0].toUpperCase() + w.slice(1).toLowerCase()))
    .join("");
}

export function toSnake(s) {
  return splitWords(s)
    .map((w) => w.toLowerCase())
    .join("_");
}
