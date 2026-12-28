# Release environment protection

The tag-triggered release workflows are gated by GitHub deployment environments.
Jobs that publish public artifacts declare an `environment:` in YAML; the
environment's **protection rules** are configured in the repository settings
and are what actually enforces human approval, wait timers, or branch
restrictions.

## Environments in use

| Environment     | Used by                                              | Purpose                                                      |
|-----------------|------------------------------------------------------|--------------------------------------------------------------|
| `cli-release`   | `.github/workflows/release-cli.yml` — `create-release` job | Gate for the whole CLI release pipeline (binaries depend on this job) |
| `auth0-variables` | `.github/workflows/release-cli.yml` — `build-binaries` matrix | Provides Auth0 build-time variables (secrets)                |
| `pypi`          | `.github/workflows/release-python-sdk.yml` — `publish-to-pypi` (tplr-sdk) and `publish-basilica-sdk` (transition metapackage) jobs | PyPI trusted-publishing OIDC audience + gate before upload   |

## Required GitHub-side setup

Go to **Settings → Environments** in the `templar-labs/basilica` repo and for
each of `cli-release` and `pypi`:

1. **Add protection rule: Required reviewers.** Add the maintainers who should
   approve each release. With a single approver the release blocks on one
   click; with multiple the first approver unblocks it.
2. **Restrict deployment branches/tags to `main` only.** Under "Deployment
   branches and tags" pick "Selected branches and tags" and add only `main`.
   This prevents a pushed tag on a feature branch from triggering a release.
3. Leave wait timer at 0 unless you want a forced cooling-off period.

For `pypi` specifically, the existing trusted-publishing configuration (OIDC
audience, PyPI project name) must remain in place — only add protection rules,
do not change the publisher configuration. Both PyPI projects released by the
workflow, `tplr-sdk` and `basilica-sdk`, need a trusted-publisher entry for this
repository, workflow `release-python-sdk.yml` and environment `pypi`. With a
required-reviewer rule, each of the two publish jobs waits for its own approval
(`publish-basilica-sdk` starts only after `publish-to-pypi` succeeds).

`auth0-variables` does **not** need a reviewer gate: its sole job is to feed
build-time variables into the binary build matrix, and the pipeline is already
blocked upstream by `cli-release`.

## Verifying the gate works

After configuring `cli-release`:

1. Push a throwaway tag `basilica-cli-v0.26.1-test` (or use `workflow_dispatch`).
2. Workflow starts, `create-release` job enters "Waiting for review" status.
3. No binary build job runs until the review is approved.
4. Approve via the Actions UI; pipeline continues.

For `pypi`:

1. Push a throwaway tag `basilica-sdk-python-v0.26.1-test`.
2. All wheel build jobs run (they are not gated — they only produce artifacts
   in the runner, no external side effects).
3. `publish-to-pypi` enters "Waiting for review" before any upload happens.
4. Approve → PyPI receives the `tplr-sdk` upload.
5. `publish-basilica-sdk` then waits for review; approve → PyPI receives the
   `basilica-sdk` transition package.

## Verify the Homebrew tap

[Verify Homebrew](../.github/workflows/verify-homebrew.yml) checks the public
`templar-labs/homebrew-tap` formula against the latest stable CLI release and
its published archives. Only the tap's scheduled reconciler updates the formula.
The verifier uses its built-in read-only job token for GitHub API rate limits.
The release repository needs no tap credentials.

- **CLI.** The build creates a prerelease. Promotion to a stable
  `basilica-cli-vX.Y.Z` starts verification and requires that version or a
  newer stable CLI. Check all four platform archives before promotion.
- **Python SDK.** The release workflow calls verification after publishing both
  packages and their GitHub release, on tag pushes and manual runs. An SDK
  release checks the latest stable CLI even if the two versions differ.
- **Manual check.** Run **Verify Homebrew** on `main` to recheck the latest
  stable CLI without publishing anything. After promoting a CLI tag that
  predates the workflow, set `require_cli` to the expected version (for example
  `1.2.3`) to guard against a stale release listing. Use the same check if
  automation suppresses a release event.

Allow up to 30 minutes for the tap to catch up. On failure, inspect the
checker log, the CLI archives and checksums, and the
[tap reconciliation runs](https://github.com/templar-labs/homebrew-tap/actions/workflows/reconcile.yml).
The tap's **Run workflow** button only tests the candidate. After correcting
the issue, wait for the next scheduled reconciliation or ask a tap maintainer
to request an update with their existing access.

```bash
gh api repos/templar-labs/homebrew-tap/dispatches -f event_type=reconcile
```

Wait for the tap run to finish, then run **Verify Homebrew** on `main`.
Leave release tags, binaries and PyPI uploads intact.

To update the checker, review a signed tap commit and pin both its full SHA
and the SHA-256 of `scripts/reconcile.py` in the verifier. Run the release
checks before merging the pin update.
