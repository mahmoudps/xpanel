# Hermes Agent for xPanel Ops Assistant

This optional xWHM add-on combines [Hermes Agent](https://github.com/NousResearch/hermes-agent/releases/tag/v1.0.7)
and a local [llama.cpp server](https://github.com/ggml-org/llama.cpp/releases/tag/b13523).
The default install contains neither runtime. No account data, provider credential,
Internet access or hosted inference endpoint is required.

Use the [local activation and recovery procedure](../../docs/operations/hermes.md) after
provisioning a reviewed runtime. **Running `enable` without options grants all currently
supported actions and sets the initial mode to automatic.** Saved policies take
precedence and can resume when a grant returns.

## Operator controls

Use the [Ops Assistant access and policy guide](../../docs/OPERATIONS.md#xpanel-ops-assistant).
For a limited trial, run the installed activation tool as root with
`enable --actions linux-health,analyze-logs,hermes-review --default-mode approval`.
Check each saved policy in xWHM before proceeding. Review Linux health, then
request the Hermes review. Check its
recommendation in the summary, the action in Approvals and the result in History.
An automatic action may execute during a review. **Suggest only** allows a
recommendation without a preview, queue entry or execution. **Denied** removes the
action from subsequent choices. Applying either mode to `hermes-review` stops new
inference. Set `hermes-review` to Denied before retiring the worker.

Without `--actions`, the installer reads the fixed catalogue from the active release's
`xpanel-api --list-ops-actions` and the current service controls from
`xwhmapi GET /api/server/service-manager`. It includes restart where allowed and
both boot operations for editable units. The API checks service state again before
execution. The snapshot stays fixed across upgrades and changes in service availability.
If discovery fails or the snapshot exceeds 96 actions, activation stops. Use
`--actions` to select up to 96 distinct names including `hermes-review` without discovery.

The default writes `XPANEL_OPS_DEFAULT_MODE=automatic` before the grants.
`--default-mode approval` writes only the activation flag and grants. Check for
other API environment settings that could supply a default mode. Retirement accepts
only these two file formats and preserves the managed files in the retirement directory.
The format check cannot detect a replacement with another valid grant list.

Each review uses a fresh agent with no terminal, web, memory, plugin tool or direct
administrative handle. The worker runs [AIAgent](https://github.com/NousResearch/hermes-agent/blob/364f6582025d4c9c85690e1030924699f175b02d/run_agent.py)
in process and refuses a nonempty tool surface. The request names only currently
permitted operations. The returned index selects at most one. Rust checks the grant
again and builds the actual request. It never interprets text as instructions.
A successful review can result in no selection, a suggestion, a manual referral, a deferred action,
a queued approval or a separate operation with its own result. Irreversible effects
require the same care as the corresponding native operation.

The worker and local model share a private network namespace. The inference address
is loopback inside that namespace. The local client uses a non-secret placeholder for
the library's required API field. The model service has no published port. The only
application transport is a private Unix stream at `/run/xpanel-hermes/agent.sock`.
Each direction is one UTF-8 JSON line. The readiness request checks the local model's
health endpoint without running inference. Reviews include the summary, optional host
sample, recent authorized numeric signals and the effect for each available action.
Rust half-closes the request, checks both
socket ownership and peer identity, and accepts only `text` and `choice` in the reply.
The text limit is 2048 bytes. Each request also gives the local model a grammar that admits
only the offered action numbers or no choice, and at most 480 plain Latin or Arabic characters
of text. The token limit covers the longest such text, so a small model can neither select a
missing action nor end in the middle of its JSON. A text that reached the limit keeps its whole
sentences. The worker allows 120 seconds for a cold review of the full catalogue. The API
stops waiting after 125 seconds. Never retry an unconfirmed host change based only on the
recommendation.

## Package layout for an authorized installation

Build this optional component separately on a trusted build machine. Keep it out of
the default Rust package. Do not copy developer environments, profiles or caches.
Use root-owned, read-only artifacts in `/usr/local/lib/xpanel-hermes`.

| Component | Build input |
|---|---|
| `worker.py`, `activate.py`, `xpanel-hermes.service` | This directory, from the same revision as the API |
| `venv/bin/python` and the Hermes package | CPython 3.14 and the upstream frozen dependency lock at commit `364f6582025d4c9c85690e1030924699f175b02d`. Running `uv sync --frozen --no-dev` at that checkout creates an editable environment. Keep the matching source in its final location or build a non-editable environment there with `--no-editable`. |
| `llama-server` with its matching shared libraries | llama.cpp build `b13523` for the target OS and CPU. Verify the release digest and dynamic loader on that OS. |
| `model.gguf` | A reviewed local GGUF with at least 65536 tokens of actual context. The small [Qwen3.5 test artifact](https://huggingface.co/unsloth/Qwen3.5-0.8B-GGUF/tree/6ab461498e2023f6e3c1baea90a8f0fe38ab64d0) is for integration tests only. Evaluate decision accuracy and capacity separately before authorizing unattended changes. |

The separate `xpanel-hermes.service` template requires a dedicated non-login
`xpanel-hermes` system user with primary group `xpanel` and no supplementary
privileges. Never add it to `xpanel-agent`. The API identity must remain distinct.
The unit hides the panel configuration, state, logs and privileged socket directories.
Keep the runtime directory mode at `0750` and socket mode at `0660`. Use a separate
private temporary directory for the worker. Never reuse an operator's Hermes profile.
Keep the model and its libraries outside writable locations.

The unit limits the worker and model together to 150% CPU and 3 GiB
of memory. These are ceilings. The model stays loaded while the unit is running.
For zero idle model use, disable inference and stop the optional unit. Disabling
only the web page stops new reviews and leaves any independently started unit running.
Slow, incompatible or missing models leave the local assessment available.
The model's explanation is untrusted. Validate service health, applied changes and
restore results independently.

## Sizing the test configuration

With the 0.8B Q4_K_M test model, two CPU threads, one request at a time and
65536 tokens of context, the full source checkout, Python environment, CPU tools
and model used about 1.09 GiB of disk. This excludes the operating system,
system Python, build caches and xPanel itself. In a short isolated trial the
worker and model together used 1.74 GiB of proportional memory while idle after
startup and peaked at 1.89 GiB during a review. They retained 1.88 GiB afterwards.
The model server keeps no finished prompts: in ten different reviews its private memory
stayed at 1.2 GiB, against 2.1 GiB and rising with the llama.cpp default cache.
Allow about 3 GiB of available RAM and 2 GiB of free disk for a similar trial.
Measure again for a different model, context size or workload. Check decision
quality independently before authorizing unattended changes.

## Verification without touching installed services

Run `python3 -B addons/hermes/test_activate.py` to test the file transitions with a simulated
service manager. Run `python3 -B addons/hermes/test_worker.py` to test the input and reply boundaries
and peer rejection. The inference test is skipped unless explicitly configured.
In a disposable network namespace with a fresh empty home, the pinned environment
and an approved local GGUF, set `XPANEL_TEST_LLAMA` and `XPANEL_TEST_GGUF` to absolute
local paths. Run the same script with the environment's Python. This starts and stops
one private inference process, exercises Hermes on synthetic observations over a Unix
socket pair and checks an Arabic response. It never runs the selected operation.

The API tests cover the choice index, session requirements, policy revisions,
unavailable measurements, socket identity and response framing. Run
`cargo test --locked -p xpanel-api --lib --test phase4b_contract_rbac -- ops_assistant`.
Validate the optional unit in an isolated filesystem containing the packaged executable
with `systemd-analyze verify --man=no addons/hermes/xpanel-hermes.service`.
