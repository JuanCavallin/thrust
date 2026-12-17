"""Hidden acceptance tests for the textstats benchmark: copied in after a run, never shown to it."""

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

from textstats.cli import main
from textstats.freq import top_words
from textstats.readability import flesch, sentences, syllables
from textstats.tokens import tokenize

TEXT = (
    "The cat sat on the mat. The quick brown fox jumps over the lazy dog! "
    "Did the bird sing a beautiful song? It did."
)


def test_tokenize_example():
    assert tokenize("Don't STOP, it's 2 late!") == ["don't", "stop", "it's", "2", "late"]


def test_tokenize_non_ascii_and_apostrophes():
    assert tokenize("Café naïve x'y 'quoted' rock'n'roll 3.14") == [
        "caf", "na", "ve", "x'y", "quoted", "rock'n'roll", "3", "14",
    ]


def test_tokenize_empty():
    assert tokenize("") == []
    assert tokenize("... !!") == []


def test_top_words_order_and_ties():
    t = "The cat sat on the mat. The dog sat too! Did the bird sing? It did."
    assert top_words(t, 3) == [("the", 4), ("did", 2), ("sat", 2)]


def test_top_words_stopwords_case_insensitive():
    t = "The cat sat on the mat. The dog sat too! Did the bird sing? It did."
    assert top_words(t, 3, ["THE", "sat"]) == [("did", 2), ("bird", 1), ("cat", 1)]


def test_top_words_non_positive_n():
    assert top_words("a a b", 0) == []
    assert top_words("a a b", -3) == []


def test_top_words_more_than_available():
    assert top_words("b a b", 10) == [("b", 2), ("a", 1)]


def test_sentences_examples():
    assert sentences("Hi there. How are you?? Fine") == ["Hi there.", "How are you??", "Fine"]
    assert sentences("Wait... what?! ok") == ["Wait...", "what?!", "ok"]


def test_sentences_drop_empty_and_tokenless():
    assert sentences("...") == []
    assert sentences("Hi. ?! . Bye.") == ["Hi.", "Bye."]


@pytest.mark.parametrize(
    "word,count",
    [("make", 1), ("table", 1), ("rhythm", 1), ("the", 1), ("queue", 1), ("beautiful", 3),
     ("e", 1), ("yes", 1), ("fly", 1), ("a", 1), ("Reading", 2), ("conference", 3)],
)
def test_syllables(word, count):
    assert syllables(word) == count


def test_flesch_values():
    f = flesch(TEXT)
    assert (f["sentences"], f["words"], f["syllables"]) == (4, 24, 28)
    assert f["flesch"] == pytest.approx(102.045, abs=0.006)
    assert f["flesch"] == round(f["flesch"], 2)


def test_flesch_single_sentence_without_punctuation():
    assert flesch("no punctuation here") == {
        "sentences": 1, "words": 3, "syllables": 5, "flesch": pytest.approx(62.79, abs=0.006),
    }


def test_flesch_empty():
    for t in ("", "...", "   "):
        f = flesch(t)
        assert f == {"sentences": 0, "words": 0, "syllables": 0, "flesch": 0.0}
        assert isinstance(f["flesch"], float)


def test_cli_both_by_default(tmp_path, capsys):
    p = tmp_path / "in.txt"
    p.write_text(TEXT, encoding="utf-8")
    assert main([str(p)]) == 0
    out = capsys.readouterr().out
    assert out.endswith("\n") and out.count("\n") == 1
    got = json.loads(out)
    assert set(got) == {"top", "readability"}
    assert got["top"][0] == ["the", 5]
    assert len(got["top"]) == 10
    assert got["readability"]["words"] == 24
    assert out == json.dumps(got, sort_keys=True) + "\n"


def test_cli_top_only(tmp_path, capsys):
    p = tmp_path / "in.txt"
    p.write_text("b a b", encoding="utf-8")
    assert main(["--top", "1", str(p)]) == 0
    assert json.loads(capsys.readouterr().out) == {"top": [["b", 2]]}


def test_cli_readability_only(tmp_path, capsys):
    p = tmp_path / "in.txt"
    p.write_text("no punctuation here", encoding="utf-8")
    assert main(["--readability", str(p)]) == 0
    got = json.loads(capsys.readouterr().out)
    assert set(got) == {"readability"}
    assert got["readability"]["sentences"] == 1


def test_cli_missing_file(tmp_path, capsys):
    missing = str(tmp_path / "nope.txt")
    assert main([missing]) == 2
    cap = capsys.readouterr()
    assert cap.err.strip() == f"error: {missing}: not found"
    assert cap.out == ""


def test_cli_bad_top_is_usage_error(tmp_path):
    with pytest.raises(SystemExit) as e:
        main(["--top", "x", str(tmp_path / "a.txt")])
    assert e.value.code == 2


def test_cli_stdin_via_dash(monkeypatch, capsys):
    import io

    monkeypatch.setattr(sys, "stdin", io.StringIO("b a b"))
    assert main(["--top", "2", "-"]) == 0
    assert json.loads(capsys.readouterr().out) == {"top": [["b", 2], ["a", 1]]}


def test_cli_utf8_file(tmp_path, capsys):
    p = tmp_path / "in.txt"
    p.write_bytes("naïve naïve café".encode("utf-8"))
    assert main(["--top", "1", str(p)]) == 0
    assert json.loads(capsys.readouterr().out) == {"top": [["na", 2]]}


def test_python_dash_m(tmp_path):
    root = Path(__file__).resolve().parents[1]
    env = dict(os.environ, PYTHONPATH=str(root / "src"), PYTHONIOENCODING="utf-8")
    r = subprocess.run(
        [sys.executable, "-m", "textstats", "--top", "1", "-"],
        input="b a b", capture_output=True, text=True, env=env, cwd=tmp_path, timeout=60,
    )
    assert r.returncode == 0, r.stderr
    assert json.loads(r.stdout) == {"top": [["b", 2]]}
