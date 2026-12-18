"""Writing INI text."""


def _check(text: str, what: str, banned: str) -> None:
    if not text or text != text.strip() or any(c in text for c in banned):
        raise ValueError(f"bad {what}: {text!r}")


def dump_ini(data: dict[str, dict[str, str]]) -> str:
    blocks = []
    for name, section in data.items():
        _check(name, "section name", "[]\n\r")
        lines = [f"[{name}]"]
        for key, value in section.items():
            _check(key, "key", "=\n\r")
            if key[0] in ";#[" or value != value.strip() or "\n" in value or "\r" in value:
                raise ValueError(f"bad key or value: {key!r} = {value!r}")
            lines.append(f"{key} = {value}")
        blocks.append("\n".join(lines) + "\n")
    return "\n".join(blocks)
