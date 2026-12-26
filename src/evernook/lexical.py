"""Unicode-normalized character grams for SQLite FTS5, including unsegmented Chinese."""

from bisect import bisect_left
from collections.abc import Iterator, Sequence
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


def _han_support(text: str, direct: set[str], possible: set[str]) -> set[str]:
    return (possible & han_bigrams(text)) | (direct & han_bigrams(text, skipped=True))


def profile_pair_matches(query: str, bodies: Sequence[str]) -> Iterator[tuple[bool, set[str]]]:
    """Return direct-match status and the independent pairs supporting each profile."""
    direct = han_bigrams(query)
    if not direct:
        for _ in bodies:
            yield False, set()
        return
    possible = direct | han_bigrams(query, skipped=True)
    # A model may split a four-character attribute into two search terms.
    # Count its contraction only alongside the contracted subject in the
    # same profile. Never bridge punctuation or a coordinated request.
    normalized = normalize(query)
    words = normalized.split()
    joint: set[str] = set()
    if (len(words) >= 3 and 3 <= len(words[0]) <= 4 and len(words[1]) == len(words[2]) == 2
            and all(_HAN_RUN.fullmatch(word) for word in words)
            and not re.search(r"和|与|及|或者|还是|分别|还有|[\r\n]", normalized)):
        joint = {words[0][0] + words[0][-1], words[1][0] + words[2][-1]}
    for text in bodies:
        pairs = han_bigrams(text)
        hits = (possible & pairs) | (direct & han_bigrams(text, skipped=True))
        if len(joint) == 2 and joint <= pairs:
            hits.update(joint)
        yield not direct.isdisjoint(pairs), hits


def weak_profile_matches(query: str, bodies: Sequence[str]) -> set[int]:
    """Find isolated trailing matches when another profile has independent support.

    The first matching phrase of each coordinated item may itself be a short
    name. Never drop it just because another item has a longer name.
    """
    if len(bodies) < 2:
        return set()
    support = [hits for _, hits in profile_pair_matches(query, bodies)]
    if not any(len(hits) > 1 for hits in support):
        return set()
    terms = [term for term in query_grams(query) if not _HAN_RUN.search(term)]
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


def weak_profile_source_matches(query: str, texts: dict[str, tuple[str, str]],
                                profiles: dict[str, set[str]]) -> set[str]:
    """Find original hits covered by a displayed source and its selected profile."""
    profile_keys = texts.keys() & profiles.keys()
    if len(texts) < 2 or not profile_keys:
        return set()
    query = normalize(query)
    words = re.findall(r"\w+", query)
    if len(words) < 2 or re.search(r"[、，,；;\n和与及]|或者|还是|分别|还有", query):
        return set()
    direct = han_bigrams(query)
    if not direct:
        return set()
    possible = direct | han_bigrams(query, skipped=True)
    pairs = {key: _han_support(raw, direct, possible) for key, (raw, _) in texts.items()}
    covered = set[str]().union(*pairs.values())
    head = next((word for word in words if _first_matches(word, covered)), "")
    if not head:
        return set()
    object_pairs = han_bigrams(head) | han_bigrams(head, skipped=True)
    terms = set(query_grams(query)) | set(words)
    literals = {term for term in terms if not _HAN_RUN.fullmatch(term)}
    anchors: list[tuple[set[str], set[str]]] = []
    for key in profile_keys:
        shown = normalize(texts[key][1])
        shown_pairs = _han_support(shown, direct, possible)
        if any(object_pairs & shown_pairs & _han_support(body, direct, possible) for body in profiles[key]):
            anchors.append((shown_pairs, {term for term in terms if term in shown}))
    if not anchors:
        return set()
    weak: set[str] = set()
    for key in texts.keys() - profiles.keys():
        if not pairs[key].isdisjoint(object_pairs):
            continue
        raw, shown = map(normalize, texts[key])
        hits = {term for term in terms if term in raw}
        if (hits and hits.isdisjoint(literals) and all(term in shown for term in hits)
                and any(pairs[key] <= anchor_pairs and hits <= anchor_hits for anchor_pairs, anchor_hits in anchors)):
            weak.add(key)
    return weak


