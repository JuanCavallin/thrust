"""Resolves ${key} and ${section.key} references between config values."""

import re

from cfg.parse import parse

REF = re.compile(r"\$\{([^}]*)\}")


def resolve(data: dict[str, dict[str, str]]) -> dict[str, dict[str, str]]:
    done: dict[tuple[str, str], str] = {}

    def value(section: str, key: str, stack: tuple) -> str:
        if (section, key) in done:
            return done[(section, key)]
        if section not in data or key not in data[section]:
            raise ValueError(f"unknown reference {section}.{key}")
        if (section, key) in stack:
            raise ValueError(f"reference cycle at {section}.{key}")
        stack = stack + ((section, key),)

        def sub(m: re.Match) -> str:
            name = m.group(1)
            if "." in name:
                other, other_key = name.split(".", 1)
            else:
                other, other_key = section, name
            return value(other, other_key, stack)

        result = REF.sub(sub, data[section][key])
        done[(section, key)] = result
        return result

    return {s: {k: value(s, k, ()) for k in keys} for s, keys in data.items()}


def load(text: str) -> dict[str, dict[str, str]]:
    return resolve(parse(text))
