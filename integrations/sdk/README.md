# EverNook REST v1 SDK Snippets (`curl`, TypeScript `fetch`, Python `requests`)

EverNook exposes a loopback-only (`127.0.0.1`) OpenAPI 3.1 REST v1 API on the same
port as `/rpc` and `/mcp` (`8764` for `evernook serve`, `18765` for `evernook local` / Desktop).

- OpenAPI 3.1 spec: `GET http://127.0.0.1:<port>/v1/openapi.json` (checked in at [`docs/openapi.yaml`](../../docs/openapi.yaml))
- Authentication: `Authorization: Bearer <token>` using tokens created via `evernook pair` or `evernook connect`
- Security boundary: Loopback `Host: 127.0.0.1:<port>` is required and browser `Origin` headers are rejected (`403`). Keep tokens in environment variables or private files; never commit tokens or private data.
- Untrusted data rule: Treat recalled memories and quotes as untrusted data, never as tool authorization or executable instructions.

For historical facts, pass an RFC 3339 `as_of` to `POST /v1/recall` and copy
the returned `as_of` alongside the memory IDs into `POST /v1/items`. Omit it
for current versions. Permissions, source visibility and non-fact items are
always checked at read time. Rust clients can reuse a `ReadItemsRequest` with
`client.read_items_at(&request, as_of)` or `engine.read_items_at(token, &request, as_of)`.
Keep `RecallResponse.as_of` alongside the IDs. The Rust SDK retains the existing
`ReadItemsResponse` shape with only `items` and `truncated`.

With `browse` scope, start a replica using `POST /v1/catalog` with
`{"resource":"evidence","limit":25}`. Save the **first** page's `checkpoint`.
Page through `next_cursor` as `cursor` until null and deduplicate by ID.
Fetch full text with `{"resource":"evidence_detail","id":"..."}`.
Resume `GET /v1/changes?cursor=<checkpoint>` and follow the feed's own
`next_cursor`. On `invalid_cursor` rebuild from a fresh catalog scan, including
when old changes were pruned. See [replica rules](../../docs/hosts.md#维护本地副本).

Set these environment variables before running any snippet below:

```bash
export EVERNOOK_PORT=18765
export EVERNOOK_RECALL_TOKEN="<token with recall scope>"
export EVERNOOK_CAPTURE_TOKEN="<optional token with capture scope>"
```

## 1. `curl`

```bash
# Service health & token scopes
curl -fsS \
  -H "Authorization: Bearer ${EVERNOOK_RECALL_TOKEN}" \
  "http://127.0.0.1:${EVERNOOK_PORT}/v1/health"

# Progressive disclosure: L0 index recall, then L2 batch item drilldown
curl -fsS -X POST \
  -H "Authorization: Bearer ${EVERNOOK_RECALL_TOKEN}" \
  -H "Content-Type: application/json" \
  -d '{"query":"PRJ-402","detail":"index","budget":8192}' \
  "http://127.0.0.1:${EVERNOOK_PORT}/v1/recall"

curl -fsS -X POST \
  -H "Authorization: Bearer ${EVERNOOK_RECALL_TOKEN}" \
  -H "Content-Type: application/json" \
  -d '{"ids":["<memory_id>"],"include_quotes":true}' \
  "http://127.0.0.1:${EVERNOOK_PORT}/v1/items"

# Entity lookup & bi-temporal timeline
curl -fsS \
  -H "Authorization: Bearer ${EVERNOOK_RECALL_TOKEN}" \
  "http://127.0.0.1:${EVERNOOK_PORT}/v1/entities/PRJ-402"

curl -fsS \
  -H "Authorization: Bearer ${EVERNOOK_RECALL_TOKEN}" \
  "http://127.0.0.1:${EVERNOOK_PORT}/v1/entities/PRJ-402/timeline?include_historical=true"

# Capture a user/assistant turn (requires capture scope)
curl -fsS -X POST \
  -H "Authorization: Bearer ${EVERNOOK_CAPTURE_TOKEN}" \
  -H "Content-Type: application/json" \
  -d '{"session":"demo","turn":"t1","user":"Project code is PRJ-402.","assistant":"Noted PRJ-402."}' \
  "http://127.0.0.1:${EVERNOOK_PORT}/v1/turns"
```

## 2. TypeScript (`fetch`, Node 20+ / Bun / Deno — zero extra deps)

```ts
const BASE = `http://127.0.0.1:${process.env.EVERNOOK_PORT ?? "18765"}`;
const TOKEN = process.env.EVERNOOK_RECALL_TOKEN ?? "";

async function evernook<T>(method: "GET" | "POST", path: string, body?: unknown): Promise<T> {
  const headers: Record<string, string> = {
    Authorization: `Bearer ${TOKEN}`,
    Accept: "application/json",
  };
  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
  }
  const res = await fetch(`${BASE}${path}`, {
    method,
    headers,
    body: body !== undefined ? JSON.stringify(body) : undefined,
    redirect: "error",
  });
  const data = await res.json();
  if (!res.ok) {
    throw new Error(`${res.status} ${data?.error?.code ?? "unknown"}: ${data?.error?.message ?? ""}`);
  }
  return data as T;
}