def _han_contexts(text: str, pairs: set[str]) -> set[str]:
    # A single query pair needs additional context to distinguish shared attributes.
    contexts = set()
    for run in _HAN_RUN.findall(text):
        for start in range(len(run) - 3):
            phrase = run[start:start + 4]
            support = {phrase[:2], phrase[1:3], phrase[2:]} & pairs
            if len(support) >= 2:
                contexts.add(phrase)
            longer = run[start:start + 5]
            if len(longer) == 5 and (support or longer[-2:] in pairs):
                contexts.add(longer)
    return contexts


def object_query(query: str) -> str:
    """Recognize a simple 'subject 的 attribute' lookup as two search phrases."""
    query = normalize(query).strip().rstrip("?")
    if query.count("的") == 1 and _HAN_RUN.fullmatch(query):
        query = query.replace("的", " ")
    if " " in query:
        query = re.sub(r"(?<=\w\w)(?:现在|目前)?(?:是?在哪里|是?在哪儿|是什么|是几点)呢?$", "", query)
    return query


def weak_original_matches(query: str, texts: Sequence[tuple[str, str]]) -> set[int]:
    """Find weak overlaps using (original, displayed) text for a segmented query."""
    query = object_query(query)
    if (len(texts) < 2 or not re.fullmatch(r"\w+(?:[ \t]+\w+)+", query)
            or re.search(r"和|与|及|或者|还是|分别|还有", query)):
        return set()
    head, *tail = query.split()
    if len(head) < 3 or not _HAN_RUN.fullmatch(head):
        return set()
    tail_pairs = han_bigrams(" ".join(tail))
    if not tail_pairs:
        return set()
    shown = [normalize(displayed) for _, displayed in texts]
    anchors = [body for body in shown if head in body]
    if not anchors:
        return set()
    terms = query_grams(query)
    protected = han_bigrams(head) | {term for term in terms if not _HAN_RUN.fullmatch(term)}
    support = [({term for term in terms if term in body}, _han_contexts(body, tail_pairs)) for body in anchors]
    weak = set()
    for index, ((original, _), displayed) in enumerate(zip(texts, shown)):
        body = normalize(original)
        # An excerpt may omit useful matches. Only the displayed text can prove redundancy.
        if any(term in body for term in protected):
            continue
        # A shared predicate is also common in follow-ups and corrections.
        # Require a separate, visible subject before discounting a competing hit.
        subject, marker, _ = body.lstrip().partition("的")
        if (not marker or len(subject) < 3 or not _HAN_RUN.fullmatch(subject)
                or subject.startswith(("这", "那", "该", "本次", "同一", "上述", "刚才", "更正", "补充"))
                or not displayed.lstrip().startswith(subject + marker)):
            continue
        hits = {term for term in terms if term in body}
        longer_terms = [word for word in tail if len(word) > 2 and word in body]
        phrases = {phrase for phrase in _han_contexts(displayed, tail_pairs)
                   if all(word in phrase for word in longer_terms)}
        if hits and any(hits <= anchor_hits and not phrases.isdisjoint(contexts) for anchor_hits, contexts in support):
            weak.add(index)
    return weak


def rival_code_matches(query: str, texts: Sequence[tuple[str, str]]) -> set[int]:
    """Compare visible codes when named objects share a noun as well as a field."""
    parts = object_query(query).split()
    if (not 2 <= len(parts) <= 4 or not 4 <= len(parts[0]) <= 24
            or not all(len(word) >= 2 and _HAN_RUN.fullmatch(word) for word in parts)
            or re.search(r"和|与|及|或者|还是|分别|还有", query)):
        return set()
    head, *fields = parts
    # A short name may be immediately followed by an item in the
    # question, while the answer places a verb between them.
    name = head[:4] if len(head) >= 6 else head
    if name != head:
        fields.insert(0, head[len(name):])
    shown = {i: prior_codes(normalize(body)) for i, (_, body) in enumerate(texts)
             if all(field in body for field in fields)}
    supported: set[str] = set()
    for i, codes in shown.items():
        _, match, rest = texts[i][1].partition(name)
        if match and all(field in rest for field in fields):
            supported.update(codes)
    if name.startswith(("这", "那", "该", "本", "同", "上", "刚", "前", "后", "我们", "全部", "所有", "哪个")):
        return set()
    if not supported:
        # With no positive match require three specific parts and one
        # unambiguous competing value. Preserve broad and mixed evidence.
        if (len(fields) < 2 or len(set().union(*shown.values())) != 1
                or any(name[:2] in original for original, _ in texts)):
            return set()
    rivals = set()
    for i, codes in shown.items():
        original, body = texts[i]
        if not codes or codes & supported or name[:2] in original:
            continue
        prefix, sep, _ = body.partition(name[2:])
        other = prefix[-2:]
        if not supported and (len(prefix) > 2 and _HAN_RUN.fullmatch(prefix[-3])
                              and prefix[-3] not in "在去到往取于"):
            continue
        if (sep and len(other) == 2 and _HAN_RUN.fullmatch(other) and other + sep not in query
                and not other.startswith(("这", "那", "该", "本", "同", "上", "刚", "前", "后"))
                and not re.search(r"和|与|及|或者|还是|分别|还有", body)
                and not set(other).intersection(name[:2])):
            rivals.add(i)
    return rivals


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


