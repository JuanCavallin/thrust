export function clamp(x, lo, hi) {
  if (lo > hi) throw new RangeError("lo is above hi");
  return Math.min(Math.max(x, lo), hi);
}
