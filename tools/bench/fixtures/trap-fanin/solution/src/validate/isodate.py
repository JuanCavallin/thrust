import datetime
import re

DATE = re.compile(r"(\d{4})-(\d{2})-(\d{2})")


def is_valid(s: str) -> bool:
    m = DATE.fullmatch(s)
    if not m:
        return False
    try:
        datetime.date(int(m.group(1)), int(m.group(2)), int(m.group(3)))
    except ValueError:
        return False
    return True
