#!/usr/bin/env python3
"""Run code in a billable agent sandbox and copy a file back.

Install tplr-sdk and keep sandbox_scenario.py beside this file. Configure
TPLR_API_TOKEN with sandboxes:read/write and the trusted TPLR_SANDBOX_DOMAIN.
"""

import asyncio

from sandbox_scenario import example_sandbox
from tplr import TemplarClient


async def main() -> None:
    client = TemplarClient()
    async with (
        example_sandbox(client, ttl_seconds=600) as sb,
        await client.sandboxes.connect(sb.id) as session,
    ):
        await session.write_file("/workspace/main.py", b"print(6 * 7)\n")
        result = await session.run(["python3", "/workspace/main.py"], timeout=60)
        print("exit code:", result.exit_code)
        print(result.stdout_text.strip())

        stream = await session.exec(
            shell="for i in 1 2 3; do echo tick $i; sleep 1; done"
        )
        async for event in stream:
            if event.kind == "stdout":
                print(event.data.decode(), end="")
        await session.run(shell="uname -a > /workspace/uname.txt", timeout=30)
        print((await session.read_file("/workspace/uname.txt")).decode().strip())


if __name__ == "__main__":
    asyncio.run(main())