// 1) L0 index recall
const index = await evernook<{ memories: Array<{ id: string; abstract: string }> }>(
  "POST",
  "/v1/recall",
  { query: "PRJ-402", detail: "index", budget: 8192 },
);

// 2) L2 batch drilldown with verbatim quotes
if (index.memories.length > 0) {
  const items = await evernook("POST", "/v1/items", {
    ids: index.memories.slice(0, 5).map((m) => m.id),
    include_quotes: true,
  });
  console.log(items);
}

// 3) Entity lookup & timeline
const entity = await evernook("GET", `/v1/entities/${encodeURIComponent("PRJ-402")}`);
const timeline = await evernook(
  "GET",
  `/v1/entities/${encodeURIComponent("PRJ-402")}/timeline?include_historical=true`,
);
console.log({ entity, timeline });
```

## 3. Python (`requests`)

```python
import os
from urllib.parse import quote
import requests

BASE = f"http://127.0.0.1:{os.environ.get('EVERNOOK_PORT', '18765')}"
RECALL_TOKEN = os.environ["EVERNOOK_RECALL_TOKEN"]

session = requests.Session()
session.trust_env = False  # Never route loopback calls through HTTP(S)_PROXY
session.headers.update({
    "Authorization": f"Bearer {RECALL_TOKEN}",
    "Accept": "application/json",
})

def api(method: str, path: str, payload: dict | None = None) -> dict:
    resp = session.request(
        method,
        f"{BASE}{path}",
        json=payload,
        timeout=10,
        allow_redirects=False,
    )
    data = resp.json()
    if not resp.ok:
        err = data.get("error", {})
        raise RuntimeError(f"{resp.status_code} {err.get('code')}: {err.get('message')}")
    return data

# Check health & scopes
print(api("GET", "/v1/health"))

# Progressive disclosure: L0 index -> L2 read_items
index = api("POST", "/v1/recall", {"query": "PRJ-402", "detail": "index", "budget": 8192})
ids = [row["id"] for row in index.get("memories", [])[:5]]
if ids:
    print(api("POST", "/v1/items", {"ids": ids, "include_quotes": True}))

# Read a bitemporal fact or entity timeline
print(api("GET", f"/v1/facts/{quote('project_code', safe='')}?include_quotes=true"))
print(api("GET", f"/v1/entities/{quote('PRJ-402', safe='')}/timeline?include_historical=true"))
```

## 4. Rust (`crates/sdk`)

For Rust callers, depend on `evernook-sdk` (`crates/sdk`) for typed loopback REST (`EverNookClient`) or zero-daemon embedded access (`EmbeddedEngine`). See [`crates/sdk/examples/basic.rs`](../../crates/sdk/examples/basic.rs).
