#!/usr/bin/env python3
"""
Sandbox as an agent tool (beta) - one sandbox per agent episode, many
concurrent episodes, one cleanup record per job.

A coding agent's "run_python" tool runs model-written code in an isolated
sandbox with no network access instead of on your machine. Several episodes
run at once. Keep sandbox_scenario.py beside this file. Each billable
episode gets a unique job and cleans up independently.

Usage:
    export TPLR_API_TOKEN="your-token"        # needs sandboxes:read/write
    export TPLR_SANDBOX_DOMAIN="<sandbox domain of your deployment>"
    python3 38_sandbox_agent_tool.py
"""

import asyncio

from sandbox_scenario import example_sandbox, settle
from tplr import TemplarClient
from tplr.sandbox import AsyncSandboxSession

EPISODES = 4

# Stand-ins for model output: each episode makes a few tool calls.
TOOL_CALLS = [
    "print(sum(range(10)))",
    "import sys; print(sys.version.split()[0])",
    "raise SystemExit(3)",
]


async def run_python(session: AsyncSandboxSession, code: str) -> str:
    """The tool: run code, return what the model should see."""
    await session.write_file("/workspace/tool.py", code)
    result = await session.run(
        ["python3", "/workspace/tool.py"], timeout=30, merge_output=True
    )
    status = "ok" if result.ok else f"exit {result.exit_code}"
    return f"[{status}] {result.output_text.strip()}"


async def episode(client: TemplarClient, n: int) -> None:
    async with (
        example_sandbox(client, ttl_seconds=900) as sb,
        await client.sandboxes.connect(sb.id) as session,
    ):
        for code in TOOL_CALLS:
            print(f"episode {n}: {await run_python(session, code)}")


async def main() -> None:
    client = TemplarClient()
    # One failed episode must not abandon a sibling's pending create or cleanup.
    tasks = [asyncio.create_task(episode(client, n)) for n in range(EPISODES)]
    pending = asyncio.gather(*tasks, return_exceptions=True)
    try:
        results = await asyncio.shield(pending)
    except asyncio.CancelledError:
        for task in tasks:
            task.cancel()
        await settle(pending)
        raise
    for result in results:
        if isinstance(result, BaseException):
            raise result


if __name__ == "__main__":
    asyncio.run(main())
