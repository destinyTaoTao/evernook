"""Unicode-normalized character grams for SQLite FTS5, including unsegmented Chinese."""

import re
import unicodedata


def normalize(text: str) -> str:
    return unicodedata.normalize("NFKC", text).casefold()


def _token(text: str) -> str:
    return "x" + text.encode("utf-8").hex()


def index_terms(text: str) -> str:
    tokens: set[str] = set()
    for word in re.findall(r"\w+", normalize(text)):
        for size in (1, 2, 3):
            tokens.update(_token(word[index:index + size]) for index in range(len(word) - size + 1))
    return " ".join(sorted(tokens))


def query_expression(text: str) -> str:
    tokens: set[str] = set()
    for word in re.findall(r"\w+", normalize(text))[:24]:
        size = min(3, len(word))
        grams = set(_token(word[index:index + size]) for index in range(len(word) - size + 1))
        tokens.update(sorted(grams)[:32])
    return " OR ".join(f'"{term}"' for term in sorted(tokens)[:96])
