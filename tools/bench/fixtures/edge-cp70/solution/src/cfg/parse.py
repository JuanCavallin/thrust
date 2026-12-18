"""Parses config text into sections of string keys and values."""

from cfg.lines import split_lines


def parse(text: str) -> dict[str, dict[str, str]]:
    data: dict[str, dict[str, str]] = {}
    section = None
    for number, line in split_lines(text):
        if line.startswith("[") and line.endswith("]"):
            name = line[1:-1].strip()
            if not name:
                raise ValueError(f"line {number}: empty section name")
            if name in data:
                raise ValueError(f"line {number}: repeated section {name}")
            data[name] = {}
            section = data[name]
            continue
        if "=" not in line:
            raise ValueError(f"line {number}: expected [section] or key = value")
        key, value = line.split("=", 1)
        key, value = key.strip(), value.strip()
        if not key:
            raise ValueError(f"line {number}: empty key")
        if section is None:
            raise ValueError(f"line {number}: key outside a section")
        if key in section:
            raise ValueError(f"line {number}: duplicate key {key}")
        section[key] = value
    return data
