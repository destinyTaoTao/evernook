"""Compact projection of an already authorized context response for a model turn."""

from typing import Any


def compact_context(bundle: dict[str, Any]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    labels: dict[str, str] = {}

    def source(evidence: str) -> str:
        return labels.setdefault(evidence, f"E{len(labels) + 1}")

    for layer in ("soul", "user", "active", "care", "memories", "evidence"):
        items = []
        for row in bundle.get(layer, ()):
            item = {"text": row["text"]}
            if layer == "evidence":
                item.update(source=source(row["id"]), role=row["role"])
                if row.get("pinned"):
                    item["pinned"] = True
            else:
                if layer == "memories":
                    item["kind"] = row["kind"]
                if row["action"] != "assert":
                    item["action"] = row["action"]
                item["sources"] = list(dict.fromkeys(source(ref["id"]) for ref in row["sources"]))
            for key in ("occurred_at", "valid_at", "expires_at", "known_at"):
                if value := row.get(key):
                    # Ledger timestamps are UTC. Keep enough precision to order events within a day.
                    item[key] = value[:19] + "Z"
            items.append(item)
        if items:
            result[layer] = items
    if bundle.get("truncated"):
        result["truncated"] = True
    return result
