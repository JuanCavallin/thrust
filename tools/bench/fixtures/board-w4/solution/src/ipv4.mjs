// Dotted-quad IPv4 addresses to and from unsigned 32-bit integers.

export function parseIPv4(s) {
  const parts = s.split(".");
  if (parts.length !== 4) throw new Error(`not an IPv4 address: ${s}`);
  let n = 0;
  for (const p of parts) {
    if (!/^(0|[1-9][0-9]{0,2})$/.test(p) || Number(p) > 255) {
      throw new Error(`bad octet ${JSON.stringify(p)} in ${s}`);
    }
    n = n * 256 + Number(p);
  }
  return n;
}

export function formatIPv4(n) {
  if (!Number.isInteger(n) || n < 0 || n > 0xffffffff) {
    throw new Error(`not a 32-bit unsigned integer: ${n}`);
  }
  return [24, 16, 8, 0].map((shift) => Math.floor(n / 2 ** shift) % 256).join(".");
}