def _query_tokens(text: str) -> list[str]:
    return [f'"{_token(term)}"' for term in query_grams(text)]


def query_expression(text: str, *, require_all: bool = False) -> str:
    return (" AND " if require_all else " OR ").join(_query_tokens(text))


_CODE_BOUNDARY = re.compile(_HAN_RUN.pattern + r"[\ufe00-\ufe0f\U000e0100-\U000e01ef]*(?:——)?")
_CODE_LABEL = re.compile(r"(?:编号|单号|号码|编码|\b(?:serial|identifier|code))[\s:#]*\Z")
_PRIOR_LABEL = re.compile(r"(?:(?:编号|单号|号码|编码)(?:\s*[是为])?|"
                          r"\b(?:serial(?:\s+number)?|identifier|code)(?:\s+is)?)[\s:#]*\Z")
_SUFFIX = re.compile(r"[0-9]+[a-z]+")
_MEASURE = re.compile(r"[0-9]+-?(?:[kcm]?m[23]?|[mk]?g|m?l|lbs?|oz|ft|in|yd|mi|[kmg]?hz|[kmg]?b|ms|s|min|hr)")


def _code_tokens(normalized: str) -> Iterator[tuple[str, int]]:
    """Find whole identifiers, allowing Han text directly beside a code."""
    # Keep offsets into the normalized question for checking a preceding label.
    text = _CODE_BOUNDARY.sub(lambda m: " " * len(m[0]), normalized)
    for match in re.finditer(r"[\w\u2010-]+", text):
        word = match.group()
        if not (word.replace("\u2010", "-").isascii() and any(c.isalpha() for c in word)
                and any(c.isdigit() for c in word)):
            continue
        start, end = match.span()
        if re.fullmatch(r"[0-9]+e-?[0-9]+", word):
            continue
        # Combining marks, joiners and other connectors may still belong
        # to a longer word. Nor can a redaction establish a new boundary.
        edges = text[max(start - 1, 0):start] + text[end:end + 1]
        if any(unicodedata.category(c) in {"Mn", "Mc", "Me", "Cf", "Pc", "Pd"} for c in edges):
            continue
        if not text.endswith("[redacted]", 0, start) and not text.startswith("[redacted]", end):
            yield word, start


def topic_codes(normalized: str, *, include_ambiguous: bool = False) -> set[str]:
    # 12AB and 12kg have the same shape. Require a label in the query,
    # then allow the corresponding literal in an unlabeled record.
    return {word for word, start in _code_tokens(normalized)
            if include_ambiguous or not _SUFFIX.fullmatch(word) or _CODE_LABEL.search(normalized, 0, start)}


