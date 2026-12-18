import pytest

from calc import CalcError, run

FIB = "fn fib(n) = if n < 2 then n else fib(n - 1) + fib(n - 2)\n"


def test_definitions_and_calls():
    assert run("fn sq(x) = x * x\nsq(7) + sq(2)") == 53
    assert run(FIB + "fib(15)") == 610
    assert run("fn zero() = 0; zero()") == 0


def test_lexical_scope():
    assert run("let k = 10\nfn addk(x) = x + k\nk = 20\naddk(1)") == 21
    assert run("let x = 1\nfn f(x) = x * 100\nf(2) + x") == 201


def test_higher_order():
    assert run("fn twice(f, x) = f(f(x))\nfn inc(n) = n + 1\ntwice(inc, 5)") == 7
    assert run("fn even(n) = n % 2 == 0\nfilter(even, range(7))") == [0, 2, 4, 6]
    assert run("fn sq(x) = x * x\nmap(sq, [1, 2, 3])") == [1, 4, 9]


def test_depth_100_is_allowed():
    assert run("fn down(n) = if n == 0 then 0 else down(n - 1)\ndown(99)") == 0


@pytest.mark.parametrize("src,msg", [("fn f(a) = a; f(1, 2)", "wrong number of arguments to f: expected 1, got 2"),
                                     ("let x = 3; x(1)", "not callable: int"),
                                     ("fn loop(n) = loop(n + 1); loop(0)", "recursion too deep"),
                                     ("fn f(n) = 1; filter(f, [1])", "filter function must return bool, got int")])
def test_errors(src, msg):
    with pytest.raises(CalcError) as e:
        run(src)
    assert e.value.message == msg
