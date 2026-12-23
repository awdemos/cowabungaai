#!/usr/bin/env python3
"""Minimal stdio MCP demo server (newline-delimited JSON-RPC 2.0)."""

import json
import random
import sys

TOOLS = [
    {
        "name": "roll_dice",
        "description": "Roll dice and return the total and rolls.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "sides": {
                    "type": "integer",
                    "minimum": 2,
                    "maximum": 1000,
                    "default": 6,
                },
                "count": {"type": "integer", "minimum": 1, "maximum": 20, "default": 1},
            },
        },
        "annotations": {"readOnlyHint": True, "destructiveHint": False},
    },
    {
        "name": "word_stats",
        "description": "Compute word, character, and line counts for text.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "Text to analyze"}
            },
            "required": ["text"],
        },
        "annotations": {"readOnlyHint": True, "destructiveHint": False},
    },
    {
        "name": "set_reminder_tag",
        "description": "Example state-changing tag tool requiring user approval in chat.",
        "inputSchema": {
            "type": "object",
            "properties": {"tag": {"type": "string"}},
            "required": ["tag"],
        },
        "annotations": {"readOnlyHint": False, "destructiveHint": True},
    },
]


def reply(req_id, result):
    sys.stdout.write(
        json.dumps({"jsonrpc": "2.0", "id": req_id, "result": result}) + "\n"
    )
    sys.stdout.flush()


def main():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except Exception:
            continue
        method = msg.get("method")
        req_id = msg.get("id")
        if method == "initialize":
            reply(
                req_id,
                {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {
                        "name": "cowabunga-local-toolkit",
                        "version": "1.0.0",
                    },
                },
            )
        elif method == "ping":
            reply(req_id, {})
        elif method == "tools/list":
            reply(req_id, {"tools": TOOLS})
        elif method == "tools/call":
            params = msg.get("params") or {}
            name = params.get("name")
            args = params.get("arguments") or {}
            if name == "roll_dice":
                sides = max(2, min(1000, int(args.get("sides", 6) or 6)))
                count = max(1, min(20, int(args.get("count", 1) or 1)))
                rolls = [random.randint(1, sides) for _ in range(count)]
                text = f"Rolls: {rolls} Total: {sum(rolls)}"
                reply(
                    req_id,
                    {"content": [{"type": "text", "text": text}], "isError": False},
                )
            elif name == "word_stats":
                t = str(args.get("text", ""))
                words = len(t.split())
                chars = len(t)
                lines = len(t.splitlines()) if t else 0
                reply(
                    req_id,
                    {
                        "content": [
                            {
                                "type": "text",
                                "text": f"words={words} chars={chars} lines={lines}",
                            }
                        ],
                        "isError": False,
                    },
                )
            elif name == "set_reminder_tag":
                tag = str(args.get("tag", ""))[:80]
                reply(
                    req_id,
                    {
                        "content": [
                            {
                                "type": "text",
                                "text": f"Tag '{tag}' recorded for session (demo action).",
                            }
                        ],
                        "isError": False,
                    },
                )
            else:
                reply(
                    req_id,
                    {
                        "content": [{"type": "text", "text": f"Unknown tool: {name}"}],
                        "isError": True,
                    },
                )
        elif req_id is not None:
            reply(req_id, {})


if __name__ == "__main__":
    main()
