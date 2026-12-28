"""One agent sandbox per fresh job. The caller owns the cleanup record.

The acceptance runner records the job before calling run_job and invokes
reconcile_job in finally and on restart. Examples use example_sandbox
instead. This module imports no Templar client, so CLI cleanup works without
installing the Python SDK.
"""

from __future__ import annotations

import asyncio
import json
import os
import re
import sys
import tempfile
import time
import uuid
from contextlib import asynccontextmanager
from pathlib import Path
from types import SimpleNamespace

_POLL_SECONDS = 1


def _validate_job(job_id: str) -> None:
    if not re.fullmatch(r"[A-Za-z0-9](?:[A-Za-z0-9_.-]{0,61}[A-Za-z0-9])?", job_id):
        raise ValueError("expected a unique sandbox job ID")


async def settle(awaitable):
    """Drain a bounded request even if the caller is cancelled repeatedly."""
    pending = asyncio.gather(awaitable, return_exceptions=True)
    cancelled = False
    while not pending.done():
        try:
            await asyncio.shield(pending)
        except asyncio.CancelledError:
            cancelled = True
    if cancelled:
        raise asyncio.CancelledError
    (result,) = pending.result()
    if isinstance(result, BaseException):
        raise result
    return result


async def _start(client, job_id, ttl_seconds, on_created):
    _validate_job(job_id)

    async def create():
        sb = await client.sandboxes.create(
            profile="agent",
            network="none",
            cpu="1",
            memory="2Gi",
            job_id=job_id,
            idempotency_key=job_id,
            ttl_seconds=ttl_seconds,
        )
        if sb.job_id != job_id or not sb.id or not sb.created_at:
            raise RuntimeError("unexpected sandbox identity")
        on_created(sb.id, sb.created_at)
        return sb

    # A cancelled SDK await aborts the local task, even if the server has
    # accepted the POST. Let that one request settle before cleanup begins.
    sb = await settle(asyncio.wait_for(create(), timeout=60))
    if sb.is_running:
        return sb
    ready = await client.sandboxes.wait_running(
        sb.id, timeout=min(ttl_seconds, 180), poll_interval=0.5
    )
    if (ready.job_id, ready.id, ready.created_at) != (job_id, sb.id, sb.created_at):
        raise RuntimeError("sandbox replaced during startup")
    return ready


async def run_job(
    client, *, job_id: str, ttl_seconds: int, domain=None, on_created=None
) -> dict:
    """Run one measured task, leaving teardown to the runner. Never retry create."""
    identity = {"sandbox_id": None, "created_at": None}
    timings = {}

    def remember(sandbox_id, created_at):
        identity.update(sandbox_id=sandbox_id, created_at=created_at)
        if on_created is not None:
            on_created(sandbox_id, created_at)

    def elapsed(start):
        return (time.monotonic_ns() - start) / 1_000_000

    payload = os.urandom(1024 * 1024)
    path = "/workspace/roundtrip.bin"
    try:
        start = time.monotonic_ns()
        sb = await _start(client, job_id, ttl_seconds, remember)
        timings["running"] = elapsed(start)
        async with await client.sandboxes.connect(sb.id, domain=domain) as session:
            before = time.monotonic_ns()
            uid = await session.run(["id", "-u"], timeout=10)
            timings["exec"] = elapsed(before)
            timings["first_exec"] = elapsed(start)
            if not uid.ok or uid.stdout.strip() != b"1000":
                raise RuntimeError("unexpected agent identity")
            before = time.monotonic_ns()
            await session.write_file(path, payload)
            timings["write"] = elapsed(before)
            before = time.monotonic_ns()
            info = await session.stat(path)
            timings["stat"] = elapsed(before)
            before = time.monotonic_ns()
            data = await session.read_file(path)
            timings["read"] = elapsed(before)
            if info.size != len(payload) or data != payload:
                raise RuntimeError("sandbox file round trip failed")
            if (await session.run(["sh", "-c", "exit 3"], timeout=10)).exit_code != 3:
                raise RuntimeError("unexpected remote exit status")
        return {**identity, "timings_ms": timings}
    except (Exception, asyncio.CancelledError) as exc:
        exc.sandbox_id = identity["sandbox_id"]
        exc.created_at = identity["created_at"]
        raise


