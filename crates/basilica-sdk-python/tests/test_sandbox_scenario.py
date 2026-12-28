"""Deterministic fault tests for the customer examples and acceptance scenario."""

import asyncio
import importlib.util
import json
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

EXAMPLES = Path(__file__).resolve().parents[3] / "examples"
spec = importlib.util.spec_from_file_location(
    "sandbox_scenario", EXAMPLES / "sandbox_scenario.py"
)
scenario = importlib.util.module_from_spec(spec)
spec.loader.exec_module(scenario)

JOB = "agent-123"
ID = "sb-0123456789abcdef"
WHEN = "2026-11-06T00:00:00Z"


def row(job=JOB, created=WHEN, running=True):
    return SimpleNamespace(job_id=job, id=ID, created_at=created, is_running=running)


@pytest.fixture()
def client(monkeypatch):
    monkeypatch.setattr(scenario, "_POLL_SECONDS", 0.001)
    api = AsyncMock()
    api.create.return_value = row(running=False)
    api.wait_running.return_value = row()
    return SimpleNamespace(sandboxes=api)


def reconcile(client, *, known=True, timeout=1):
    return asyncio.run(
        scenario.reconcile_job(
            client,
            job_id=JOB,
            sandbox_id=ID if known else None,
            created_at=WHEN if known else None,
            timeout_seconds=timeout,
        )
    )


def test_one_billable_post_records_identity_before_wait_and_returns_only_metrics(
    client,
):
    events = []
    api = client.sandboxes

    async def wait(*args, **kwargs):
        events.append("wait")
        return row()

    api.wait_running.side_effect = wait
    session = AsyncMock()
    api.connect.return_value.__aenter__.return_value = session
    session.run.side_effect = [
        SimpleNamespace(ok=True, stdout=b"1000\n"),
        SimpleNamespace(exit_code=3),
    ]
    session.read_file.side_effect = lambda path: session.write_file.call_args.args[1]
    session.stat.return_value = SimpleNamespace(size=1024 * 1024)
    receipt = asyncio.run(
        scenario.run_job(
            client,
            job_id=JOB,
            ttl_seconds=300,
            domain="sandbox.example.org",
            on_created=lambda sid, when: events.append((sid, when)),
        )
    )
    api.create.assert_awaited_once_with(
        profile="agent",
        network="none",
        cpu="1",
        memory="2Gi",
        job_id=JOB,
        idempotency_key=JOB,
        ttl_seconds=300,
    )
    assert events == [(ID, WHEN), "wait"]
    api.connect.assert_awaited_once_with(ID, domain="sandbox.example.org")
    assert set(receipt) == {"sandbox_id", "created_at", "timings_ms"}
    assert set(receipt["timings_ms"]) == {
        "running",
        "exec",
        "first_exec",
        "write",
        "stat",
        "read",
    }
    assert all(value >= 0 for value in receipt["timings_ms"].values())


def test_lost_create_and_delete_responses_are_reconciled_by_exclusive_job(client):
    api = client.sandboxes
    api.create.side_effect = TimeoutError
    with pytest.raises(TimeoutError) as err:
        asyncio.run(scenario.run_job(client, job_id=JOB, ttl_seconds=300))
    assert err.value.sandbox_id is err.value.created_at is None
    api.create.assert_awaited_once()
    api.list.side_effect = [[], OSError(), [row()], [], []]
    api.delete_by_job.side_effect = TimeoutError
    assert reconcile(client, known=False)
    api.delete_by_job.assert_awaited_once_with(JOB)
    assert api.list.await_count == 5


@pytest.mark.parametrize(
    "rows",
    [
        [row(), row()],
        [row(job="other")],
        [row(created="2026-11-06T10:00:00Z")],
    ],
)
def test_stale_cleanup_never_removes_an_ambiguous_or_replaced_sandbox(client, rows):
    api = client.sandboxes
    api.list.return_value = rows
    assert not reconcile(client)
    api.delete.assert_not_called()
    api.delete_by_job.assert_not_called()


def test_unknown_create_with_no_visible_result_stays_unconfirmed(client):
    client.sandboxes.list.return_value = []
    assert not reconcile(client, known=False, timeout=0.02)
    client.sandboxes.delete_by_job.assert_not_called()


def test_accepted_delete_must_disappear(client):
    client.sandboxes.list.return_value = [row()]
    assert not reconcile(client, timeout=0.02)
    client.sandboxes.delete_by_job.assert_awaited_once_with(JOB)


