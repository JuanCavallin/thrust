"""The Vigenere cipher over ASCII letters."""


def vigenere(text: str, key: str, decrypt: bool = False) -> str:
    if not key or not key.isascii() or not key.isalpha():
        raise ValueError("the key must be one or more ASCII letters")
    shifts = [ord(c) - ord("a") for c in key.lower()]
    out = []
    k = 0
    for c in text:
        if c.isascii() and c.isalpha():
            base = ord("A") if c.isupper() else ord("a")
            shift = -shifts[k % len(shifts)] if decrypt else shifts[k % len(shifts)]
            out.append(chr((ord(c) - base + shift) % 26 + base))
            k += 1
        else:
            out.append(c)
    return "".join(out)