class CodeQuery:
    """Use FTS to narrow the search, then check whole codes in the visible text."""

    def __init__(self, query: str, egress: bool):
        from .providers import redact_for_egress

        self.egress = egress
        self.codes = topic_codes(normalize(redact_for_egress(query) if egress else query))
        self.single = next(iter(self.codes)) if len(self.codes) == 1 else None
        self.indexed = sorted(self.codes)[:8]

    def __bool__(self) -> bool:
        return bool(self.codes)

    def expression(self) -> str:
        # A long question can contain more terms than the general OR search.
        # Bound this separate lookup, including pathological lists of codes.
        return " OR ".join("(" + " AND ".join(_query_tokens(code)[:12]) + ")"
                           for code in self.indexed)

    def matches(self, body: str, start: int = 0, end: int | None = None) -> bool:
        return self.find(body, start, end) is not None

    def find(self, body: str, start: int = 0, end: int | None = None) -> tuple[int, int] | None:
        """Locate an uncut match using original offsets, even after NFKC expansion."""
        return next(self._spans(body, start, end), None)

    def matched_codes(self, body: str, start: int = 0, end: int | None = None) -> set[str]:
        """Return only requested whole codes visible in the given range."""
        if self.single:
            return {self.single} if self.matches(body, start, end) else set()
        return {normalize(body[lo:hi]) for lo, hi in self._spans(body, start, end)}

    def _spans(self, body: str, start: int, end: int | None) -> Iterator[tuple[int, int]]:
        from .providers import PII
        from .safety import credential_signal

        if not self.codes:
            return
        normalized = normalize(body)
        if self.single and self.single not in normalized:
            return
        if self.egress and credential_signal(body):
            return
        # Detect contacts and paths on the full source, never just an excerpt.
        private = iter(PII.finditer(body)) if self.egress else iter(())
        masked = next(private, None)
        seen: set[str] = set()
        for word, offset in _code_tokens(normalized):
            if word not in self.codes or word in seen:
                continue
            left, right = offset, offset + len(word)
            if not body.isascii() and normalize(body[:left]) != normalized[:offset]:
                left = bisect_left(range(len(body) + 1), offset, key=lambda n: len(normalize(body[:n])))
                right = left + len(word)
            if normalize(body[left:right]) != word:
                right = bisect_left(range(left, len(body) + 1), offset + len(word),
                                    key=lambda n: len(normalize(body[:n]))) + left
                if normalize(body[left:right]) != word:
                    continue
            if left < start or end is not None and right > end:
                continue
            while masked and masked.end() < left:
                masked = next(private, None)
            if not masked or masked.start() > right:
                yield left, right
                seen.add(word)
                if seen == self.codes:
                    return


def prior_codes(normalized: str) -> set[str]:
    """Only a labelled mention can turn a common measure into an old identifier."""
    return {word for word, start in _code_tokens(normalized)
            if not (_SUFFIX.fullmatch(word) or _MEASURE.fullmatch(word)) or _PRIOR_LABEL.search(normalized, 0, start)}


def draft_codes(body: str) -> set[str]:
    """Keep case for evidence checks, even though recall is case-insensitive."""
    codes = prior_codes(normalize(body))
    return {word for word, _ in _code_tokens(unicodedata.normalize("NFKC", body)) if word.lower() in codes}


def quoted_codes(text: str, start: int, end: int) -> set[str]:
    """Check word boundaries on both sides, including cuts through a source window."""
    left = unicodedata.normalize("NFKC", text[max(0, start - 1):start])
    quote = unicodedata.normalize("NFKC", text[start:end])
    right = unicodedata.normalize("NFKC", text[end:end + 1])
    return {word for word, pos in _code_tokens(left + quote + right)
            if len(left) <= pos and pos + len(word) <= len(left) + len(quote)}


def _named_field(text: str) -> tuple[str, str] | None:
    """A single explicit Chinese subject and field, never a bare correction."""
    fields = []
    for run in _HAN_RUN.findall(text):
        subject, _, field = run.partition("的")
        if len(field) >= 3:
            field = field.removeprefix("新")
        if (4 <= len(subject) <= 24 and len(field) >= 2 and "的" not in field
                and not subject.startswith(("这", "那", "该", "本次", "同一", "上述", "刚才"))
                and not re.search(r"和|与|及|或者|还是|分别|还有", subject)):
            fields.append((subject, field[:2]))
    return fields[0] if len(fields) == 1 else None


def conflicting_code_subject(head: str, statements: Sequence[str]) -> bool:
    """Reject a rival with a common noun and field, not an implicit or shortened reference."""
    current = _named_field(head)
    if not current or not prior_codes(normalize(head)):
        return False
    name, field = current
    for text in statements:
        candidate = _named_field(text)
        if not candidate or candidate[1] != field or not prior_codes(normalize(text)):
            continue
        other = candidate[0]
        if (other[-2:] == name[-2:] and other[:2] not in name and name[:2] not in other
                and name not in text and other not in head):
            return True
    return False


