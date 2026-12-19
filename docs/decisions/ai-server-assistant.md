# Server assistant

## Operator contract

The page at `/whm/server/assistant` is off by default. An interactive root operator selects a
provider, model, key, language, roles, scopes and daily budget. The nine specialties change the
instructions for an investigation. They grant no additional access. The settings endpoint accepts
a key through the password control. On the local CLI use `key=@-` and keep the value out of the
command line. Omitting the key retains it only for the same provider. An empty value clears it.

Enabling a provider permits sending the operator's text and selected diagnostic measurements to
that provider. Keep secrets and personal data out of tasks. The redactor covers named credential
fields and recognizable credential formats. It cannot recognize every sensitive fact in prose.
No model is contacted while the switch is off. Switching it off during a request stops the next
step. A request already delivered to the provider may still be billed.

| Action | Contract | Behavior |
|---|---|---|
| Inspect | GET `/api/server/assistant` | Settings, key presence, models, grant choices, spend, redacted history and revision |
| Configure | POST `/api/server/assistant/settings` | Editable settings, optional key and expectedRevision. The server assigns owner and timestamps |
| Start | POST `/api/server/assistant/run` | mode and task up to 4,000 characters. The response identifies the running task |
| Decide | POST `/api/server/assistant/decision` | runId, proposalId, expectedRevision and approve. A pending decision is consumed before dispatch |

These routes require the xWHM listener and interactive root authority. Browser writes use the
same origin and anti-forgery checks as other settings. Bearer credentials and borrowed sessions
cannot configure a provider or approve a proposal.

## Execution

Chat and Investigate only read. Investigate records findings with a reference to a successful
read. Fix and scheduled reviews can propose changes. The scheduler checks once a minute, uses
UTC, validates the schedule owner's live root identity and suspends work during a lifecycle
operation. The run lock admits a single task or decision. The history holds 20 runs and
preserves unresolved proposals. An interrupted run is displayed as stopped. A decision interrupted
during dispatch remains unknown and must be checked on the service page before doing more work.

Each run and approval receives a distinct grant with a 20-minute expiry. The run has an
18-minute deadline. Normal completion revokes its grant. Each call goes through the MCP catalog
and the ordinary API router with only that bearer credential. A second restriction admits a
fixed list of server diagnostic operations. Dynamic paths, arbitrary URLs, shell commands,
raw log contents, tenant files, sign-in functions and assistant management are excluded.
The model sees filtered measurements and service states. The server tuning read also exposes the
reviewable rows and revision. Applying or reverting tuning requires a person, the ordinary
wizard's validation and current revision. Only a search-index rebuild can be authorized in
advance, and it requires the matching write scope and explicit inclusion in the allow-list.

The provider's response is untrusted. Tool output is delimited as data, and decisions are
enforced outside the model. A proposed write has an immutable argument set. Approval checks
the current grant again. A timeout, 202 or inconclusive server answer is reported as unknown.
A follow-up read is retained when the grant permits it. The operator should check the actual
state before relying on the model's explanation.

The server-settings store writes the state with mode 0600. The provider key is sealed with
a dedicated purpose and the server secret. The host agent sends one bounded HTTPS request to
a fixed provider host using a validated public address, with credentials on standard input.
Provider messages needed for a tool conversation stay in memory. Bounded history retains
redacted events and findings. Audit entries reference the run, grant, event and outcome.

## Provider and cost decisions

The adapters use non-streaming requests. The operator sees completed turns and tool events.
Provider-specific reasoning blocks and call identifiers pass back to the same provider during
the run. Each adapter translates its own tool format and usage counts.

| Provider | Protocol | Model and price reference |
|---|---|---|
| Anthropic | [Messages and tool use](https://platform.claude.com/docs/en/agents-and-tools/tool-use/overview) with the [version header](https://platform.claude.com/docs/en/api/versioning) | [Pricing](https://platform.claude.com/docs/en/about-claude/pricing) |
| OpenAI | [Responses and function calls](https://developers.openai.com/api/docs/guides/function-calling) | [Pricing](https://developers.openai.com/api/docs/pricing) |
| DeepSeek | [Chat completions with tools](https://api-docs.deepseek.com/guides/tool_calls) | [Models and rates](https://api-docs.deepseek.com/quick_start/pricing) |
| Google | [Gemini function calling](https://ai.google.dev/gemini-api/docs/function-calling) | [Pricing](https://ai.google.dev/gemini-api/docs/pricing) |

The static catalog is a list-price estimate in micro-USD per million tokens. Recheck it when
providers change their rates. A request is limited to 80,000 encoded bytes and a configured
output cap. The server reserves estimated input and maximum output before dispatch. It settles
against reported usage and keeps the reservation when a provider cannot confirm usage. A
retryable provider response permits one retry with its own reservation. An independent
provider-side spending limit is recommended. Provider pricing tiers and fees may differ.

The separation between access and diagnosis follows the concerns in
[Amazon Q Developer IAM](https://docs.aws.amazon.com/amazonq/latest/qdeveloper-ug/security-iam.html)
and [Datadog investigations](https://docs.datadoghq.com/bits_ai/bits_ai_sre/).
An answer is a recommendation. Findings link to evidence, and the panel owns authorization,
execution and verification. Fixture tests use a local agent response and require no live key.
