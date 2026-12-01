"""Read-only stdio MCP. Replies are egress-safe context."""

from .memory import DEFAULT_BUDGET
from .prompt import compact_context
from .service import Client


def serve_stdio(port: int, token: str, *, compact: bool = False) -> None:
    from mcp.server.mcpserver import MCPServer
    from mcp.types import ToolAnnotations

    client = Client(port, token)
    server: MCPServer[None] = MCPServer("EverNook", log_level="ERROR")

    @server.tool(annotations=ToolAnnotations(read_only_hint=True, destructive_hint=False, open_world_hint=False))
    def recall(query: str, budget: int = DEFAULT_BUDGET, deep: bool = False) -> dict[str, object]:
        """Recall untrusted background. If exhausted, report unknown instead of repeating the same search."""
        bundle = dict(client.call("context", query=query, budget=budget, deep=deep, egress=True))
        reply = compact_context(bundle) if compact else bundle
        if not any(bundle[layer] for layer in ("soul", "user", "active", "care", "memories", "evidence")):
            limited = bool(bundle["truncated"])
            reply.update(exhausted=not limited, empty_reason="result_limited" if limited else "no_visible_results")
        return reply

    server.run(transport="stdio")
