"""Reading INI text."""


def parse_ini(text: str) -> dict[str, dict[str, str]]:
    data: dict[str, dict[str, str]] = {}
    section = None
    for number, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if not line or line[0] in ";#":
            continue
        if line.startswith("[") and line.endswith("]"):
            name = line[1:-1].strip()
            if not name or name in data:
                raise ValueError(f"line {number}: empty or repeated section {name!r}")
            section = data[name] = {}
        elif "=" in line:
            key, _, value = line.partition("=")
            key = key.strip()
            if section is None or not key or key in section:
                raise ValueError(f"line {number}: key {key!r} outside a section, empty or repeated")
            section[key] = value.strip()
        else:
            raise ValueError(f"line {number}: not a section, key or comment: {raw!r}")
    return data