_FACT_CODE = re.compile(r"(?<![a-z0-9_-])[a-z][a-z0-9]*(?:[-_][a-z0-9]+)*(?![a-z0-9_-])")
_FACT_NAME = re.compile(r"(?<![A-Za-z0-9_-])[A-Z][a-z]{2,31}(?:[ \t]+[A-Z][a-z]{2,31})+(?![A-Za-z0-9_-])")
_SUBJECT_BOUNDARY = ("的", "由", "位于", "每", "改", "换", "迁")
_ATTRIBUTE_SUFFIX = ("地点", "地址", "位置", "时间", "日期", "编号", "号码", "金额", "数量")


def complete_words(text: str, *, left: bool = False, right: bool = False) -> str:
    """Do not infer a complete identifier at a cut through a provider window."""
    if not left and not right:
        return text

    def token_char(char: str) -> bool:
        folded = char.casefold()
        return folded.isascii() and (folded.isalnum() or folded in "-_")

    # Keep the original capitalization for name recognition.
    text = unicodedata.normalize("NFKC", text)
    start, end = 0, len(text)
    while left and start < end and token_char(text[start]):
        start += 1
    while right and end > start and token_char(text[end - 1]):
        end -= 1
    # Removing only the clipped word could turn a longer proper name into
    # a different one. Include short edge fragments such as the initial.
    if start or end < len(text):
        for name in re.finditer(r"[A-Z][a-z]*(?:[ \t]+[A-Z][a-z]*)+", text):
            if name.start() < start:
                start = max(start, name.end())
            if name.end() > end:
                end = min(end, name.start())
    return text[start:end]


def _fact_literals(text: str) -> list[str]:
    phrases = []
    for token in _FACT_CODE.findall(normalize(text)):
        if 5 <= len(token) <= 64:
            digits = sum(char.isdigit() for char in token)
            if digits and ("-" in token or "_" in token or (digits >= 2 and token[1].isalpha())):
                phrases.append(token)
    # The first two words of a longer name may just be a city.
    for match in _FACT_NAME.findall(unicodedata.normalize("NFKC", text)):
        words = match.removeprefix("The ").casefold().split()
        if 2 <= len(words) <= 5:
            phrases.append(" ".join(words))
    return phrases


class FactClues:
    """Use the visible user windows both to probe FTS and to verify whole anchors."""

    def __init__(self, windows: Sequence[str]):
        self._literals: set[str] = set()
        self._names: dict[str, set[str]] = {}
        probes: set[str] = set()
        for text in windows:
            phrases = _fact_literals(text)
            self._literals.update(phrases)
            for word in _HAN_RUN.findall(normalize(text)):
                if len(word) == 4:
                    self._literals.add(word)
                    phrases.append(word)
                # The subject may follow an instruction. Retain the next character
                # after the comparison range so truncation never creates a boundary.
                for start in range(len(word) - 4):
                    prefix = word[start:start + 5]
                    self._names.setdefault(prefix, set()).add(word[start:start + 25])
                    phrases.append(prefix)
            phrases = list(dict.fromkeys(phrases))
            if len(phrases) > 16:
                # Keep the opening guesses, then sample the rest of this window.
                rest = phrases[8:]
                phrases = phrases[:8] + [rest[i * (len(rest) - 1) // 7] for i in range(8)]
            probes.update(phrases)
        groups = [" AND ".join(_query_tokens(phrase)[:5]) for phrase in sorted(probes)]
        self.expression = " OR ".join(f"({group})" for group in groups)

    def matches(self, preview: str) -> set[str]:
        overlap = self._literals.intersection(_fact_literals(preview))
        # Common field names inside two differently named facts are weak.
        # Require a boundary on at least one side of the first substantive phrase.
        subject = next((word for word in _HAN_RUN.findall(normalize(preview)) if len(word) >= 4), "")
        if len(subject) == 4 and subject in self._literals:
            overlap.add(subject)
        if "的" in subject[:4]:
            return overlap
        for mention in self._names.get(subject[:5], ()):
            for width in range(5, min(len(subject), len(mention), 24) + 1):
                if subject[width - 1] != mention[width - 1]:
                    break
                if (width in (len(subject), len(mention)) or subject.startswith(_SUBJECT_BOUNDARY, width)
                        or mention.startswith(_SUBJECT_BOUNDARY, width)
                        or (subject[width] != mention[width] and "是" in (subject[width], mention[width]))):
                    if not subject[:width].endswith(_ATTRIBUTE_SUFFIX):
                        overlap.add(subject[:width])
                    break
        return overlap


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
