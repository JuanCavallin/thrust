"""Hidden acceptance tests for trap-fanin: copied in after a run, never shown to it."""

import pytest

from validate import email, hexcolor, ipv4, isodate, phone, semver, zipcode
from validate.check import check


def _all(module, good, bad):
    assert [module.is_valid(s) for s in good] == [True] * len(good)
    assert [module.is_valid(s) for s in bad] == [False] * len(bad)


def test_email():
    _all(email, ["a@b.co", "first.last+tag@mail.example.org", "x_y-z@a-b.io"],
         ["", "a@b", "@b.co", "a@@b.co", "a b@c.de", "a@-b.co", "a@b-.co", "a@b.c", "a@b.c0m", "a@.co"])


def test_ipv4():
    _all(ipv4, ["0.0.0.0", "192.168.1.1", "255.255.255.255"],
         ["256.1.1.1", "1.2.3", "1.2.3.4.5", "01.2.3.4", "1.2.3.a", "1..3.4", " 1.2.3.4", "1.2.3.-4"])


def test_hexcolor():
    _all(hexcolor, ["#fff", "#A1b2C3", "#000000"], ["fff", "#ffff", "#ggg", "#12345", "#1234567", ""])


def test_isodate():
    _all(isodate, ["2024-02-29", "1999-12-31", "0001-01-01"],
         ["2023-02-29", "2024-13-01", "2024-1-01", "24-01-01", "2024-01-32", "2024/01/01", "2024-00-10"])


def test_zipcode():
    _all(zipcode, ["12345", "12345-6789", "00000"], ["1234", "123456", "12345-678", "12345 6789", "abcde"])


def test_phone():
    _all(phone, ["+14155550123", "+4930123456", "+123456789012345"],
         ["14155550123", "+0123456789", "+1234567", "+1234567890123456", "+1 415 555 0123"])


def test_semver():
    _all(semver, ["0.0.0", "1.2.3", "10.20.30"], ["1.2", "1.2.3.4", "01.2.3", "1.02.3", "v1.2.3", "1.2.x", "1.2.3-rc1"])


SCHEMA = {"mail": "email", "ip": "ipv4", "color": "hexcolor", "born": "date", "zip": "zip", "tel": "phone", "ver": "semver"}


def test_check_all_valid():
    record = {"mail": "a@b.co", "ip": "10.0.0.1", "color": "#abc", "born": "2000-01-01",
              "zip": "12345", "tel": "+14155550123", "ver": "1.0.0", "extra": "ignored"}
    assert check(record, SCHEMA) == {}


def test_check_missing_and_invalid_in_schema_order():
    record = {"ver": "1.0", "mail": "nope", "ip": "10.0.0.1", "zip": "12345"}
    result = check(record, SCHEMA)
    assert result == {"mail": "invalid", "color": "missing", "born": "missing", "tel": "missing", "ver": "invalid"}
    assert list(result) == ["mail", "color", "born", "tel", "ver"]


def test_check_unknown_validator():
    with pytest.raises(ValueError):
        check({}, {"x": "uuid"})
    with pytest.raises(ValueError):
        check({"x": "a@b.co"}, {"x": "email", "y": "nope"})