async def reconcile_job(
    client,
    *,
    job_id: str,
    sandbox_id: str | None,
    created_at: str | None,
    timeout_seconds: float = 180,
) -> bool:
    """Confirm absence of a single-use job owned by this authenticated account.

    A lost create response can precede visibility. Empty lists alone cannot
    resolve that case. Refuse partial identities and multiple matches. Always
    delete by the unique job selector, never by a reusable sandbox name.
    This relies on exclusive ownership. No other writer may use this job ID,
    including for retries between the list and delete requests.
    """
    _validate_job(job_id)
    if (
        (sandbox_id is None) != (created_at is None)
        or sandbox_id == ""
        or created_at == ""
    ):
        return False

    async def settle():
        expected = (sandbox_id, created_at) if sandbox_id else None
        requested = False
        empty_reads = 0
        cli_failures = 0
        delete_failed = False
        while True:
            try:
                rows = await client.sandboxes.list(job_id=job_id)
                if not rows:
                    # Require two reads so a stale empty list right after
                    # create does not count as confirmed removal.
                    empty_reads += 1
                    if expected is not None and empty_reads >= 2:
                        return True
                elif len(rows) != 1 or rows[0].job_id != job_id or delete_failed:
                    return False
                else:
                    empty_reads = 0
                    current = (rows[0].id, rows[0].created_at)
                    if not all(current) or (
                        expected is not None and expected != current
                    ):
                        return False
                    expected = current
                    if not requested:
                        delete_failed = True
                        deleted = await client.sandboxes.delete_by_job(job_id)
                        delete_failed = False
                        requested = deleted != 0
            except _CliUnconfirmed:
                # Retry only after rechecking ownership. Bound retries even
                # when a persistent admission failure has no HTTP status.
                cli_failures += 1
                if cli_failures >= 3:
                    return False
                delete_failed = False
            except Exception as exc:  # noqa: BLE001 - SDK and CLI use distinct error types
                # A lost DELETE response can hide success. Read again on
                # transport errors, fail closed on malformed or denied reads.
                if isinstance(exc, OSError) or getattr(exc, "retryable", False):
                    delete_failed = False
                elif not delete_failed:
                    return False
            await asyncio.sleep(_POLL_SECONDS)

    try:
        return await asyncio.wait_for(settle(), timeout_seconds)
    except asyncio.TimeoutError:  # noqa: UP041 - distinct on Python 3.10
        return False


@asynccontextmanager
async def example_sandbox(client, *, ttl_seconds):
    """Persist the job before sending a request. Retain it if cleanup is uncertain."""
    job_id = f"agent-{uuid.uuid4().hex}"
    identity = {"sandbox_id": None, "created_at": None}
    with tempfile.NamedTemporaryFile(
        "w", prefix="tplr-job-", suffix=".jsonl", delete=False
    ) as record:

        def persist():
            print(json.dumps({"job_id": job_id, **identity}), file=record, flush=True)
            os.fsync(record.fileno())

        def remember(sandbox_id, created_at):
            identity.update(sandbox_id=sandbox_id, created_at=created_at)
            persist()

        persist()
        print(f"Recovery record: {record.name} (job {job_id})", file=sys.stderr)
        error = None
        try:
            yield await _start(client, job_id, ttl_seconds, remember)
        except BaseException as exc:
            error = exc
            raise
        finally:
            record.close()
            # Definitive admission rejections did not create a sandbox.
            denied = identity["sandbox_id"] is None and getattr(
                error, "status", None
            ) in (400, 401, 402, 403, 422, 429)
            if denied or await settle(reconcile_job(client, job_id=job_id, **identity)):
                Path(record.name).unlink()
            else:
                message = (
                    f"Cleanup unconfirmed. Keep {record.name} and check job {job_id}."
                )
                if error is None:
                    raise RuntimeError(message)
                print(message, file=sys.stderr)


class _CliUnconfirmed(Exception):
    """CLI status alone cannot distinguish transport loss from a denial."""


class _Cli:
    """CLI adapter for example 39's exit trap. No SDK installation required."""

    async def _run(self, *args):
        proc = await asyncio.create_subprocess_exec(
            "tplr", "--json", "sandbox", *args, stdout=asyncio.subprocess.PIPE
        )
        try:
            stdout, _ = await proc.communicate()
        finally:
            if proc.returncode is None:
                proc.kill()
                await proc.wait()
        if proc.returncode:
            raise _CliUnconfirmed("sandbox CLI request failed")
        return json.loads(stdout)

    async def list(self, *, job_id):
        rows = await self._run("list", "--job-id", job_id)
        return [SimpleNamespace(**row) for row in rows]

    async def delete_by_job(self, job_id):
        return (await self._run("delete", "--job-id", job_id, "--yes"))["deleted"]


if __name__ == "__main__":
    directory = Path(sys.argv[1])
    job = (directory / "job").read_text().strip()
    created = (directory / "created.json").read_text()
    try:
        sb = json.loads(created)
    except json.JSONDecodeError:
        # Even a truncated response can leave a live job.
        sb = {}
    if not isinstance(sb, dict) or sb.get("job_id", job) != job:
        sys.exit("unexpected sandbox job")
    if not asyncio.run(
        reconcile_job(
            SimpleNamespace(sandboxes=_Cli()),
            job_id=job,
            sandbox_id=sb.get("id", sb.get("sandbox_id")),
            created_at=sb.get("created_at"),
        )
    ):
        sys.exit("cleanup unconfirmed")
