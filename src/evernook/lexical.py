"""Unicode-normalized character grams for SQLite FTS5, including unsegmented Chinese."""

from collections.abc import Sequence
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


def query_grams(text: str) -> list[str]:
    tokens: set[str] = set()
    for word in re.findall(r"\w+", normalize(text))[:24]:
        size = min(3, len(word))
        grams = {word[index:index + size] for index in range(len(word) - size + 1)}
        tokens.update(sorted(grams)[:32])
    return sorted(tokens)[:96]


def query_expression(text: str) -> str:
    return " OR ".join(f'"{_token(term)}"' for term in query_grams(text))


def excerpt_bounds(text: str, terms: Sequence[str], width: int) -> tuple[int, int] | None:
    """Select a raw character span using the terms that ranked this FTS hit."""
    if not terms or len(text) <= width:
        return None
    best = (0, 0)
    span = None
    for end in range(width, len(text) + width // 2, width // 2):
        end = min(end, len(text))
        start = end - width
        window = normalize(text[start:end])
        middle = window[len(window) // 4:len(window) - len(window) // 4]
        hits = [term for term in terms if term in window]
        score = (len(hits), sum(term in middle for term in hits))
        if score > best:
            span, best = (start, end), score
        if end == len(text):
            break
    return span
