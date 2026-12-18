"""Checks a record's fields against a schema of validator names."""

from validate import email, hexcolor, ipv4, isodate, phone, semver, zipcode

VALIDATORS = {
    "email": email.is_valid,
    "ipv4": ipv4.is_valid,
    "hexcolor": hexcolor.is_valid,
    "date": isodate.is_valid,
    "zip": zipcode.is_valid,
    "phone": phone.is_valid,
    "semver": semver.is_valid,
}


def check(record: dict[str, str], schema: dict[str, str]) -> dict[str, str]:
    for kind in schema.values():
        if kind not in VALIDATORS:
            raise ValueError(f"unknown validator {kind}")
    errors = {}
    for field, kind in schema.items():
        if field not in record:
            errors[field] = "missing"
        elif not VALIDATORS[kind](record[field]):
            errors[field] = "invalid"
    return errors
