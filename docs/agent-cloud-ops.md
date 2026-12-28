# Templar Agent Cloud Ops

This doc is for coding agents operating Templar as a customer cloud platform, not for provider or verifier work.

Use this when the user wants any of:

- login or API tokens
- balance or card funding
- GPU/CPU rentals
- serverless deploys
- inference endpoints
- Tau agents
- Python SDK automation

## 0. Control Plane Decision

Pick the control plane first:

- needs shell access or a machine: rentals
- needs a public URL or HTTP API: `tplr deploy`
- needs Python automation: `TemplarClient`
- needs credits or payment history: account ops
- needs to run untrusted or agent-generated code in isolation: sandboxes (beta, `tplr sandbox`; see [sandboxes.md](sandboxes.md))

## 1. Auth

Canonical CLI auth:

```bash
curl -sSL https://tplr.ai/install.sh | bash
tplr login
```

Headless auth:

```bash
tplr login --device-code
```

Programmatic auth:

```bash
tplr tokens create my-agent-token
export TPLR_API_TOKEN="basilica_..."
```

## 2. Funding And Balance

Check credits:

```bash
tplr balance
```

Buy credits with a card:

```bash
tplr fund --usd 25
```

For scripts, `tplr --json fund --usd 25` prints the purchase with its
`checkout_url` and returns without waiting. Someone must open that URL and pay.

List card payments:

```bash
tplr fund list --limit 100 --offset 0
```

Current operator facts from the CLI:

- card purchases are whole US dollars from $10 to $5,000
- credits are added shortly after the purchase is `completed`
- Crypto deposits are no longer accepted: never send funds to a deposit address, including one
  issued earlier; it will not be credited automatically
- there is no separate `top-up` verb; `tplr fund` is the funding entrypoint

## 3. Rentals

Discover capacity:

```bash
tplr ls
tplr ls h100
tplr ls --price-max 5 --country US
tplr ls --compute secure-cloud
```

Ensure SSH key registration:

```bash
tplr ssh-keys list
tplr ssh-keys add
```

Create a rental:

```bash
tplr up h200 --gpu-count 8 --compute secure-cloud
```

For GPU offering IDs beginning with `sc1-`, save one private, unique start key
(such as a UUID), the account, exact offering ID, registered SSH key ID and
rental name before starting. The key must be 1–128 visible ASCII characters
without spaces. Keep it out of shared logs and shell history. Use the saved
values even if the offering disappears from the catalog. Disable shell tracing.

```bash
tplr up --offering-id "$OFFER_ID" --name "$RENTAL_NAME" --ssh-public-key-id "$SSH_ID" --idempotency-key="$START_KEY" --detach
```

If the response is lost, repeat that exact command. A different key requests
a new purchase. In an interactive terminal the CLI can generate a key for a
new rental and asks you to confirm you saved it before sending. Scripts must
provide a key. Other GPU and CPU offerings keep their existing start commands.

To abandon a keyed start even before receiving the rental ID, run
`tplr --json cancel-start --idempotency-key="$START_KEY"`. Repeat with the
same account and key while the status is `pending`. Only `settled` confirms
completion. A 404 can race the initial start. Check the account and key and
retry the same cancellation with backoff after a racing 404, transport error
or 503. Do not submit another purchase while the outcome is unknown.

The Rust SDK exposes `start_secure_cloud_rental_with_key(request, key)` and
`cancel_secure_cloud_rental_start(key)` returning `CancelRentalStart::Pending`
or `CancelRentalStart::Settled` for cancellation. The V2 API takes one
`Idempotency-Key` header on `POST /v2/secure-cloud/rentals/start` for
`sc1-` offerings. Supply the usual JSON request and omit `min_cuda_major`.
Use the same header and **no body** for
`POST /v2/secure-cloud/rentals/cancel-start` (202 pending, 204 settled).

Operate the machine:

```bash
tplr ps
tplr status <rental-id>
tplr ssh <rental-id>
tplr exec "nvidia-smi" --target <rental-id>
tplr cp ./local.txt <rental-id>:/workspace/local.txt
tplr restart <rental-id>
```

Teardown:

```bash
tplr down <rental-id>
tplr down --all
```

Persistent volume flow for secure-cloud:

```bash
tplr volumes create --name cache --size 100 --provider cyan --region us-texas-1
tplr volumes attach cache --rental <rental-id>
tplr volumes list
tplr volumes detach cache --yes
tplr volumes delete cache --yes
```

## 4. Serverless Deploys

Inline code:

