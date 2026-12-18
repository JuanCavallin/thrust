// The Luhn mod-10 checksum.

function luhnSum(digits, double) {
  let sum = 0;
  for (let i = digits.length - 1; i >= 0; i--) {
    let d = Number(digits[i]);
    if (double) {
      d *= 2;
      if (d > 9) d -= 9;
    }
    sum += d;
    double = !double;
  }
  return sum;
}

export function luhnValid(s) {
  if (typeof s !== "string" || !/^[0-9 ]*$/.test(s)) return false;
  const digits = s.replace(/ /g, "");
  if (digits.length < 2) return false;
  return luhnSum(digits, false) % 10 === 0;
}

export function luhnCheckDigit(digits) {
  if (typeof digits !== "string" || !/^[0-9]+$/.test(digits)) {
    throw new Error("luhnCheckDigit needs one or more digits");
  }
  return String((10 - (luhnSum(digits, true) % 10)) % 10);
}
