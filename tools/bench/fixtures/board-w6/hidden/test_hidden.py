"""Hidden acceptance tests for the board-w6 benchmark: copied in after a run, never shown to it."""

import pytest

from fmtkit.isbn import isbn10_to_13, isbn10_valid, isbn13_valid
from fmtkit.matrix import matmul, transpose
from fmtkit.ordinal import ordinal
from fmtkit.report import size_report
from fmtkit.sizes import format_bytes
from fmtkit.temperature import convert
from fmtkit.titles import title_case


@pytest.mark.parametrize(
    "n,want",
    [(0, "0 B"), (1023, "1023 B"), (1024, "1.0 KiB"), (1536, "1.5 KiB"), (10 * 1024**2, "10.0 MiB"),
     (3 * 1024**3 + 1024**3 // 5, "3.2 GiB"), (5 * 1024**5, "5120.0 TiB")],
)
def test_format_bytes(n, want):
    assert format_bytes(n) == want


def test_format_bytes_negative():
    with pytest.raises(ValueError):
        format_bytes(-1)


@pytest.mark.parametrize(
    "n,want",
    [(0, "0th"), (1, "1st"), (2, "2nd"), (3, "3rd"), (4, "4th"), (11, "11th"), (12, "12th"),
     (13, "13th"), (21, "21st"), (102, "102nd"), (111, "111th"), (1013, "1013th")],
)
def test_ordinal(n, want):
    assert ordinal(n) == want


def test_ordinal_negative():
    with pytest.raises(ValueError):
        ordinal(-1)


@pytest.mark.parametrize(
    "text,want",
    [
        ("the lord of the rings", "The Lord of the Rings"),
        ("  a TALE   of two CITIES ", "A Tale of Two Cities"),
        ("what it was made of", "What It Was Made Of"),
        ("and", "And"),
        ("", ""),
        ("o'neil AND mcDONALD", "O'neil and Mcdonald"),
    ],
)
def test_title_case(text, want):
    assert title_case(text) == want


@pytest.mark.parametrize(
    "s,want",
    [("0-306-40615-2", True), ("0306406152", True), ("0-8044-2957-X", True), ("0-306-40615-3", False),
     ("0-8044-2957-x", False), ("030640615", False), ("X306406152", False)],
)
def test_isbn10_valid(s, want):
    assert isbn10_valid(s) is want


@pytest.mark.parametrize(
    "s,want",
    [("978-0-306-40615-7", True), ("9780306406157", True), ("9780306406158", False),
     ("978030640615", False), ("978-0-306-40615-X", False)],
)
def test_isbn13_valid(s, want):
    assert isbn13_valid(s) is want


def test_isbn10_to_13():
    assert isbn10_to_13("0-306-40615-2") == "9780306406157"
    assert isbn10_to_13("080442957X") == "9780804429573"
    with pytest.raises(ValueError):
        isbn10_to_13("0306406153")


def test_transpose():
    assert transpose([[1, 2, 3], [4, 5, 6]]) == [[1, 4], [2, 5], [3, 6]]
    assert transpose([[7]]) == [[7]]
    assert transpose([]) == []


def test_matmul():
    assert matmul([[1, 2], [3, 4]], [[5, 6], [7, 8]]) == [[19, 22], [43, 50]]
    assert matmul([[1, 2, 3]], [[1], [2], [3]]) == [[14]]
    assert matmul([[2]], [[1, 2, 3]]) == [[2, 4, 6]]


@pytest.mark.parametrize(
    "call",
    [lambda: transpose([[1, 2], [3]]), lambda: transpose([[]]), lambda: matmul([[1, 2]], [[1, 2]]),
     lambda: matmul([], [[1]]), lambda: matmul([[1], [2, 3]], [[1]])],
)
def test_matrix_errors(call):
    with pytest.raises(ValueError):
        call()


@pytest.mark.parametrize(
    "value,src,dst,want",
    [(100, "C", "F", 212), (32, "F", "C", 0), (0, "K", "C", -273.15), (-40, "F", "C", -40),
     (300, "K", "F", 80.33), (25, "C", "C", 25)],
)
def test_convert(value, src, dst, want):
    assert convert(value, src, dst) == pytest.approx(want, abs=0.01)


@pytest.mark.parametrize("value,src,dst", [(-1, "K", "C"), (-274, "C", "K"), (-460, "F", "C"), (1, "X", "C"), (1, "C", "R")])
def test_convert_errors(value, src, dst):
    with pytest.raises(ValueError):
        convert(value, src, dst)


def test_size_report():
    files = {"b.txt": 2048, "a.bin": 2048, "big.iso": 3 * 1024**3, "tiny": 12}
    assert size_report(files) == [
        "1st: big.iso (3.0 GiB)",
        "2nd: a.bin (2.0 KiB)",
        "3rd: b.txt (2.0 KiB)",
        "4th: tiny (12 B)",
    ]


def test_size_report_empty():
    assert size_report({}) == []
