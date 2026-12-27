"""Readiness rule for DeploymentStatus.is_ready.

`Active` only means the API accepted the deployment. A deployment is ready
when at least one replica is desired, every desired replica is ready and the
phase, when reported, is `ready`.
"""

import pytest

from tplr import DeploymentStatus


def _status(state="Active", ready=0, desired=1, phase=None) -> DeploymentStatus:
    return DeploymentStatus(
        state=state, replicas_ready=ready, replicas_desired=desired, phase=phase
    )


def test_active_without_ready_replica_is_not_ready():
    assert _status(ready=0, desired=1, phase="scheduling").is_ready is False
    assert _status(ready=0, desired=1).is_ready is False


def test_active_ready_with_all_replicas_is_ready():
    assert _status(ready=1, desired=1, phase="ready").is_ready is True
    assert _status(ready=2, desired=2, phase="ready").is_ready is True
    assert _status(state="Running", ready=1, desired=1).is_ready is True


def test_zero_or_missing_counts_are_not_ready():
    # What the API reports before the deployment's first status update.
    assert _status(ready=0, desired=0, phase="").is_ready is False
    assert _status(ready=0, desired=0).is_ready is False
    assert _status(ready=0, desired=0, phase="ready").is_ready is False


@pytest.mark.parametrize(
    "phase",
    [
        "pending",
        "scheduling",
        "pulling",
        "initializing",
        "storage_sync",
        "starting",
        "health_check",
        "degraded",
    ],
)
def test_startup_phases_are_not_ready_with_full_counts(phase):
    assert _status(ready=1, desired=1, phase=phase).is_ready is False


@pytest.mark.parametrize("state", ["Pending", "Failed", "Terminating"])
def test_non_active_states_are_not_ready(state):
    assert _status(state=state, ready=1, desired=1, phase="ready").is_ready is False


def _response(phase, ready, desired):
    from unittest.mock import MagicMock

    response = MagicMock()
    response.state = "Active"
    response.replicas.ready = ready
    response.replicas.desired = desired
    response.phase = phase
    response.progress = None
    response.container_statuses = []
    response.phase_progress = 0
    return response


def _deployment(responses):
    from unittest.mock import MagicMock

    from tplr import Deployment

    client = MagicMock()
    client.get_deployment = MagicMock(side_effect=responses)
    return Deployment(
        client=client,
        instance_name="uat-vllm",
        url="https://uat-vllm.example.test",
        namespace="u-test",
        user_id="test-user",
        state="Active",
        created_at="2026-12-25T00:00:00Z",
    )


def _bug_sequence():
    # 0/0 before the first status update, then scheduling, then ready.
    return [
        _response("", 0, 0),
        _response("scheduling", 0, 1),
        _response("health_check", 1, 1),
        _response("ready", 1, 1),
    ]


def test_wait_until_ready_waits_past_active_zero_replicas():
    from unittest.mock import patch

    deployment = _deployment(_bug_sequence())
    with patch("time.sleep"), patch.object(
        deployment, "_is_dns_resolvable", return_value=True
    ), patch.object(deployment, "_is_http_ready", return_value=True):
        status = deployment.wait_until_ready(timeout=60, poll_interval=1, silent=True)

    assert status.phase == "ready"
    assert (status.replicas_ready, status.replicas_desired) == (1, 1)
    assert deployment._client.get_deployment.call_count == 4


def test_wait_until_ready_times_out_on_zero_replicas():
    from unittest.mock import patch

    from tplr.exceptions import DeploymentTimeout

    deployment = _deployment([_response("", 0, 0)] * 10)
    with patch("time.sleep"), pytest.raises(DeploymentTimeout):
        deployment.wait_until_ready(timeout=5, poll_interval=1, silent=True)


@pytest.mark.asyncio
async def test_wait_until_ready_async_waits_past_active_zero_replicas():
    from unittest.mock import patch

    async def no_sleep(_seconds):
        return None

    deployment = _deployment(_bug_sequence())
    with patch("asyncio.sleep", side_effect=no_sleep), patch.object(
        deployment, "_is_dns_resolvable_async", return_value=True
    ), patch.object(deployment, "_is_http_ready_async", return_value=True):
        status = await deployment.wait_until_ready_async(
            timeout=60, poll_interval=1, silent=True
        )

    assert status.phase == "ready"
    assert deployment._client.get_deployment.call_count == 4
