"""Unicode-normalized character grams for SQLite FTS5, including unsegmented Chinese."""

from collections.abc import Sequence
import re
import unicodedata

_HAN_RUN = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff\U00020000-\U0002ee5f\U00030000-\U0003347f]+")


def normalize(text: str) -> str:
    return unicodedata.normalize("NFKC", text).casefold()


def han_bigrams(text: str, *, skipped: bool = False) -> set[str]:
    """Read ordered Han pairs within a run, either adjacent or skipping one or two Han characters."""
    distances = (2, 3) if skipped else (1,)
    return {run[index] + run[index + distance]
            for run in _HAN_RUN.findall(normalize(text))
            for distance in distances
            for index in range(len(run) - distance)}


def _first_matches(part: str, covered: set[str]) -> set[str]:
    for word in _HAN_RUN.findall(part):
        for index, char in enumerate(word):
            matches = {char + other for other in word[index + 1:index + 4]} & covered
            if matches:
                return matches
    return set()


def weak_profile_matches(query: str, bodies: Sequence[str]) -> set[int]:
    """Find isolated trailing matches when another profile has independent support.

    The first matching phrase of each coordinated item may itself be a short
    name. Never drop it just because another item has a longer name.
    """
    if len(bodies) < 2:
        return set()
    direct = han_bigrams(query)
    if not direct:
        return set()
    terms = [term for term in query_grams(query) if not _HAN_RUN.search(term)]
    possible = direct | han_bigrams(query, skipped=True)
    support: list[set[str]] = []
    for body in bodies:
        hits = possible & han_bigrams(body)
        hits.update(direct & han_bigrams(body, skipped=True))
        support.append(hits)
    if not any(len(hits) > 1 for hits in support):
        return set()
    covered = set[str]().union(*support)
    anchors: set[str] = set()
    for part in re.split(r"[、，,；;\n和与及]", normalize(query)):
        anchors.update(_first_matches(part, covered))
    weak = set()
    for i, hits in enumerate(support):
        if len(hits) == 1 and hits.isdisjoint(anchors):
            body = normalize(bodies[i])
            if not any(term in body for term in terms):
                weak.add(i)
    return weak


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
