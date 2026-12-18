"""Bracket balance."""

PAIRS = {")": "(", "]": "[", "}": "{"}


def first_unbalanced(s: str) -> int:
    stack: list[int] = []
    for i, c in enumerate(s):
        if c in "([{":
            stack.append(i)
        elif c in PAIRS:
            if not stack or s[stack[-1]] != PAIRS[c]:
                return i
            stack.pop()
    return stack[0] if stack else -1


def is_balanced(s: str) -> bool:
    return first_unbalanced(s) == -1
