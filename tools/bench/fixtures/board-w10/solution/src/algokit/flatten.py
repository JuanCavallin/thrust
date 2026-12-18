"""Nested dicts to dotted keys and back."""


def flatten(obj: dict, prefix: str = "") -> dict:
    out = {}
    for key, value in obj.items():
        if not isinstance(key, str) or "." in key or key == "":
            raise ValueError(f"bad key: {key!r}")
        path = prefix + key
        if isinstance(value, dict) and value:
            out.update(flatten(value, path + "."))
        else:
            out[path] = value
    return out


def unflatten(flat: dict) -> dict:
    out: dict = {}
    for path, value in flat.items():
        keys = path.split(".")
        node = out
        for key in keys[:-1]:
            node = node.setdefault(key, {})
            if not isinstance(node, dict):
                raise ValueError(f"conflicting key: {path!r}")
        if keys[-1] in node:
            raise ValueError(f"conflicting key: {path!r}")
        node[keys[-1]] = value
    return out
