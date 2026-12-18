"""Writes sections back out as config text."""


def dumps(data: dict[str, dict[str, str]]) -> str:
    blocks = []
    for name, keys in data.items():
        lines = [f"[{name}]"] + [f"{k} = {v}" for k, v in keys.items()]
        blocks.append("\n".join(lines) + "\n")
    return "\n".join(blocks)
