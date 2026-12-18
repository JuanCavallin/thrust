import re

LOCAL = re.compile(r"[A-Za-z0-9._+-]+")
LABEL = re.compile(r"[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?")


def is_valid(s: str) -> bool:
    if s.count("@") != 1:
        return False
    local, domain = s.split("@")
    labels = domain.split(".")
    return (
        bool(LOCAL.fullmatch(local))
        and len(labels) >= 2
        and all(LABEL.fullmatch(label) for label in labels)
        and labels[-1].isalpha()
        and len(labels[-1]) >= 2
    )
