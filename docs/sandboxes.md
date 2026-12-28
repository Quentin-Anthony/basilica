# Sandboxes (beta)

The restricted beta runs agent code as UID 1000 in an approved image.
Set up [access](#before-you-start) before creating a sandbox. You can run
commands and copy files over a WebSocket. Internet access, presigned
object transfers and custom images are unavailable in this beta.

## Before you start

1. **Turn on the CLI beta and log in again** so your login carries the
   sandbox scopes (`sandboxes:read`, `sandboxes:write`):

   ```bash
   export TPLR_EXPERIMENTAL_SANDBOX=1
   tplr logout && tplr login
   ```

   API tokens used by the SDK need the same two scopes.

2. **Configure the sandbox domain.** Each sandbox is reached at
   `wss://<sandbox id>.<sandbox domain>/v1/ws`. The domain belongs to the
   deployment you use and has no built-in default; clients refuse to send a
   token anywhere else.

   ```bash
   export TPLR_SANDBOX_DOMAIN="replace-with-the-domain-from-your-invitation"
   ```

   or, for the CLI, in `~/.config/tplr/config.toml`:

   ```toml
   [sandbox]
   domain = "<sandbox domain of your deployment>"
   ```

3. **Check your balance.** Metering starts when the sandbox reaches Running
   (`tplr balance`, `tplr fund --usd 25`). A create without enough
   credit fails with HTTP 402 / `InsufficientBalanceError`.

A valid login still needs an account grant. If a create returns 403,
check both the scopes and your invitation. If the service is draining,
list and delete existing jobs before trying again. Withdrawing an account
grant blocks new tokens. Revoke existing sandbox tokens separately.

## CLI

```bash
# Save a unique job ID before sending a billable request.
JOB="agent-$(python3 -c 'import uuid; print(uuid.uuid4().hex)')"
echo "$JOB"
tplr sandbox create --job-id "$JOB" --ttl 600 --network none --wait
tplr sandbox list --job-id "$JOB"

# Set ID to the sandbox returned for this job.
ID=sb-0123456789abcdef
tplr sandbox exec "$ID" -- id -u
tplr sandbox exec "$ID" --shell 'ls -la /workspace | wc -l'
printf 'hello\n' > input.txt
tplr sandbox cp input.txt "$ID:/workspace/input.txt"
tplr sandbox cp "$ID:/workspace/input.txt" output.txt
cmp input.txt output.txt
tplr sandbox status "$ID"

# Delete this job only. Check again until its list is empty.
tplr sandbox delete --job-id "$JOB" --yes
tplr sandbox list --job-id "$JOB"
```

A delete by job targets all your sandboxes with that job ID. Never share
or reuse it. If startup times out, keep the job ID and the original creation
time (`job_id` and `created_at` in a failed JSON wait response). Use the same account and endpoint
to check for a late create. If exactly one sandbox matches the job and creation time, request deletion and
confirm it disappears. Avoid deleting by a stale sandbox ID. Within 24 hours,
the same idempotency key and request body replay only while the object
exists. After removal the same key can create a new sandbox with the same ID.

| Command | Notes |
| --- | --- |
| `create` | `--profile agent\|rl`, `--image`, `--cpu`, `--memory`, `--disk`, `--ttl`, `--idle-timeout` / `--no-idle-timeout`, `--network none\|mirror\|internet`, `-e KEY=VALUE`, `--env-file`, `--job-id`, `--idempotency-key`, `--wait`. Platform variables (`BASILICA_*`, `SANDBOX_*`, `AWS_*`, `PATH`, …) cannot be set. If `--wait` fails after the sandbox was created, the error names the sandbox (`sandbox_id`, `job_id`, `created_at` with `--json`). Verify all three before cleanup. |
| `exec` | `--shell`, `--cwd`, `-e KEY=VALUE`, `--timeout` (at most 960 s, see [Limits](#limits-and-behaviour)), `--stdin`. Ctrl+C sends `INT` to the remote process; a second Ctrl+C within 2 s sends `KILL`. Exit status: the remote code, `124` on timeout, `128+N` when killed by signal N. `--json` prints stdout, stderr and the exit details. |
| `shell` | `--shell` (default `/bin/sh`), `--cwd`. Keepalive is automatic. The shell is one exec, so it ends after at most 960 s; it prints its limit when it starts. |
| `cp` | Single files. Mode bits of an uploaded file are kept. A download goes to a temporary file that replaces the destination only when the copy completes. |
| `token` | Mints a data-plane token for your own client (`--scope exec,fs:read,fs:write,transfer`, `--ttl`). Prints only the token on stdout. `--revoke` invalidates every token of the sandbox. |

No command takes a secret on the command line: tokens are minted on demand
from your login and never appear in argv, URLs or logs.

## Python SDK

The sandbox API is async-first. `client.sandboxes.sync` has the same
methods for blocking code.

```python
import asyncio
import uuid
from tplr import TemplarClient

async def main() -> None:
    sandboxes = TemplarClient().sandboxes
    job = f"agent-{uuid.uuid4().hex}"
    print(f"Keep this job ID for cleanup: {job}", flush=True)
    try:
        sb = await sandboxes.create(job_id=job, ttl_seconds=600, network="none")
        await sandboxes.wait_running(sb.id, timeout=180)
        async with await sandboxes.connect(sb.id) as session:
            await session.write_file("/workspace/input.txt", b"hello")
            result = await session.run(["cat", "/workspace/input.txt"], timeout=60)
            print(result.exit_code, result.stdout_text)
    finally:
        await sandboxes.delete_by_job(job)

asyncio.run(main())
```

- Reserve a fresh, exclusive `job_id` for every attempt. A delete by job
  targets all your sandboxes with that job ID. Never share or reuse it.
  After a lost create response, check
  `await sandboxes.list(job_id=job)` for late arrivals. Deletion is asynchronous.
  Confirm the job disappears. The examples keep recovery records if uncertain.
- The same `idempotency_key` and body replay within 24 hours only while
  the sandbox exists. Reusing the key after removal may create a different
  sandbox with the same ID. Never clean up a past run by ID alone.
- `connect(id, domain=...)` opens a session (domain defaults to
  `TPLR_SANDBOX_DOMAIN`). A session runs up to 16 long-running ops at
  once (exec, file reads/writes, transfers); more wait for a free slot.
- `run(...)` returns an `ExecResult` (`stdout`, `stderr`, `exit_code`,
  `ok`, `exited.truncated`). A non-zero exit is a result, not an exception.
- Files: `read_file`, `write_file`, `append_file`, `stat`, `list_dir`,
  `mkdir`, `remove`, `rename`.
- Use `read_file` and `write_file` for files in the restricted beta.
- `exec(..., timeout=)` / `run(..., timeout=)` may run past
  `MAX_EXEC_TIMEOUT_SECONDS` (960): the session presents a fresh token on the
  same connection before every expiry, so the limit is the sandbox TTL.
  See [Limits](#limits-and-behaviour).
- Errors: `SandboxNotFound`, `SandboxOperationError` (`code` such as
  `not_found`, `permission_denied`, `too_many_ops`), `SandboxDisconnected`,
  `SandboxTimeout`, `InsufficientBalanceError`, plus the SDK's
  `AuthorizationError` / `ValidationError`. All derive from `TemplarError`.
  If `create(wait=True)` fails after the sandbox was created, the exception's
  `sandbox_id`, `job_id` and `created_at` identify it for cleanup.

Keep `sandbox_scenario.py` beside these examples. Each creates billable work
and prints the path to its local cleanup record.

[`examples/37_sandbox_exec.py`](../examples/37_sandbox_exec.py),
[`examples/38_sandbox_agent_tool.py`](../examples/38_sandbox_agent_tool.py),
[`examples/39_sandbox_cli.sh`](../examples/39_sandbox_cli.sh).

## Rust SDK

`basilica_sdk::sandbox` has the REST methods on `TemplarClient`
(`create_sandbox`, `get_sandbox`, `list_all_sandboxes`, `delete_sandbox`,
`delete_sandboxes_by_job`, `create_sandbox_token`, `revoke_sandbox_tokens`)
and, behind the opt-in feature `sandbox`, `SandboxSession` for the data
plane:

```toml
basilica-sdk = { version = "0.37", features = ["sandbox"] }
```

```rust
use std::sync::Arc;
use std::time::Duration;
use basilica_sdk::sandbox::{CreateSandboxRequest, SandboxSession, SessionOptions};

let client = Arc::new(client);
// Supply a fresh job_id for this attempt and record it before the request.
let request = CreateSandboxRequest {
    job_id: Some(job_id.clone()),
    ..Default::default()
};
let work = async {
    let created = client.create_sandbox(&request, None).await?;
    let id = created.sandbox.id;
    client.wait_for_sandbox_running(&id, Duration::from_secs(180), Duration::from_secs(1)).await?;
    let session = SandboxSession::connect(Arc::clone(&client), &id, SessionOptions::new(&domain)?).await?;
    let out = session.run_command(["uname", "-a"]).await?;
    println!("{}", String::from_utf8_lossy(&out.stdout));
    session.close().await;
    Ok::<_, Box<dyn std::error::Error>>(())
}.await;
client.delete_sandboxes_by_job(&job_id).await?;
work?;
```

A session from `SandboxSession::connect` renews its token in band, so
`exec` accepts a `timeout_s` up to the sandbox TTL. Only a session built from
a fixed grant (`connect_with_grant`) refuses a `timeout_s` above
`sandbox::MAX_EXEC_TIMEOUT_SECONDS`, with `SandboxError::ExecTimeoutTooLong`.
Either way a timeout may be shortened to what the connection can carry;
`ExecHandle::timeout_s` reports the timeout used.

If your application installs a `tracing` subscriber, switch off the targets
in `sandbox::SENSITIVE_LOG_TARGETS` (`tungstenite`, `tokio_tungstenite`)
whatever `RUST_LOG` says: at `trace` level they log the WebSocket upgrade
request, token included. The `tplr` CLI always does.

```rust
let filter = tracing_subscriber::EnvFilter::from_default_env()
    .add_directive("tungstenite=off".parse()?)
    .add_directive("tokio_tungstenite=off".parse()?);
```

## Security model

- The control plane uses your normal Templar authentication. Data-plane
  tokens are short-lived, scoped (`exec`, `fs:read`, `fs:write`,
  `transfer`) and bound to one sandbox; `token --revoke` /
  `revoke_tokens` invalidates all of them.
- Clients send the token only in `Sec-WebSocket-Protocol`
  (`tplr.sandbox.v1, basilica.sandbox.v1, bearer.<token>`), never in a URL, and only to a
  host that is exactly `<sandbox id>.<configured sandbox domain>`. TLS is
  always verified.
- Tokens are redacted in `Debug`/`repr` output. A token you reveal
  (`tplr sandbox token`, `SandboxToken.reveal()`) is a password for
  that sandbox until it expires.
- Agent sandboxes use `network none`, including no DNS. Use `cp` or the
  WebSocket file methods. The RL profile is limited to internal accounts.

## Limits and behaviour

- Exec has no TTY. Output beyond the per-exec limit keeps the head and the
  tail and sets `truncated`.
- Sessions send a keepalive every 20 s and mint a new token about a minute
  before the current one expires (halfway through a token that lives less
  than two minutes). A session renews its token in band when supported.
  After an expiry close (code `4001`), the next operation reconnects.
  Operations in flight on the closed connection fail with `SandboxDisconnected`.
- **An exec lasts as long as its sandbox, not as long as one token.** It
  stays on the connection it started on, and one token carries that
  connection for at most 900 s plus a 60 s grace. A session renews the token
  on the same connection before every expiry, so an exec may run up to the
  sandbox TTL; the limit to plan against is the TTL. Against a server that
  does not accept in-band renewal, a timeout is shortened to the time left on
  the connection (the SDK opens a fresh connection first when that gives the
  exec its full timeout), so the exec ends as timed out (`124` in the CLI)
  instead of losing its connection. If renewal fails (control plane
  unreachable, tokens revoked) the connection closes and the exec fails with
  `SandboxDisconnected`, which is an infrastructure failure to re-run, not a
  result. Work that must survive a disconnect still belongs detached:

  ```bash
  tplr sandbox exec "$ID" --shell 'nohup python3 train.py > /workspace/train.log 2>&1 & echo $! > /workspace/train.pid'
  tplr sandbox exec "$ID" --shell 'kill -0 "$(cat /workspace/train.pid)" && echo running || echo done'
  tplr sandbox exec "$ID" -- tail -n 20 /workspace/train.log
  ```
- A sandbox past its TTL, or idle past its idle timeout, is deleted with
  everything in it. Copy results out first.

## Versioning and compatibility

The data plane speaks **`tplr.sandbox.v1`**. Clients also accept the
original name `basilica.sandbox.v1` for compatibility.

The rule for changes:

- **Within v1, additive only.** New optional fields, new event types,
  new error codes. Clients ignore unknown fields and event types and treat
  unknown error codes as `unknown`; servers keep accepting every v1
  request shape.
- **Breaking changes need v2.** A renamed or removed field, a changed
  meaning, or a new required field ships as `tplr.sandbox.v2`, offered
  by servers alongside v1 for a deprecation window announced in the
  changelog. Clients move by offering v2.

The REST API is under `/v1/sandboxes` and follows the same rule.