```bash
tplr deploy 'print("hello")' --name hello --port 8000 --ttl 300
```

Python file:

```bash
tplr deploy my_api.py --name my-api --port 8000 --pip fastapi uvicorn --ttl 600
```

Container image:

```bash
tplr deploy nginxinc/nginx-unprivileged:alpine --name nginx-demo --port 8080 --ttl 300
```

GPU deploy:

```bash
tplr deploy inference.py --name gpu-model --gpu 1 --gpu-model H100 --memory 32Gi --pip torch
```

Storage-backed deploy:

```bash
tplr deploy hello.py --name stateful-app --storage --storage-path /data
```

Manage deploys:

```bash
tplr deploy ls
tplr deploy status my-app --show-phases
tplr deploy logs my-app --follow
tplr deploy scale my-app --replicas 3
tplr deploy delete my-app --yes
```

Current command name is `tplr deploy delete`, not stale `basilica deployments delete`.

## 5. Inference Templates

vLLM:

```bash
tplr deploy vllm Qwen/Qwen2.5-0.5B-Instruct --name my-llm
```

SGLang:

```bash
tplr deploy sglang Qwen/Qwen2.5-0.5B-Instruct --name my-sglang
```

For very large models:

- expect longer startup and health-check tuning
- prefer rentals if the workload needs manual control or long warmup

## 6. Tau

```bash
tplr summon tau
```

## 7. Private Deployments

Create a private deployment:

```bash
tplr deploy my_api.py --name private-app --port 8000 --private
```

Manage share tokens:

```bash
tplr deploy share-token status private-app
tplr deploy share-token regenerate private-app
tplr deploy share-token revoke private-app --yes
```

## 8. Python SDK

Install:

```bash
pip install tplr-sdk
```

Basic client:

```python
from tplr import TemplarClient

client = TemplarClient()
health = client.health_check()
print(health.status)
```

High-level deploy:

```python
from tplr import TemplarClient

client = TemplarClient()
deployment = client.deploy(
    name="hello-api",
    source="app.py",
    port=8000,
    pip_packages=["fastapi", "uvicorn"],
    ttl_seconds=600,
)
print(deployment.url)
```

Secure-cloud rental using the saved values from the rentals section above

```python
import os
from tplr import TemplarClient

client = TemplarClient()
offer = os.environ["OFFER_ID"]
rental = client.start_secure_cloud_rental(
    offering_id=offer,
    ssh_public_key_id=os.environ["SSH_ID"],
    name=os.environ["RENTAL_NAME"],
    idempotency_key=os.environ["START_KEY"] if offer.startswith("sc1-") else None,
)
print(rental.ssh_command)
```

To cancel by key, call `client.cancel_secure_cloud_rental_start(os.environ["START_KEY"])`
and follow the same pending and retry rules as the CLI.

Balance and usage:

```python
balance = client.get_balance()
usage = client.list_usage_history(limit=20, offset=0)
```

Buy credits with a card (the user pays at `checkout_url`):

```python
purchase = client.create_card_purchase(25)  # US dollars
print(purchase["checkout_url"])
status = client.get_card_purchase(purchase["id"])["status"]  # pending, completed, expired
```

SDK caveats:

- `deploy()` blocks until readiness
- public deployments are default
- card purchase methods need tplr-sdk 0.37.0 or newer; before that, use `tplr fund --usd`
- for failure details, low-level `get_deployment(name).message` is more reliable than `deployment.status().message`

## 9. Cost Discipline

Treat these as cost-bearing actions:

- `tplr up ...`
- `tplr deploy ...`
- `tplr summon ...`
- `tplr sandbox create` / `client.sandboxes.create(...)` (billed until deleted or TTL; delete in a `finally`/`trap`)
- SDK create/start methods

Agent defaults:

- check `tplr balance` first
- use TTLs for deploys unless persistence is explicitly requested
- tear down rentals when finished unless the user asked to keep them

## 10. Best Source Files

- `AGENTS.md`
- `README.md`
- `docs/GETTING-STARTED.md`
- `config/README.md`
- `examples/README.md`
- `examples/15_cli_deploy/README.md`
- `examples/inference/README.md`
- `crates/basilica-cli/src/cli/handlers/`
- `crates/basilica-sdk-python/README.md`
- `crates/basilica-sdk-python/python/tplr/__init__.py`

## TODO

- add shell-tested end-to-end examples for funding -> deploy -> cleanup
- add a spend/usage troubleshooting section once the CLI exposes richer billing history
