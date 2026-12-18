from ledger.book import Book


def test_book_constructs():
    assert Book() is not None
