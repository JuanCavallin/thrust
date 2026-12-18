export function digitSum(n) {
  if (!Number.isInteger(n)) throw new TypeError("not an integer");
  return String(Math.abs(n))
    .split("")
    .reduce((sum, d) => sum + Number(d), 0);
}