def test_cancellation_settles_create_and_confirms_removal(
    client, tmp_path, monkeypatch
):
    monkeypatch.setattr(scenario.tempfile, "tempdir", str(tmp_path))
    api = client.sandboxes
    events = []

    async def main():
        posted = asyncio.Event()
        release = asyncio.Event()

        async def create(**kwargs):
            job = kwargs["job_id"]
            (record,) = tmp_path.glob("*.jsonl")
            assert json.loads(record.read_text())["job_id"] == job
            posted.set()
            await release.wait()
            events.append("created")
            api.list.side_effect = [[row(job)], [], []]
            return row(job)

        async def delete(job):
            events.append("deleted")

        async def work():
            async with scenario.example_sandbox(client, ttl_seconds=300):
                pytest.fail("cancelled caller reached the session")

        api.create.side_effect = create
        api.delete_by_job.side_effect = delete
        task = asyncio.create_task(work())
        await posted.wait()
        for _ in range(3):
            task.cancel()
            await asyncio.sleep(0)
        api.list.assert_not_called()
        release.set()
        with pytest.raises(asyncio.CancelledError):
            await task

    asyncio.run(asyncio.wait_for(main(), 3))
    assert events == ["created", "deleted"]
    assert not list(tmp_path.iterdir())


def test_failed_wait_retains_original_record_when_replaced(
    client, tmp_path, monkeypatch
):
    monkeypatch.setattr(scenario.tempfile, "tempdir", str(tmp_path))
    api = client.sandboxes
    api.create.side_effect = lambda **kw: row(kw["job_id"], running=False)
    api.wait_running.side_effect = TimeoutError
    api.list.side_effect = lambda job_id: [row(job_id, created="2026-11-07T00:00:00Z")]

    async def work():
        async with scenario.example_sandbox(client, ttl_seconds=300):
            pytest.fail("failed wait reached the session")

    with pytest.raises(TimeoutError):
        asyncio.run(work())
    (record,) = tmp_path.glob("*.jsonl")
    pending, created = map(json.loads, record.read_text().splitlines())
    assert pending["job_id"] == created["job_id"]
    assert pending["sandbox_id"] is None
    assert (created["sandbox_id"], created["created_at"]) == (ID, WHEN)
    api.delete_by_job.assert_not_called()


def test_failed_episode_does_not_abandon_a_late_sibling(client, tmp_path, monkeypatch):
    monkeypatch.setattr(scenario.tempfile, "tempdir", str(tmp_path))
    monkeypatch.syspath_prepend(str(EXAMPLES))
    spec = importlib.util.spec_from_file_location(
        "agent_tool", EXAMPLES / "38_sandbox_agent_tool.py"
    )
    tool = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(tool)
    monkeypatch.setattr(tool, "TemplarClient", lambda: client)
    monkeypatch.setattr(tool, "EPISODES", 2)
    monkeypatch.setattr(tool, "TOOL_CALLS", [])
    monkeypatch.setattr(tool, "example_sandbox", scenario.example_sandbox)
    api = client.sandboxes
    started, deleted = [], []

    async def create(**kwargs):
        job = kwargs["job_id"]
        started.append(job)
        if len(started) == 1:
            return row(job, running=False)
        while not deleted:
            await asyncio.sleep(0.001)
        return row(job)

    async def delete(job):
        deleted.append(job)

    api.create.side_effect = create
    api.wait_running.side_effect = TimeoutError
    api.list.side_effect = lambda job_id: [] if job_id in deleted else [row(job_id)]
    api.delete_by_job.side_effect = delete
    with pytest.raises(TimeoutError):
        asyncio.run(asyncio.wait_for(tool.main(), 3))
    assert len(set(started)) == 2
    assert started == deleted
    assert not list(tmp_path.iterdir())


def test_empty_first_read_and_zero_deletions_do_not_leak_jobs(client):
    api = client.sandboxes
    api.list.side_effect = [[], [row()], [row()], [], []]
    api.delete_by_job.side_effect = [0, 1]
    assert reconcile(client)
    assert api.delete_by_job.await_count == 2


def test_rejected_create_does_not_hide_original_error_or_poll(
    client, tmp_path, monkeypatch
):
    monkeypatch.setattr(scenario.tempfile, "tempdir", str(tmp_path))
    rejection = RuntimeError("grant required")
    rejection.status = 403
    client.sandboxes.create.side_effect = rejection

    async def work():
        async with scenario.example_sandbox(client, ttl_seconds=300):
            pytest.fail("rejected create reached session")

    with pytest.raises(RuntimeError, match="grant required"):
        asyncio.run(asyncio.wait_for(work(), 2))
    client.sandboxes.list.assert_not_called()
    assert not list(tmp_path.iterdir())


def test_transient_cli_failures_recheck_ownership_before_retry(client):
    api = client.sandboxes
    api.list.side_effect = [scenario._CliUnconfirmed(), [row()], [row()], [], []]
    api.delete_by_job.side_effect = [scenario._CliUnconfirmed(), 1]
    assert reconcile(client)
    assert api.list.await_count == 5
    assert api.delete_by_job.await_count == 2
