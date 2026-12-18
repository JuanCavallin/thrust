// Plain-text tables with a header row.

export function formatTable(rows, align) {
  if (!Array.isArray(rows) || rows.length === 0) throw new Error("formatTable needs at least a header row");
  const cols = Array.isArray(rows[0]) ? rows[0].length : 0;
  if (cols === 0 || rows.some((r) => !Array.isArray(r) || r.length !== cols)) {
    throw new Error("every row must be an array with the header's non-zero length");
  }
  align ??= Array(cols).fill("left");
  if (!Array.isArray(align) || align.length !== cols || align.some((a) => a !== "left" && a !== "right")) {
    throw new Error("align must give left or right for every column");
  }
  const cells = rows.map((r) => r.map((c) => String(c)));
  const widths = Array.from({ length: cols }, (_, i) => Math.max(...cells.map((r) => r[i].length)));
  const line = (r) =>
    r.map((c, i) => (align[i] === "right" ? c.padStart(widths[i]) : c.padEnd(widths[i]))).join(" | ").trimEnd();
  const rule = widths.map((w) => "-".repeat(w)).join("-+-");
  return [line(cells[0]), rule, ...cells.slice(1).map(line)].join("\n");
}
