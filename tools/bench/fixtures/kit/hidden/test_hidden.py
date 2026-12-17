"""Hidden acceptance tests for the kit benchmark: copied in after a run, never shown to it."""

import os
import subprocess
import sys
from pathlib import Path

import pytest

from kit.bases import from_base, to_base
from kit.cli import main
from kit.csvline import parse_line
from kit.duration import format_duration, parse_duration
from kit.roman import from_roman, to_roman
from kit.slug import slugify
from kit.wrap import wrap


@pytest.mark.parametrize(
    "text,want",
    [
        ("Héllo, Wörld!", "hello-world"),
        ("  --A__B--  ", "a-b"),
        ("", ""),
        ("!!!", ""),
        ("Ünïcödé 2026 Ready", "unicode-2026-ready"),
        ("x日本y", "xy"),
    ],
)
def test_slugify(text, want):
    assert slugify(text) == want


@pytest.mark.parametrize("n,s", [(1, "I"), (4, "IV"), (9, "IX"), (14, "XIV"), (40, "XL"),
                                 (90, "XC"), (400, "CD"), (1994, "MCMXCIV"), (3999, "MMMCMXCIX")])
def test_roman_round_trip(n, s):
    assert to_roman(n) == s
    assert from_roman(s) == n


@pytest.mark.parametrize("n", [0, -1, 4000])
def test_to_roman_range(n):
    with pytest.raises(ValueError):
        to_roman(n)


@pytest.mark.parametrize("s", ["", "IIII", "iv", "IC", "VV", "MMMM", "X I"])
def test_from_roman_rejects_non_canonical(s):
    with pytest.raises(ValueError):
        from_roman(s)


def test_wrap_greedy():
    assert wrap("the quick brown fox jumps over the lazy dog", 10) == [
        "the quick", "brown fox", "jumps over", "the lazy", "dog",
    ]


def test_wrap_long_word_alone_and_exact_fit():
    assert wrap("a supercalifragilistic b", 5) == ["a", "supercalifragilistic", "b"]
    assert wrap("ab cd", 5) == ["ab cd"]
    assert wrap("  \n ", 3) == []


def test_wrap_bad_width():
    with pytest.raises(ValueError):
        wrap("a", 0)


@pytest.mark.parametrize(
    "line,want",
    [
        ("", [""]),
        ("a,,b", ["a", "", "b"]),
        ('a,"b,""c""",', ["a", 'b,"c"', ""]),
        (' x , y ', [" x ", " y "]),
        ('""', [""]),
        ('"a",b', ["a", "b"]),
    ],
)
def test_parse_line(line, want):
    assert parse_line(line) == want


@pytest.mark.parametrize("line", ['"abc', '"a"b', 'a"b', '"a""', 'x,"y'])
def test_parse_line_errors(line):
    with pytest.raises(ValueError):
        parse_line(line)


@pytest.mark.parametrize("s,n", [("1h30m", 5400), ("45s", 45), ("2d", 172800),
                                 ("1d2h3m4s", 93784), ("0s", 0), ("90m", 5400)])
def test_parse_duration(s, n):
    assert parse_duration(s) == n


@pytest.mark.parametrize("s", ["", "1x", "30m1h", "1h1h", "h", "1 h", "-1s", "1.5h"])
def test_parse_duration_errors(s):
    with pytest.raises(ValueError):
        parse_duration(s)


@pytest.mark.parametrize("n,s", [(3661, "1h1m1s"), (0, "0s"), (86400, "1d"),
                                 (90061, "1d1h1m1s"), (60, "1m")])
def test_format_duration(n, s):
    assert format_duration(n) == s


def test_format_duration_negative():
    with pytest.raises(ValueError):
        format_duration(-1)


@pytest.mark.parametrize("n,b,s", [(0, 2, "0"), (255, 16, "ff"), (-255, 16, "-ff"),
                                   (35, 36, "z"), (5, 2, "101")])
def test_bases_round_trip(n, b, s):
    assert to_base(n, b) == s
    assert from_base(s, b) == n


def test_from_base_case_insensitive():
    assert from_base("FF", 16) == 255


@pytest.mark.parametrize("call", [
    lambda: to_base(1, 1), lambda: to_base(1, 37), lambda: from_base("1", 37),
    lambda: from_base("2", 2), lambda: from_base("", 10), lambda: from_base("-", 10),
    lambda: from_base("1g", 16),
])
def test_bases_errors(call):
    with pytest.raises(ValueError):
        call()


def run_cli(argv, capsys):
    code = main(argv)
    cap = capsys.readouterr()
    return code, cap.out, cap.err


def test_cli_slug(capsys):
    assert run_cli(["slug", "Héllo,", "Wörld!"], capsys) == (0, "hello-world\n", "")


def test_cli_roman_both_ways(capsys):
    assert run_cli(["roman", "1994"], capsys)[:2] == (0, "MCMXCIV\n")
    assert run_cli(["roman", "XIV"], capsys)[:2] == (0, "14\n")


def test_cli_wrap(capsys):
    assert run_cli(["wrap", "5", "ab", "cd", "efg"], capsys)[:2] == (0, "ab cd\nefg\n")


def test_cli_duration_both_ways(capsys):
    assert run_cli(["duration", "3661"], capsys)[:2] == (0, "1h1m1s\n")
    assert run_cli(["duration", "1h30m"], capsys)[:2] == (0, "5400\n")


def test_cli_base(capsys):
    assert run_cli(["base", "ff", "16", "2"], capsys)[:2] == (0, "11111111\n")


def test_cli_value_error(capsys):
    code, out, err = run_cli(["roman", "IIII"], capsys)
    assert (code, out) == (1, "")
    assert err.startswith("error: ") and err.endswith("\n")


def test_cli_usage_error():
    with pytest.raises(SystemExit) as e:
        main(["wrap", "x", "a"])
    assert e.value.code == 2


def test_python_dash_m(tmp_path):
    root = Path(__file__).resolve().parents[1]
    env = dict(os.environ, PYTHONPATH=str(root / "src"))
    r = subprocess.run([sys.executable, "-m", "kit", "base", "10", "10", "2"], capture_output=True,
                       text=True, env=env, cwd=tmp_path, timeout=60)
    assert (r.returncode, r.stdout) == (0, "1010\n"), r.stderr
