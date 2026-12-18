export function padLeft(s, width, ch = " ") {
  if (ch.length !== 1) throw new RangeError("pad character must be one character");
  return s.length >= width ? s : ch.repeat(width - s.length) + s;
}
