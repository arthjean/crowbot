[PRD]
# PRD: Crow Bot provider hosts

## Changelog

| Version | Date | Author | Summary |
|---------|------|--------|---------|
| 1.0 | 2026-12-03 | Arthur Jean | Initial draft, after EP-011 of the parity PRD missed its latency target |

## Problem Statement

A bot owner who opens a conversation and sends a first message waits longer for the first answer than a message sent to a conversation that already runs. EP-011 of `tasks/prd-crow-bot-hermes-parity.md` started the session when a client opens a conversation (`Actor::warm` in `crates/crowbotd/src/conversation.rs`), and its last criterion still missed: on a signed-in ChatGPT, the first message of a conversation opened 15 seconds before reached its first agent event in a median of 1,778 ms against a target of 1,705 ms (`docs/harness-providers.md`, "Session start", run of 2026-12-02).

The cause is the shape of the provider layer, not the daemon's code:

- **One agent process per session.** Each conversation's session starts its own agent: for ChatGPT, a Bun process running `codex-acp` 2.6.0 that starts its own `codex app-server`. Each start hashes the 540 MB Codex runtime again (294 ms on a release daemon), spawns and initializes the agent (139 ms), and opens the session (903 ms) (`docs/harness-providers.md`, table of the same section).
- **Codex's first request is always cold.** `codex app-server` opens a connection to the model ahead of the first turn (its startup prewarm) with its default model and reasoning level; the adapter then sets the bot's model and level after `session/new`, so the first request of every session cannot reuse it. Codex's own log (`<data>/providers/codex/home/logs_2.sqlite`) records it as a non-incremental request with the reasons `model_changed` (20 occurrences) and `reasoning_changed` (21).
- **Codex's first turn does work later turns do not.** Inside Codex, the first turn of a session waits 400 to 1,550 ms before its request (the world state it builds, and an HTTP call it does not log), against 10 to 70 ms for later turns. With a mock model provider the same wait is about 15 ms, so it comes from features of a ChatGPT account (`apps`, `plugins`, `remote_plugin`, which start the `codex_apps` and `plugin-runtime` MCP servers that expose the user's ChatGPT connectors). These figures come from Codex 0.166.0's own log (Research Findings, "Codex's first-turn costs").
- **A resume that fails fails every turn.** Codex refuses `thread/resume` of a thread that never had a turn; the daemon now stores a warmed session only once a message goes to it, but any other refused resume still fails each turn of the conversation, where Hermes Agent and OpenBot both start a new session.

**Why now:** EP-011 is the last open epic of the parity PRD on latency, and its only remaining lever is the provider layer. Two references show the shape that removes these costs on the same subscriptions: OpenBot keeps one `codex app-server` per account that holds every thread, and Zed keeps one ACP connection per agent that every thread of the editor shares.

## Overview

The daemon keeps one long-lived agent process per provider, a **host**, and opens every conversation's session inside it. Arthur decided the split: Codex is driven natively over `codex app-server`'s own JSON-RPC protocol, as OpenBot does; Claude and Grok stay on ACP, as Zed does, because no Rust Claude Agent SDK exists and `claude-agent-acp` is built on the official one.

- **A host per provider and generation.** A host is one process under the daemon's lifetime guard, started from the program the profile resolves today (the `--agent` command, the user's executable, the installed runtime), with the provider home and config the daemon writes. The runtime check, the sandbox check, the spawn, and `initialize` run once per host, not once per session. A host serves sessions of every bot of that provider. Everything a host reads only at its start (program, runtime version, environment, the config file) forms its **generation**: when a session needs a different generation (a bot's folder was added, so the config that turns off skill files changes), a new host starts and the old one drains, ending once its last session closes.
- **Codex native.** The daemon speaks `codex app-server` 0.166.0 over stdio: `initialize` with `experimentalApi`, `account/read` for readiness, `thread/start` with the bot's model, folder, instructions as `developerInstructions`, the sandbox `read-only`, the approval policy `on-request`, approvals reviewed by `user`, and the daemon's tools as `dynamicTools`; `turn/start` with the reasoning level; `turn/interrupt`; `thread/resume`; `thread/unsubscribe`. The model and level are known at `thread/start`, so Codex's startup prewarm runs with them and the first request is incremental. The Codex runtime loses the Bun and `codex-acp` layers.
- **Claude and Grok on a shared ACP connection.** One `claude-agent-acp` 0.107.0 process and one `grok agent stdio` 1.0.77 process each hold many sessions (both verified: the adapter keeps a map of sessions, each its own SDK query and Claude CLI; Grok opened two sessions in one process in 172 and 186 ms). A session closes with `session/close`, which both advertise, not by killing a process.
- **The daemon's tools.** For Codex they are dynamic tools answered in the daemon (`item/tool/call`), with no bridge process and no per-session endpoint. Claude and Grok keep the MCP bridge of `mcp.rs`, one endpoint per session, named in each `session/new`.
- **Approvals unchanged in substance.** Codex's `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, and `item/permissions/requestApproval` become the daemon's approval requests, answered by the floors, the rules, the level, or a person, exactly as ACP requests are today. The daemon only ever answers `accept` (allow once), `decline`, or `cancel`, or grants a permission for one turn; never `acceptForSession`, a session scope, or an exec policy amendment.
- **Kept from today:** the daemon-owned provider homes, the warm start on open, a session stored only once a message went to it, the phase log of `provider/start_clock.rs`, SQLite as the source of truth, and model usage that belongs to the user.
- **Added:** a resume the provider refuses starts a new session with the handoff built from the stored events (`handoff.rs`), once, instead of failing every turn.

## Goals

| Metric | Baseline | Target | Checked by |
|--------|----------|--------|------------|
| Time from the first message to the first agent event, in a ChatGPT conversation a client opened at least 15 s before, against a message to a live session of the same bot | 1,778 ms against 1,550 ms (medians of five, 2026-12-02) | the upper bound of the 95% confidence interval of the ratio of medians is at most 1.10 (A3) | US-017 |
| The same for Grok | 2,386 ms for a new session's prompt against 2,032 ms live (medians of five, before the warm start, `docs/harness-providers.md`) | same target | US-017 |
| The same for Claude | not measured: no Claude runtime was installed on the measuring computer on 2026-12-02 | same target, measured once a person signs in to Claude | US-017 |
| Phases before the prompt of a new session when its host runs | 1,354 ms (ChatGPT, debug daemon) | the start log names the host as reused and holds no runtime check, spawn, or `initialize` | US-015 |
| Agent processes the daemon runs for N live sessions of one provider | N adapters (and N `codex app-server` for ChatGPT) | 1 host, plus one Claude CLI per Claude session (the adapter's own design) | US-003, US-009 |
| Conversations a refused resume leaves failing | every turn fails | 0: the turn runs on a new session | US-007 |

The 15 seconds and the 10% come from the parity PRD's latency goal. The ratio replaces the comparison of two medians of five because two runs of five cannot separate a 10% difference: on 2026-12-02 the two medians were 228 ms apart while the warmed side alone ranged over 917 ms (1,637 to 2,554 ms).

## Research Findings

- **OpenBot** (`/home/arthur/dev/openbot`, read for ideas only; its license is noncommercial): one `codex app-server --listen stdio://` per account holds every thread; it starts when the app starts and the account is signed in, readiness being `initialize` then `account/read`; it stops 30 minutes after its last use because Codex caches the tool lists of MCP servers for 30 minutes; threads are unsubscribed 5 minutes after their last turn; the model, the level, and a config map go in `thread/start`; its own tools are dynamic tools answered in its process through `item/tool/call`; a "thread not found" or "no rollout found" error starts a new thread. It does not start threads ahead of the first message, shares the user's `~/.codex`, and leaves apps and plugins on.
- **Zed** (`/home/arthur/dev/zed`): `AgentConnectionStore` keeps one ACP connection per agent, shared by every thread (`crates/agent_ui/src/agent_connection_store.rs:89`, `:186-191`), and calls `new_session`, `load_session`, or `resume_session` as soon as a conversation view opens (`crates/agent_ui/src/conversation_view.rs:1365`, `:1444-1476`). It sets `CLAUDE_CONFIG_DIR` per adapter process (`crates/agent_servers/src/acp.rs:1651-1668`).
- **Hermes Agent** (`/home/arthur/dev/hermes-agent`): sets the model at thread start and the level per turn, stores the thread id after a turn, and falls back to a new thread when a resume fails.
- **`codex app-server` 0.166.0** (`codex app-server generate-json-schema`, with and without `--experimental`, from the pinned binary): 106 client requests. Stable `thread/start` parameters: `model`, `modelProvider`, `config`, `cwd`, `sandbox`, `approvalPolicy`, `approvalsReviewer`, `developerInstructions`, `baseInstructions`, `personality`, `ephemeral`, `serviceName`; `dynamicTools` exists only in the experimental schema. The answers to `thread/start` and `thread/resume` echo `approvalPolicy`, `approvalsReviewer`, `sandbox`, `model`, `reasoningEffort`, and `instructionSources`; `thread/settings/updated` reports a later change. Stable `turn/start` parameters include `effort`, `model`, `sandboxPolicy`, `approvalPolicy`, `outputSchema`. Server requests: `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, `item/permissions/requestApproval`, `item/tool/call`, `item/tool/requestUserInput`, `mcpServer/elicitation/request`, `account/chatgptAuthTokens/refresh`, `attestation/generate`, and the legacy `applyPatchApproval` and `execCommandApproval`. Command and file decisions: `accept`, `acceptForSession`, an exec policy amendment, `decline` (the turn goes on), `cancel` (the turn stops). A permissions request is answered with the permissions granted and a scope, `turn` or `session`. The legacy decisions are `approved`, `approved_for_session`, `denied`, `abort`, and others. `--help` labels the whole subcommand "[experimental]".
- **`codex-acp` 2.6.0** (the installed adapter's `dist/index.js`): its `read-only` mode is `approvalPolicy: "on-request"`, `approvalsReviewer: "user"`, sandbox `{ type: "readOnly", networkAccess: false }`; its ACP session id is Codex's thread id (`sessionId: response.thread.id`, lines 42269, 43200, 43683), so the ids `provider_sessions` holds today are thread ids; it declines a permissions request by granting `{}` with scope `turn`.
- **`claude-agent-acp` 0.107.0** (the npm package of the pinned version, `dist/v1/acp-agent.js`): `this.sessions` holds every session of the process; each session is one `query()` of `@anthropic-ai/claude-agent-sdk` 0.3.323, which spawns its own Claude CLI; `session/set_config_option` changes the model live (`query.setModel`); `session/new` accepts initial `configOptions` (the unstable "Session options" proposal); `sessionCapabilities` advertises `close`.
- **Grok 1.0.77** (probed with no prompt): `initialize` in 384 ms advertises `loadSession`, `sessionCapabilities` `list`, `resume`, `close`; one process answered two `session/new` in 186 and 172 ms.
- **Codex's first-turn costs** (Codex 0.166.0's own log, `<data>/providers/codex/home/logs_2.sqlite`, read on 2026-12-02 during the review of EP-011, with no prompt sent for the purpose): the non-incremental reasons `model_changed` (20) and `reasoning_changed` (21); a first-turn wait of 400 to 1,550 ms against 10 to 70 ms for later turns; about 15 ms with a mock model provider. No document records these runs yet; US-002 records them again in `docs/harness-providers.md`.

Web research was not run: every fact above comes from the pinned binaries and the source trees on this computer, which are the versions the daemon runs.

## Assumptions & Constraints

| ID | Assumption | Risk | Validated by |
|----|------------|------|--------------|
| A1 | `thread/start`'s `config` map can carry `skills.config` entries, so one Codex host turns off each bot folder's skill files per thread | High: otherwise every new bot folder is a new generation | US-001 |
| A2 | Dynamic tools run under the `read-only` sandbox and `on-request` policy without a Codex approval, and their call reaches the client as `item/tool/call` | High: the daemon's tools are the harness | US-002 |
| A3 | Twenty interleaved pairs give a 95% interval of the ratio no wider than 0.20, enough to decide the 1.10 target; when it is wider, the run adds 20 pairs, up to 60; an interval still wider after 60 pairs decides nothing, and US-017 stays `IN_REVIEW` with the figures | Medium | US-017 records the width |
| A4 | With the model and level given at `thread/start`, Codex's first request is incremental (no `model_changed` or `reasoning_changed` in its log) | Medium | US-001 |
| A5 | The residual first-turn wait of a ChatGPT account falls to tens of milliseconds with `apps` and `plugins` off | Medium: it decides Open Question 1 | US-002 |
| A6 | `developerInstructions` keeps Codex's own base instructions and adds the bot's; `baseInstructions` would replace Codex's | Low | US-002 |
| A7 | A host that runs for 30 minutes with no session costs less than the starts it saves | Low | OpenBot's choice; not measured here |
| A8 | `claude-agent-acp` keeps sessions independent: one session's failure does not end the process | Medium | US-003 with the fake agent; US-006 on a real provider |
| A9 | A thread id that `codex-acp` stored resumes with `thread/resume` on the native host | Medium: a wrong guess fails each existing ChatGPT conversation once, then US-007 starts over | US-001 |

Constraints: model usage belongs to the user (a criterion that sends a prompt to a real provider is checked by a person); the daemon never reads, copies, or stores provider credentials (it never answers `account/chatgptAuthTokens/refresh` with tokens); provider binaries run unmodified; the daemon and the protocol crate take no GPL crate. Hosts apply wherever the daemon runs: Linux and Windows, which CI covers; a host is a child of the daemon, so the Windows job object of `lifetime.rs` ends it as it ends an agent today.

## Technical Decisions

**TD1. Codex native, Claude and Grok on ACP.** Options: ACP for all three over shared connections; native for all three; native Codex only. Native Codex removes the Bun and adapter layers, sets the model and level before the prewarm, and gives dynamic tools, which ACP does not carry. Claude has no Rust SDK (Arthur is writing one); `claude-agent-acp` is built on the official SDK and shares a process across sessions. Grok's ACP server is its own CLI. Decided by the product owner.

**TD2. A host per provider, not per account.** Each provider has one daemon-owned home today, so one account per provider; a host per provider is a host per account.

**TD3. Generations instead of restarts.** What a host reads only at its start cannot change under its running sessions. Options: restart the host, killing the sessions; refuse the change until the host is idle; start a new host and drain the old. Draining keeps running turns, so the daemon starts a new generation and closes the old host once its last session closes. A1 decides how often this happens for Codex.

**TD4. Dynamic tools for Codex.** Options: the MCP bridge named per thread in `config.mcp_servers` (stable schema); dynamic tools (experimental schema, used by OpenBot). Dynamic tools remove a process and an endpoint per session and Codex's 30-minute cache of MCP tool lists, which would hold a stale list across sessions of one host. A call reaches the daemon as the server request `item/tool/call`, which Codex sends only for a tool the daemon declared in that thread, and the model cannot forge the method: that replaces, for Codex, the rule that names a daemon tool by its MCP server. The runtime is pinned, so the experimental schema cannot change under the daemon; a pin bump reruns US-001 and US-002.

**TD5. The mode that asks first, without session modes.** Codex native has no session modes. The daemon sends codex-acp's `read-only` values (`on-request`, reviewer `user`, sandbox read-only without network) in each `thread/start`, `thread/resume`, and `turn/start`, checks them in the echo of `thread/start` and `thread/resume`, fails the turn naming the provider and the values when the echo differs, and stops the turn and closes the thread when `thread/settings/updated` reports other values. That is AGENTS.md's rule on the mode that asks first, applied to the values that define it.

**TD6. Requests that offer no allow-once answer.** `item/tool/requestUserInput` asks a person a question and `mcpServer/elicitation/request` asks for input to an MCP server: neither offers an allow-once answer, so AGENTS.md's existing rule (decline a request that offers no allow-once option) applies: answered `cancel` and `decline`, recorded as today's `ApprovalResolved` with the reason `NoAllowOnce`. `account/chatgptAuthTokens/refresh` and `attestation/generate` get a JSON-RPC error: the daemon holds no credential. The legacy `applyPatchApproval` and `execCommandApproval` are answered `denied`: the native host uses the v2 requests.

**TD7. A permissions request is an approval request.** `item/permissions/requestApproval` asks to widen the sandbox for the turn. codex-acp presents it today as an ACP request with an allow-once option, so it already passes through the floors, the rules, and the level. The native host keeps that: allowed, it grants the requested permissions with scope `turn`; declined, it grants `{}` with scope `turn`; never scope `session`.

**TD8. Tests keep the fake ACP agent.** `--agent <command>` keeps naming an ACP agent for every provider, so the daemon tests of `crates/crowbotd/tests/daemon` keep running unchanged. A debug-build flag `--codex-server <command>` names a program spoken to as `codex app-server`; `examples/fake_codex_server.rs` implements the requests the daemon sends.

**TD9. Host lifetime.** A host starts when a session needs it (a warm start on open, a message, a scheduled turn) and stops `HOST_IDLE_LIMIT` (30 minutes, OpenBot's figure, A7) after its last session closed. The daemon's lifetime guard covers a host as it covers an agent today (`lifetime.rs`): a host is an agent process.

**TD10. A refused resume starts a new session once.** Options: fail (today); retry the resume; start a new session with the handoff. The history lives in SQLite, so a new session with the handoff loses nothing the daemon owns.

## Superseded Guidance

This PRD changes these rules; US-018 rewrites them in AGENTS.md and the parity PRD, and until then this section governs where they conflict:

- AGENTS.md, "ACP stays at the edge": ACP types stay in the ACP adapter, and the app-server types of Codex stay in the Codex adapter.
- AGENTS.md, "The daemon owns approvals": Codex's "session mode `read-only`" becomes the values of TD5, checked as TD5 says.
- AGENTS.md, the recognition of a daemon tool by the server named in a field the agent sets: for Codex, a call is the server request `item/tool/call` (TD4).
- AGENTS.md, the harness's channel: Codex sessions have no MCP bridge and no per-session endpoint (TD4); Claude and Grok keep both.
- AGENTS.md, "Providers": one host per provider holds every session, instead of one agent per session.
- `tasks/prd-crow-bot-hermes-parity.md`: PD8 and its Non-Goal "Sharing one agent process across conversations"; EP-011's last criterion is checked by US-017.

## Non-Goals

- **A second account per provider.** One daemon-owned home per provider stays (TD2).
- **A Rust client of the Claude CLI's own protocol.** Arthur's SDK will plug in as an ACP agent or a host later.
- **Closing live sessions that sit idle.** A session with a turn behind it stays live as today; only a warmed session closes after `SESSION_IDLE_LIMIT`. Claude still runs one CLI per live session.
- **A wider Codex sandbox or approval policy** for bots on Full access (open decision of AGENTS.md).
- **Isolating Claude from the user's `~/.claude`** (open decision of AGENTS.md); the shared adapter makes it one `CLAUDE_CONFIG_DIR` per host when it is decided.
- **A change to the client or the protocol.** No client message, event, or field is added.
- **Starting hosts at daemon start.** A daemon started by systemd at login with no client attached starts no host.
- **macOS.** It stays unverified, as AGENTS.md records.
- **Moving stored sessions.** No migration rewrites `provider_sessions`: its ids are already thread ids (A9).

## Quality Gates

These commands must pass for every user story:
- `cargo fmt --all --check` - formatting of the root workspace (daemon and protocol)
- `cargo clippy --locked --all-targets --no-deps -- -D warnings` - lints of the root workspace, with no warning
- `cargo test --locked` - tests of the root workspace
- `cargo fmt --all --check --manifest-path crates/crowbot-desktop/Cargo.toml` - formatting of the client workspace
- `cargo clippy --locked --all-targets --no-deps --manifest-path crates/crowbot-desktop/Cargo.toml -- -D warnings` - lints of the client workspace, with no warning
- `cargo test --locked --manifest-path crates/crowbot-desktop/Cargo.toml` - tests of the client workspace

Unless a story says otherwise, "a test" means a test of `crates/crowbotd/tests/daemon` that starts the real daemon, attaches through the protocol, and drives `examples/fake_acp_agent.rs` (ACP) or `examples/fake_codex_server.rs` (Codex native). "The journal" is the file the fake agent appends each request it receives to, with its process id (`FAKE_AGENT_JOURNAL`); the fake Codex server also appends its arguments when it starts. A criterion marked "(real provider)" is checked by a person with a signed-in provider, because it spends the user's subscription; `/review-epic` records it as manual verification. A criterion marked "(probe)" is checked by an ignored test against the pinned Codex that sends no prompt.

## Epics & User Stories

### EP-001: The Codex app-server contract is known

What the native host relies on is observed on the pinned Codex before any code depends on it.

**Definition of Done:** `docs/harness-providers.md` holds a section "Codex app-server" that answers A1, A2, A4, A5, A6, and A9 from the pinned Codex 0.166.0, each answer with the run that gave it.

#### US-001: Probe the app-server contract without a prompt
**Description:** As the product owner, I want what the native host relies on checked on the real Codex without spending my subscription, so that no story builds on a guess.

**Priority:** P0
**Dependencies:** None

**References:** `crates/crowbotd/tests/daemon/session_start.rs` (the ignored real-provider test and `CROWBOT_REAL_PROVIDERS`), `crates/crowbotd/src/provider/codex.rs` (`config`).

**Acceptance Criteria:**
- [ ] Given `crates/crowbotd/tests/daemon/codex_contract.rs`, when `cargo test --locked` runs, then its tests are ignored
- [ ] Given `CROWBOT_REAL_PROVIDERS` unset, when the ignored tests run, then each says the variable is missing and passes without starting Codex
- [ ] Given a `thread/start` whose `config` map turns off a `SKILL.md` of a scratch folder (probe), when `skills/list` is called for that folder, then the section records whether the skill is listed as off (A1)
- [ ] Given a `thread/start` with a model and a level (probe), when Codex's log is read, then the section records whether it holds `model_changed` or `reasoning_changed` for that thread (A4)
- [ ] Given a thread id stored by `codex-acp` in the data folder's database (probe), when `thread/resume` is called with it, then the section records whether Codex resumed it (A9)
- [ ] Given a `thread/start` that Codex refuses (probe), when the error comes, then the section records its code and message verbatim

#### US-002: Probe what needs a prompt
**Description:** As the product owner, I want the few assumptions that need a real turn checked once by me, so that the cost to my subscription is a handful of short prompts.

**Priority:** P0
**Dependencies:** Blocked by US-001

**References:** `crates/crowbotd/tests/daemon/codex_contract.rs`.

**Acceptance Criteria:**
- [ ] Given `CROWBOT_CONTRACT_PROMPTS` unset, when the ignored tests run, then the prompt steps are skipped with a line saying so
- [ ] Given one turn that calls a dynamic tool under the `read-only` sandbox and the `on-request` policy (real provider), when it runs, then the section records whether the call came as `item/tool/call` and whether an approval request preceded it (A2)
- [ ] Given five turns with `apps` and `plugins` on and five off, interleaved (real provider), when they end, then the section records the median first-turn wait of each from Codex's log and the feature names the pinned Codex accepts (A5)
- [ ] Given one turn with `developerInstructions` (real provider), when the agent is asked to quote its first instruction, then the section records whether Codex's base instructions were kept (A6)
- [ ] Given the same runs, when they end, then the section records the counts of `model_changed` and `reasoning_changed` and the first-turn and later-turn waits that the Problem Statement cites
- [ ] Given a turn that fails (real provider), when it ends, then the section records its error and the step is marked failed

---

### EP-002: Claude and Grok sessions share one host

Every Claude or Grok session of the daemon opens inside one running host of its provider, which outlives the sessions and drains when its generation changes.

**Definition of Done:** a test opens three conversations of two bots on one provider and the journal records one process and three `session/new`; a test that adds a bot folder records a second process and the first one ending after its sessions close.

#### US-003: One ACP connection carries many sessions
**Description:** As a bot owner, I want my conversations with one provider to run in one agent process, so that a new conversation skips the agent's start.

**Priority:** P0
**Dependencies:** None

**References:** `crates/crowbotd/src/provider/acp.rs` (`run_session`, `SessionConfig`, `SessionCommand`, `AgentEvent`), `crates/crowbotd/src/daemon/providers.rs`, `crates/crowbotd/src/mcp.rs`.

**Acceptance Criteria:**
- [ ] Given two conversations of two bots on the same ACP provider, when each sends a message, then the journal records one process and two `session/new` with each bot's folder as `cwd`
- [ ] Given two sessions on one host, when both run a turn at once, then each conversation records only its own session's events
- [ ] Given a session on a host that holds another, when its bot's settings change, then the journal records `session/close` for it
- [ ] Given that close, when the other session's next turn runs, then the journal records it on the same process
- [ ] Given an agent that does not advertise `sessionCapabilities.close`, when a session closes, then the daemon sends no further request for it
- [ ] Given a `session/update` for a session id the host does not hold, when it arrives, then the daemon records no event
- [ ] Given each session, when it opens, then its `session/new` names an MCP bridge endpoint no other session names
- [ ] Given a daemon tool call through one session's endpoint, when it runs, then it is recorded in that session's conversation
- [ ] Given a session whose prompt the fake agent fails with an error, when the turn ends, then another session of the host runs its next turn on the same process (A8)
- [ ] Given an agent that advertises session options, when a session opens, then `session/new` carries the model and the level as `configOptions` and the journal records no `set_config_option` for it

#### US-004: A host's generation follows what it read at its start
**Description:** As a bot owner, I want a change of my bots' folders or my provider's program to reach new sessions without killing running ones, so that a running turn never ends because another bot was created.

**Priority:** P0
**Dependencies:** Blocked by US-003

**References:** `crates/crowbotd/src/provider/grok.rs` (its config names every bot's folder), `crates/crowbotd/src/provider/skill_roots.rs`.

**Acceptance Criteria:**
- [ ] Given a host running a turn, when a new bot with a new folder is created and opens a session, then the journal records a second process for the new session
- [ ] Given that second process, when the first host's turn ends, then the first host's session keeps running on the first process
- [ ] Given an old host whose last session closes, when it closes, then the old process ends within 5 seconds
- [ ] Given a change of the provider's executable in Settings, when the next session opens, then it opens on a new host started from the new program
- [ ] Given no change, when ten sessions open one after the other, then the journal records one process
- [ ] Given a new generation whose host fails to start, when the session opens, then the turn fails with the start's error and the old host keeps its sessions

#### US-005: A host starts, stops, and fails on its own
**Description:** As a bot owner, I want a host that ends to cost only the turns it held, so that the next message still gets an answer.

**Priority:** P0
**Dependencies:** Blocked by US-003

**References:** `crates/crowbotd/src/lifetime.rs`, `crates/crowbotd/src/stop.rs`.

**Acceptance Criteria:**
- [ ] Given a host with no session for `HOST_IDLE_LIMIT` on the test clock, when the time passes, then the host process ends
- [ ] Given a host that a new session needs during its idle wait, when the session opens, then the journal records it on that host's process
- [ ] Given a host killed while two of its sessions run turns, when it ends, then both turns end as `TurnFailed` with a message that names the provider's agent ending
- [ ] Given a host that ended, when the next message of one of its conversations is sent, then a new host starts and the journal records `session/resume` of the stored session
- [ ] Given a running host, when the daemon receives SIGTERM, then every host process ends before the daemon exits
- [ ] Given a daemon killed with SIGKILL, when the guard notices it, then every host process ends

#### US-006: Grok and Claude run on their host
**Description:** As a bot owner, I want Grok and Claude bots on the shared host with their isolation unchanged, so that sharing a process changes nothing a bot may do.

**Priority:** P1
**Dependencies:** Blocked by US-004

**References:** `crates/crowbotd/src/provider/claude.rs` (`session_meta`), `crates/crowbotd/src/provider/grok.rs`.

**Acceptance Criteria:**
- [ ] Given a Claude bot, when its session opens on a host, then `session/new` carries `settingSources: []` and `allowDangerouslySkipPermissions: false` in its `_meta`
- [ ] Given a Grok host, when it starts, then its environment and `config.toml` are those `grok.rs` writes today, with every bot's folder named
- [ ] Given a session whose agent reports that it left the mode that asks first, when the daemon sees it, then it closes that session alone and the host's other sessions keep running
- [ ] Given two new conversations of two Claude bots (real provider), when a person sends "Who is Zoé?" to each, then one adapter process holds both sessions
- [ ] Given a Grok bot (real provider), when a tool call needs approval, then the request reaches the client as today

---

### EP-003: A refused resume starts over

A conversation whose stored session the provider will not resume runs its next turn on a new session.

**Definition of Done:** a test in which the fake agent refuses every resume shows the message answered on a new session, with the handoff, and the new session stored.

#### US-007: Start a new session when a resume is refused
**Description:** As a bot owner, I want a conversation to keep working when its provider forgot its session, so that one lost session does not end the conversation.

**Priority:** P0
**Dependencies:** None

**References:** `crates/crowbotd/src/conversation.rs` (`launch`, `store_session`), `crates/crowbotd/src/handoff.rs`, `crates/crowbotd/src/store/sessions.rs`.

**Acceptance Criteria:**
- [ ] Given a stored session the agent refuses to resume, when a message is sent, then the journal records the refused `session/resume` followed by one `session/new`
- [ ] Given that new session, when its first prompt is sent, then the prompt carries the handoff built from the conversation's stored events
- [ ] Given that new session, when its first message went to it, then `provider_sessions` holds the new id
- [ ] Given a `session/new` that fails after a refused resume, when the turn ends, then it ends as `TurnFailed` with the new session's error and the journal records no third attempt
- [ ] Given a resume during which the agent's process ends, when it ends, then no new session is started and the turn fails as today

---

### EP-004: Codex runs natively in one host

ChatGPT bots run on one `codex app-server` per generation, spoken to natively, with the same approvals, tools, and isolation as today.

**Definition of Done:** the tests of `crates/crowbotd/tests/daemon/codex_native.rs` pass against `examples/fake_codex_server.rs`, and a ChatGPT bot (real provider) answers a message, asks before an edit, and calls a daemon tool.

#### US-008: A fake Codex server for the tests
**Description:** As a developer, I want a fake `codex app-server` the daemon tests can drive, so that the native host is tested without a subscription.

**Priority:** P0
**Dependencies:** Blocked by US-001

**References:** `crates/crowbotd/examples/fake_acp_agent.rs` (scripted behaviors, the journal), `crates/crowbotd/src/main.rs` (arguments).

**Acceptance Criteria:**
- [ ] Given a debug daemon started with `--codex-server <command>`, when a ChatGPT bot opens a session, then the daemon starts that command and the journal records `initialize`
- [ ] Given a release daemon, when it is started with `--codex-server`, then it exits with a usage error naming the flag
- [ ] Given `--agent` and no `--codex-server`, when a ChatGPT bot opens a session, then the daemon speaks ACP to the `--agent` command as today
- [ ] Given the fake server, when it receives any request, then it appends the method, its parameters, and its process id to the journal
- [ ] Given a prompt text the fake server knows (a reply, a command, an edit, a dynamic tool call, a failure), when a turn sends it, then it emits the items and the server requests for it
- [ ] Given a request the fake server does not know, when it arrives, then it answers with a JSON-RPC "method not found" error

#### US-009: A Codex host opens threads with the bot's settings
**Description:** As a bot owner, I want a ChatGPT conversation to open a thread in the running Codex with my bot's model and level from the start, so that its first request is not cold.

**Priority:** P0
**Dependencies:** Blocked by US-008, US-004

**References:** `crates/crowbotd/src/provider/codex.rs` (`profile`, `config`, `check_sandbox`, `REMOVED`).

**Acceptance Criteria:**
- [ ] Given a host's start, when it initializes, then the journal records `initialize` with `experimentalApi: true` followed by `account/read`
- [ ] Given a ChatGPT bot, when its session opens, then the journal records `thread/start` with the bot's model, `cwd`, and `developerInstructions` holding the system prompt
- [ ] Given that `thread/start`, when it is sent, then it carries `sandbox` `read-only`, `approvalPolicy` `on-request`, and `approvalsReviewer` `user`
- [ ] Given a `thread/start` answer that echoes another approval policy or sandbox, when it arrives, then the turn fails with a message naming the provider and the values
- [ ] Given `thread/settings/updated` reporting another approval policy or sandbox during a turn, when it arrives, then the turn stops and the journal records `thread/unsubscribe`
- [ ] Given a turn, when it starts, then `turn/start` carries the bot's reasoning level as `effort` and the same approval values
- [ ] Given two ChatGPT bots, when each opens a session, then the journal records one process and two `thread/start`
- [ ] Given the host's home, when the host starts, then its `config.toml` and the removed entries are those `codex.rs` writes today
- [ ] Given two sessions on one host on Linux, when they open, then the sandbox check has run once
- [ ] Given a bot whose folder holds a `SKILL.md`, when its thread starts, then that skill is turned off as A1's answer requires: in the thread's `config` when US-001 found it honored, else by a new generation
- [ ] Given `account/read` reporting no account, when a session opens, then the turn fails with the sign-in-required cause the client already shows
- [ ] Given a model the account does not offer, when `thread/start` refuses it, then the conversation records `ModelUnavailable` and the session runs on Codex's default, as today

#### US-010: Codex items become the daemon's events
**Description:** As a bot owner, I want a ChatGPT turn recorded as today, so that the transcript, the guards, and the reviews read the same events.

**Priority:** P0
**Dependencies:** Blocked by US-009

**References:** `crates/crowbotd/src/provider/acp.rs` (`AgentEvent`, `printed_output`), `crates/crowbotd/src/guard.rs`.

**Acceptance Criteria:**
- [ ] Given `item/agentMessage/delta` notifications, when a turn runs, then the conversation records the agent's message as one message event with the deltas joined
- [ ] Given a command execution item, when it completes, then the conversation records a tool call of kind execute with its command as input and its aggregated output as output
- [ ] Given a file change item, when it completes, then the conversation records a tool call of kind edit with each path it names
- [ ] Given `thread/tokenUsage/updated`, when a turn ends, then the turn's tokens are stored in `turn_usage`
- [ ] Given `thread/tokenUsage/updated`, when it reports a context size, then a client attached to the conversation receives that size as it does today from ACP
- [ ] Given a stop of the turn, when a person asks it, then the journal records `turn/interrupt` and the turn ends as cancelled
- [ ] Given `turn/completed` with a failed status, when it arrives, then the turn ends as `TurnFailed` with Codex's message
- [ ] Given the same command item repeated five times with the same output, when the turn runs, then the turn stops with `NoProgress`, as with ACP

#### US-011: Codex approvals reach the daemon's approval path
**Description:** As a bot owner, I want every Codex request to act to be decided by my floors, rules, and level, so that the native host allows nothing the ACP path refused.

**Priority:** P0
**Dependencies:** Blocked by US-010

**References:** `crates/crowbotd/src/approval.rs` (`answer`), `crates/crowbotd/src/conversation.rs` (approval handling).

**Acceptance Criteria:**
- [ ] Given `item/commandExecution/requestApproval` for `rm -rf /home`, when it arrives on Full access, then the daemon answers `decline` and records the `Floor` reason
- [ ] Given a request for a command a person allows, when the person allows it, then the daemon answers `accept` after the answer is stored
- [ ] Given `item/fileChange/requestApproval` for `~/.ssh/id_ed25519`, when it arrives on any level, then the daemon answers `decline`
- [ ] Given `item/permissions/requestApproval` that a person allows, when the answer is sent, then it grants the requested permissions with scope `turn`
- [ ] Given `item/permissions/requestApproval` that is declined, when the answer is sent, then it grants `{}` with scope `turn`
- [ ] Given any approval request, when the daemon answers it, then the answer is never `acceptForSession`, never scope `session`, and never an exec policy amendment
- [ ] Given a request waiting when the turn is stopped, when the stop is asked, then the journal records `turn/interrupt`
- [ ] Given that stop, when the waiting request is answered, then its answer is `cancel` and the journal records it after `turn/interrupt`
- [ ] Given `item/tool/requestUserInput`, when it arrives, then the daemon answers `cancel` and the conversation records `ApprovalResolved` with the reason `NoAllowOnce`
- [ ] Given `mcpServer/elicitation/request`, when it arrives, then the daemon answers `decline` and the conversation records `ApprovalResolved` with the reason `NoAllowOnce`
- [ ] Given `account/chatgptAuthTokens/refresh` or `attestation/generate`, when it arrives, then the daemon answers with a JSON-RPC error and sends no token
- [ ] Given a legacy `execCommandApproval` or `applyPatchApproval`, when it arrives, then the daemon answers `denied`

#### US-012: The daemon's tools reach Codex as dynamic tools
**Description:** As a bot owner, I want a ChatGPT bot to call memory, skills, and the other daemon tools without a bridge process, so that each thread costs no extra process.

**Priority:** P0
**Dependencies:** Blocked by US-011

**References:** `crates/crowbotd/src/tools.rs` (`Registry`, `TurnPermit`, effects), `crates/crowbotd/src/mcp.rs` (what the bridge serves today).

**Acceptance Criteria:**
- [ ] Given a session of kind `Conversation`, when its thread starts, then `dynamicTools` lists the tools that session kind lists today, each with the JSON schema of its input
- [ ] Given a session of kind `Review`, when its thread starts, then `dynamicTools` lists no `External` tool
- [ ] Given `item/tool/call` for `memory`, when a turn runs, then the daemon runs the tool for the session's bot and conversation and answers with its output as `inputText`
- [ ] Given `item/tool/call` for an `External` tool, when it arrives, then an approval request is raised and the tool runs only once allowed
- [ ] Given `item/tool/call` after a stop is asked, when it arrives, then the daemon answers with an error and runs nothing
- [ ] Given `item/tool/call` with a `threadId` the host does not map to a session, when it arrives, then the daemon answers with an error and runs nothing
- [ ] Given a tool output over `TOOL_OUTPUT_BYTES`, when it is answered, then it comes as a preview with a cursor for `read_output`
- [ ] Given a ChatGPT session on the native host, when it starts, then no MCP bridge process starts for it

#### US-013: Codex sign-in, models, and resume
**Description:** As a bot owner, I want to sign in to ChatGPT, pick a model, and resume a conversation as today, so that the native host loses nothing the adapter gave.

**Priority:** P0
**Dependencies:** Blocked by US-009, US-007

**References:** `docs/provider-sign-in.md`, `crates/crowbotd/src/daemon/providers.rs` (sign-ins, models, levels).

**Acceptance Criteria:**
- [ ] Given a sign-in from a client, when it starts, then the daemon calls `account/login/start` with type `chatgpt` and passes the returned address to the window that started it
- [ ] Given `account/login/completed` with success, when it arrives, then the provider's state becomes ready on every client
- [ ] Given a sign-in cancelled from the client, when it is cancelled, then the daemon calls `account/login/cancel`
- [ ] Given `account/updated` reporting no account while a host runs, when it arrives, then the provider's state becomes not signed in on every client
- [ ] Given a ready provider, when a client lists models, then the models and levels come from `model/list`
- [ ] Given a stored thread, when the conversation's next message is sent, then the journal records `thread/resume` with that id and no `thread/start`
- [ ] Given `thread/resume` answered "thread not found" or "no rollout found", when it fails, then the journal records one `thread/start` for the conversation
- [ ] Given a conversation whose session closes, when it closes, then the journal records `thread/unsubscribe` for its thread

#### US-014: The Codex runtime is Codex alone
**Description:** As a bot owner, I want the ChatGPT runtime to download only Codex, so that the first use downloads less and nothing runs Bun.

**Priority:** P1
**Dependencies:** Blocked by US-013

**References:** `crates/crowbotd/src/runtime/pins.rs` (`codex`), `crates/crowbotd/src/runtime.rs`.

**Acceptance Criteria:**
- [ ] Given no Codex runtime and the daemon's own pins, when a ChatGPT session needs the runtime, then the daemon downloads only the pinned Codex 0.166.0 file, checked against its SHA-256 (probe: an ignored test that installs into a scratch data folder and sends no prompt)
- [ ] Given that install, when its folder is listed, then it holds no Bun and no `codex-acp` file
- [ ] Given a test runtime manifest of that shape, when a ChatGPT session needs the runtime, then the daemon installs it and the host starts its `codex` program with `app-server`
- [ ] Given a runtime folder of the old `codex-acp` version, when the daemon starts, then it leaves the folder in place and does not run it
- [ ] Given a user-set ChatGPT executable that does not answer `app-server --help`, when a host starts, then the turn fails with a message naming the expected program

---

### EP-005: The first message is as fast as a later one

The latency goal is measured on each provider, and the guidance describes the new architecture.

**Definition of Done:** `docs/harness-providers.md` records US-017's interleaved measurement for each signed-in provider with the ratio and its 95% interval, the upper bound is at most 1.10 for each of the three, and AGENTS.md no longer holds a rule this PRD superseded. When a provider's bound is above 1.10, or its interval decides nothing (A3), US-017 stays `IN_REVIEW` with the figures and the decision goes back to the product owner (Risks).

#### US-015: The start log names the host
**Description:** As a developer, I want each start log line to say whether its host was reused, so that a measurement can tell the two starts apart.

**Priority:** P1
**Dependencies:** Blocked by US-005, US-009

**References:** `crates/crowbotd/src/provider/start_clock.rs`.

**Acceptance Criteria:**
- [ ] Given a session on a reused host, when its first event comes, then its line holds "host reused"
- [ ] Given that line, when it is read, then it holds no runtime check, spawn, or `initialize` phase
- [ ] Given a session that started its host, when its first event comes, then its line holds "host started" and the host's phases once
- [ ] Given a host whose start fails, when it fails, then the line names the host phase and the time spent there

#### US-016: Apps and plugins follow the product owner's decision
**Description:** As the product owner, I want Codex's `apps` and `plugins` features set for bots by one decision, so that a bot does not reach my ChatGPT connectors unless I chose it.

**Priority:** P1
**Dependencies:** Blocked by US-002, US-009

**References:** Open Question 1; `crates/crowbotd/src/provider/codex.rs`.

**Acceptance Criteria:**
- [ ] Given the decision (off unless the product owner decides otherwise), when a host starts, then the journal records the host's arguments turning off the features US-002 named
- [ ] Given a host started that way on the pinned Codex (probe), when a thread starts, then Codex's log records no start of the `codex_apps` or `plugin-runtime` server
- [ ] Given a feature name the pinned Codex refuses (probe), when the host starts with it, then the start fails with Codex's error

#### US-017: Measure the first message against a live one
**Description:** As the product owner, I want an interleaved measurement with an interval, so that the latency goal is decided by data a 10% difference cannot hide in.

**Priority:** P0
**Dependencies:** Blocked by US-006, US-014, US-015

**References:** `crates/crowbotd/tests/daemon/session_start.rs` (`real_session_start_phases`).

**Acceptance Criteria:**
- [ ] Given `cargo test --locked`, when it runs, then the measurement test is ignored
- [ ] Given the measurement (real provider), when it runs, then it alternates 20 pairs: a new conversation opened 15 seconds before its message "Who is Zoé?", and a message to the live session of the same bot
- [ ] Given the pairs, when they end, then the test prints both medians and the 95% bootstrap interval of their ratio
- [ ] Given an interval wider than 0.20, when the 20 pairs end, then the test runs 20 more, up to 60 in all (A3)
- [ ] Given a pair in which either message fails, when it ends, then it is printed as failed and left out of the ratio
- [ ] Given more than 2 failed pairs in a run, when it ends, then the test fails
- [ ] Given runs on ChatGPT, Grok, and Claude (real provider), when a person records them, then `docs/harness-providers.md` holds each provider's medians, ratio, and interval with the date
- [ ] Given ChatGPT's run (real provider), when it is recorded, then the upper bound of the ratio's interval is at most 1.10
- [ ] Given Grok's and Claude's runs (real provider), when they are recorded, then the upper bound of each ratio's interval is at most 1.10

#### US-018: The guidance describes hosts
**Description:** As a developer or an agent, I want AGENTS.md and the parity PRD to describe the new provider layer, so that nobody rebuilds what this PRD replaced.

**Priority:** P1
**Dependencies:** Blocked by US-017

**References:** "Superseded Guidance"; `AGENTS.md`; `tasks/prd-crow-bot-hermes-parity.md`.

**Acceptance Criteria:**
- [ ] Given AGENTS.md, when it is read, then each rule "Superseded Guidance" names reads as that section says
- [ ] Given AGENTS.md's "Providers", when it is read, then it says one host per provider holds every session, Codex natively over `codex app-server`, Claude and Grok over ACP
- [ ] Given the parity PRD, when it is read, then its changelog names this PRD, PD8 and its Non-Goal on sharing point to it, and EP-011's last criterion names US-017
- [ ] Given AGENTS.md, when it is searched, then no sentence says one agent process runs per session or that Codex runs in a session mode
- [ ] Given AGENTS.md, when it is searched, then no sentence names `codex-acp` as the program the daemon starts
- [ ] Given US-017 still `IN_REVIEW` because a target was missed, when the guidance is written, then AGENTS.md's open decisions name the missed provider and its ratio instead of calling the latency solved

## Edge Cases & Error States

| Scenario | Trigger | Expected behavior | Checked by |
|----------|---------|-------------------|------------|
| Host ends mid-turn | crash, out of memory, a kill | every turn on it fails; the next message starts a host and resumes | US-005 |
| Generation changes mid-turn | a new bot folder, a new executable | the running turn ends on the old host; new sessions use the new one | US-004 |
| Resume refused | provider lost the session | one new session with the handoff | US-007, US-013 |
| Signed out while a host runs | sign-out elsewhere, expired account | the provider shows as not signed in | US-013 |
| A request for an unknown session or thread | race with a close | no event, or an error answer; nothing runs | US-003, US-012 |
| Codex leaves the values that ask first | a Codex change, a bug | the turn stops and the thread is unsubscribed | US-009 |

## Risks & Mitigations

| Risk | Probability | Impact | Mitigation |
|------|-------------|--------|------------|
| `codex app-server` and dynamic tools are experimental and change between versions | High at a pin bump | High | the pin is fixed; US-001 and US-002 rerun at each bump; the fake server pins the contract the daemon expects |
| One host's crash ends every turn of a provider | Medium | Medium | US-005 fails only the held turns and resumes on the next message; Claude's sessions run in separate CLIs |
| A request of one session is answered on another | Low | High | US-003 and US-012 route by session and thread id and refuse unknown ids |
| A1 false makes every new bot folder a Codex generation | Medium | Low | generations drain without killing turns (US-004) |
| The target is still missed because the residual is ChatGPT's own first-turn work | Medium | Medium | US-002 measures it; US-016 removes the part apps and plugins cause; when US-017's bound stays above 1.10, US-017 stays `IN_REVIEW` with the figures and the next lever is the product owner's |

## Files NOT to Modify

- `crates/crowbot-desktop/**`: no client change (Non-Goals).
- `crates/crowbot-protocol/src/**`: no message, event, or field is added; `PROTOCOL_VERSION` stays.
- `crates/crowbotd/src/approval/floors.rs`, `crates/crowbotd/src/approval/fixture.json`, `crates/crowbotd/src/approval/command.rs`: the native host feeds the same approval path; the floors do not change.
- The existing schema texts in `crates/crowbotd/src/store.rs`: `provider_sessions` already stores a thread id per conversation and provider.
- The session modes of the Claude and Grok profiles: no mode is widened.
- `crates/crowbotd/LICENSE.md`, `crates/crowbotd/NOTICE`, `crates/crowbot-protocol/LICENSE`: the license texts.
- `tasks/prd-crow-bot-harness.md`, `tasks/prd-crow-bot-desktop-core.md`, `tasks/prd-crow-bot-linux-port.md`, and their status files: they are certified.

## Open Questions

1. **Codex apps and plugins for bots.** They expose the user's ChatGPT connectors to every bot, which AGENTS.md's rule "a bot must not inherit what its owner allowed for personal use" forbids, and they are the likely source of the first-turn wait (A5, US-002). Recommendation: off. US-016 implements off until the product owner decides otherwise.
2. **Idle live sessions.** Claude keeps one CLI per live session; whether live sessions should close after a time with no turn, as OpenBot unsubscribes threads after 5 minutes, waits for memory figures this PRD does not measure.
3. **A host per account.** If a second sign-in per provider is ever wanted, the host key becomes the account; out of scope here.
[/PRD]
