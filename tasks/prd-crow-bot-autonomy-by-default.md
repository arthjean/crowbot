[PRD]
# PRD: Crow Bot autonomy by default

## Changelog

| Version | Date | Author | Summary |
|---------|------|--------|---------|
| 1.0 | 2026-12-05 | Arthur Jean | Initial draft, from the Direction section of AGENTS.md (decided 2026-12-04) |
| 1.1 | 2026-12-05 | Arthur Jean | EP-001 implemented. Departures: `schedule` and `delegate` keep turning their switch on, and their requests keep the line that says so (without the daily limit), until US-006 and US-007 (TD4); `RoutinePause::NoDailyLimit` documented as no longer emitted; daemon tests that must not see a daemon-started turn call `Client::quiet` (every switch off but retries) besides naming Ask first; `PROTOCOL_VERSION` not bumped, since no type's shape changed |
| 1.2 | 2026-12-05 | Arthur Jean | EP-001 reviewed and certified DONE. Fixed: the floors test of `tests/daemon/approvals.rs` had lost its `#[cfg(unix)]` to the new US-001 test, which would have run it on Windows |
| 1.3 | 2026-12-05 | Arthur Jean | EP-002 implemented. `Mutation::for_level` raises the request of `schedule` and `delegate` with `person: false`; `Store::change_routine` lost its `switch_on` argument and `create_delegation` turns no switch on. Departures: the guard script line of a `schedule` request leaves out "(TD5)", a PRD reference; the client's notices of `RoutineChanged` (created, changed) and `DelegationStarted` no longer say "You allowed", since the level may have allowed them ("The routine X was created.", "This conversation delegated to X"); on Full access a routine whose stored hash moved while the script was read (a concurrent `schedule` change) ends its run `NotStarted` instead of recording over it (`Store::record_script_hash` writes only over the hash it read); `PROTOCOL_VERSION` is 22 |
| 1.4 | 2026-12-05 | Arthur Jean | EP-002 reviewed and certified DONE. Fixed: the pause text of a changed guard script said "since you approved it" (client) and "since a person approved it" (daemon), though a Full access bot's script may never have been approved by a person; both now say "since it was recorded"; `Daemon::delegation_started` no longer sends both bots' settings, which no delegation changes any more; doc comments that still said a person allowed every routine or delegation updated |
| 1.5 | 2026-12-05 | Arthur Jean | EP-003 implemented. The refusal of TD6 lives in the store (`Store::change_memory_as_review`), checked in the transaction of the change, so a person's entry cannot change between the check and the write; an accepted proposal stored before keeps `change_memory`, so one that names a person's entry still applies when a person accepts it. `Store::propose_memory` is kept for the unit tests only (`#[cfg(test)]`), standing for a proposal stored before. Departure: the review's instruction (`review.rs`) said that a correction waits for the person; it now tells the review to correct or retire only a wrong entry and never a person's entry. No protocol type changed, so `PROTOCOL_VERSION` stays 22 |
| 1.6 | 2026-12-05 | Arthur Jean | EP-003 reviewed and certified DONE, with no correction. Left as it is: `ReviewChanges.proposals` and `Command::RecordProposals` still carry the `MemoryChangeProposed` events of a review's conversation to the conversation it reviewed, which no review makes any more; a remnant with no effect |
| 1.7 | 2026-12-05 | Arthur Jean | EP-004 implemented. US-010 confirmed A1 to A4 on Codex 0.166.0 (`codex_contract::codex_full_access_pair`, a scratch Codex home with no sign-in, `docs/harness-providers.md` "Codex under the Full access pair"). The level reaches the thread through `SessionConfig.level` (thread start and resume) and each `SessionCommand::Prompt` (its turn), read from the bot's record when the prompt leaves; every reported value is read against the level the thread last sent. Departures: under `untrusted` a command request lists `accept`, an amendment, and `cancel`, never `decline`, and `cancel` ends the whole turn, so the daemon now answers a refusal `decline` whatever the list holds (measured applied, the turn goes on), on both levels; the fake Codex server applies the values of a `turn/start` and reports them in `thread/settings/updated`, lists those decisions under `untrusted`, and gains `later <ms> <command>`; the person's check on a signed-in Codex passed on 2026-12-05, driven over the protocol on a scratch daemon that shared the signed-in data folder's providers and runtimes, since the client takes no typed input from agent-desktop |
| 1.8 | 2026-12-05 | Arthur Jean | EP-004 reviewed and certified DONE, with no correction. `codex_full_access_pair` was run again on the pinned Codex 0.166.0 and confirmed A1 to A4. Left open: on Full access an interactive shell started with `exec_command` and fed with `write_stdin` runs text the floors never read, the class of the `python3 -c` risk this PRD accepts; not measured on 0.166.0 |
| 1.9 | 2026-12-05 | Arthur Jean | EP-005 implemented. `approval::answer` reads no allow rule and `rule_command` always sends `allowable: false`; `Daemon::add_approval_rule` refuses an allow draft with TD8's text before any other check; the store keeps reading allow rows and marks them `retired`. Daemon tests that need a stored allow rule write the row in SQLite, as a daemon from before EP-005 did. The client's rules page lists active rules under "Rules of this bot", retired ones under "Allow rules, no longer applied" (shown only when one exists, between the bot's rules and Add a rule), and offers Always refuse only; a waiting request offers Always refuse only. `docs/harness-providers.md` (A9, A10, the Codex notes) and `DESIGN.md` (Approval rules page, waiting approval) updated. `PROTOCOL_VERSION` is 23 |
| 1.10 | 2026-12-05 | Arthur Jean | EP-005 reviewed and certified DONE, with no correction to the code. Added: `a_new_allow_rule_is_refused_and_nothing_is_stored` now also sends an allow draft whose program holds a space, which gets the retirement's text, proving that the refusal comes before the draft's other checks. Every epic is DONE, so the PRD is DONE |

## Problem Statement

A Crow Bot owner hands a bot a task and expects it to finish alone. The code asks a person far more often than that stance allows, and in places it cannot ask at all:

- **A new bot asks before every gated step.** `PermissionLevel` defaults to `AskFirst` (`crates/crowbot-protocol/src/bot.rs:26-28`); the client sends no level when it creates a bot (`crates/crowbot-desktop/src/workspace/creation.rs:451-458`, `..BotDraft::default()`), so the daemon applies that default (`crates/crowbotd/src/daemon.rs:549`). On Ask first every gated request waits for a person with no timer (`crates/crowbotd/src/approval.rs:84`).
- **The daemon starts nothing on its own until a person sets a limit.** Every switch but `retry` starts off (`crates/crowbot-protocol/src/harness.rs:36-47`), and five checks refuse work when the daily turn limit is empty: `SetHarnessSettings` (`crates/crowbotd/src/daemon/harness.rs:57-61`), `CreateRoutine` (`crates/crowbotd/src/daemon/routines.rs:347-351`), a routine's resume (`:408-412`), `SetGoal` and `ResumeGoal` (`crates/crowbotd/src/conversation.rs:3330-3333`), and the `delegate` tool (`crates/crowbotd/src/delegation.rs:350-355`); the `schedule` tool stores the routine paused instead (`crates/crowbotd/src/routines.rs:808-810`). Yet `Daemon::admit` already treats an empty limit as no limit (`crates/crowbotd/src/daemon/harness.rs:120-152`, `is_some_and`): the requirement is a permission, not a cost guard.
- **A bot cannot plan its own work.** `schedule` and `delegate` wait for a person on every level, Full access included (`Mutation::for_person`, `crates/crowbotd/src/tools.rs:197-203`; `crates/crowbotd/src/routines.rs:782`, `crates/crowbotd/src/delegation.rs:482`; `approval.rs:76-78` returns `Wait` for `person`).
- **A bot cannot keep its memory true without a person.** A review's batch that corrects or retires an entry becomes a proposal that waits on the memory page (`crates/crowbotd/src/memory.rs:348-374`).
- **A ChatGPT bot on Full access still runs read-only with no network.** Every Codex thread runs with `on-request`, reviewer `user`, and the read-only sandbox with no network (`crates/crowbotd/src/provider/codex/app_server/thread.rs:32-45`), whatever the bot's level.
- **Allow rules never apply.** An allow rule needs the request to name a folder inside the bot's folder (`approval.rs:233-249`), and every provider profile names none (`CommandFolder::Unnamed`: `provider/claude.rs:17`, `provider/codex.rs:105`, `:129`, `provider/grok.rs:127`; native Codex sets `folder: None`, `provider/codex/app_server/thread.rs:470`). Only a debug `--agent` names one (`provider/acp.rs:104`).

**Why now:** On 2026-12-04 Arthur decided that the first specification asked for too many approvals and protections for a tool whose bots act alone (AGENTS.md, "Product" and "Direction"). OpenBot and Hermes Agent, the two references the product follows, give agents full access by default and ask only for what is dangerous (Research Findings). PRD 2, which lets a bot reach its owner away from the client and act on the owner's accounts, is useless while a bot asks before each step, so this PRD comes first.

## Overview

This PRD removes friction and adds no capability. What stays is AGENTS.md's list: the floors, which refuse what would destroy the computer, the daemon, or the owner's credentials on every level; the isolation of a bot from its owner's personal settings; checkpoints; the database as the source of truth.

1. **Full access is the level of a new bot** (EP-001). `PermissionLevel`'s default becomes `FullAccess`. Ask first stays one click away in the bot panel. Existing bots keep their stored level (TD2).
2. **Every switch starts on and the daily limits are optional** (EP-001). A missing limit means no limit everywhere, as `Daemon::admit` already reads it. Bots whose switches the old rule forced off get them on through a schema step (TD3).
3. **The bot schedules and delegates on its own** (EP-002). `schedule` and `delegate` raise an ordinary request answered by the floors, the rules, and the level: allowed at once on Full access, waiting for a person on Ask first. A tool no longer turns a switch on; a switch the owner turned off refuses the tool (TD4). A guard script whose content changed is recorded again on Full access instead of pausing its routine (TD5).
4. **A review keeps memory true on its own** (EP-003). A review applies its corrections and retirements, except on an entry a person wrote, which it cannot touch (TD6).
5. **Codex reaches what the daemon allowed** (EP-004). On Full access a Codex thread runs with no sandbox and the approval policy `untrusted`, under which Codex asks before every command and every file change; the daemon allows each one at once after the floors, as it does for Claude. Ask first keeps today's values. A validation story measures the pair on the pinned Codex before the change (TD7).
6. **Allow rules are retired; refuse rules stay** (EP-005). Full access plus refuse rules expresses "allow everything but this" on every provider; allow rules worked on no provider (TD8).

## Research Findings

- **OpenBot** (`/home/arthur/dev/openbot`, read for ideas only; noncommercial license, nothing copied): auto-approve is on by default (`packages/contracts/src/ipc-approvals.ts:79`, `defaultAutoApprove: true`); an agent asks its owner only through a dedicated question tool. Further cases (routines that run on their own, Codex with full access) were verified in its code during the comparison of 2026-12-04, published as the artifact "OpenBot face à Crow Bot".
- **Hermes Agent** (`/home/arthur/dev/hermes-agent`): "hardline" catastrophic commands are refused whatever the session's approval setting (`approval/gate.py:1333-1342`); other commands ask only when its detector flags them dangerous (`detect_dangerous_command`, imported at `approval/gate.py:33`).
- **Codex approval semantics** (source at `/home/arthur/dev/codex`, HEAD `ad2073c094` of 2026-12-04; the local clone holds no `rust-v0.166.0` tag, so these lines are near the pinned version, not at it):
  - Under `untrusted`, a command no exec-policy rule matches always asks (`codex-rs/core/src/exec_policy.rs:913-917`), whatever the sandbox; even `git status` asks unless a rule allows it (`codex-rs/core/src/exec_policy_tests.rs:1028-1065`).
  - Under `untrusted`, every patch asks (`codex-rs/core/src/safety.rs:85-87`).
  - Under `on-request` with an unrestricted file system, a command not flagged dangerous runs with no request (`exec_policy.rs:918-925`); with a restricted one, it runs in the sandbox with no request unless it asks to leave it (`:926-935`).
  - The handler of dynamic tools holds no approval logic (`codex-rs/core/src/tools/handlers/dynamic.rs`, no reference to an approval policy).
- **Codex 0.166.0's own schema** (`codex app-server generate-json-schema` from the pinned binary, 2026-12-05): `AskForApproval` is `untrusted`, `on-request`, `never`, or a `granular` object; `SandboxMode` is `read-only`, `workspace-write`, `danger-full-access`; `SandboxPolicy` adds `externalSandbox`; `CommandExecutionRequestApprovalParams` carries an optional `cwd`.
- **The old rule forced switches off.** `SetHarnessSettings` refused any switch but `retry` without a daily limit (`daemon/harness.rs:57-61`), and the tools that turn a switch on did so only with a limit (`routines.rs:811-824`, `store/delegations.rs:144-156` behind the limit check of `delegation.rs:350-355`). A bot with no daily limit therefore holds every switch off but `retry`, whatever its owner wanted.
- **Pause causes.** `RoutinePause::NoDailyLimit` exists (`crates/crowbot-protocol/src/routine.rs:209-210`) but no daemon code emits it; only the client renders it (`crates/crowbot-desktop/src/workspace/rows.rs:430`). A routine `schedule` stored paused for want of a limit carries no marker.
- **Schema.** `SCHEMA_VERSION` is 22 (`crates/crowbotd/src/store.rs:43`); steps that rewrite rows in Rust exist (V8 calls `assign_mascots` at `store.rs:802`, defined at `store/bots.rs:641`). `PROTOCOL_VERSION` is 21 (`crates/crowbot-protocol/src/message.rs:16`) and was bumped by each feature that changed protocol types (for example commit `aeed296`, which added memory proposals).

Web research was not run: every finding comes from the source trees and pinned binaries on this computer.

## Technical Decisions

**TD1. Requests stay; only who answers them changes.** Options: drop the requests of `schedule` and `delegate` and apply them like `memory` (no request at all); keep a request answered by the level. Applying like `memory` would skip Ask first too (`mcp.rs:403` applies a mutation with no review directly), which removes the owner's choice. A request with `person: false` (`mcp.rs:368-383` already does it for `External` tools) is answered by the level: at once on Full access, by a person on Ask first. Same reasoning for Codex: every command keeps reaching the daemon (TD7).

**TD2. Existing bots keep their stored level.** Options: move every bot to Full access; keep the stored level. The database does not record whether a person chose Ask first, and the level decides what runs without a person, so a step that widens it would grant access no one granted for that bot. Moving a bot is one click in the bot panel. New bots get Full access.

**TD3. A schema step turns on the switches the old rule forced off.** V23 turns every switch on in each `harness_settings` row whose `daily_turn_limit` is empty (Research Findings, "The old rule forced switches off"), and leaves rows with a limit as stored, since their owner could have turned a switch off on purpose. A bot with no row reads the new default (all on). A row whose JSON does not parse is left as it is, so the step cannot fail on it; `Daemon::admit` refuses such settings as today (`daemon/harness.rs:120-152`).

**TD4. No daemon tool turns a switch on.** Today `schedule` and `delegate` turn the Routine and Delegation switches on (`routines.rs:811-824`, `store/delegations.rs:152-153`). Without a person in the loop that would break AGENTS.md's rule "No daemon tool changes a switch or a limit". Switches now start on, so a switch that is off was turned off by the owner: every `schedule` action that writes (create, and change, including a change that only pauses) and `delegate` fail before any request when the switch they need is off; `schedule`'s `list` still answers. The failure texts are, word for word: "Routines are off for this bot: its owner turned the Routine switch off. Tell the user, who can turn it on in the bot's Autonomy page." and "Delegation is off for {bot}: its owner turned the Delegation switch off. Tell the user, who can turn it on in that bot's Autonomy page." ({bot} is the bot whose switch is off, the caller checked first). A person's own actions (`CreateRoutine`, a routine's resume, `SetGoal`) keep turning their switch on, as a person's choice.

The tools' descriptions drop the sentence that the user must allow the call and say instead: "On Full access it applies at once; on Ask first it waits until a person allows it." Their results drop "The user allowed" and begin with "Done:".

**TD5. A changed guard script is answered by the level.** Today a script whose SHA-256 changed is not run and its routine pauses (`daemon/routines.rs:203-225`). With `schedule` answered by the level, a Full access bot can already record a new hash with `change`, so the pause adds friction and no protection on that level. On Full access the run records the new hash with a new event and runs the script; on Ask first it pauses as today. The event is `Event::RoutineScriptRecorded { routine_id: i64, previous_hash: String, hash: String }`, each hash the lowercase hexadecimal SHA-256 the routine stores, added as a new variant (stored events keep reading) and with `PROTOCOL_VERSION` bumped once by US-008. The hash is still taken of the file alone (AGENTS.md).

**TD6. A review cannot touch a person's entry.** Options: keep proposals for a person's entries only; refuse such an operation. A review runs with no person present (`review.rs`); a proposal waits on a page nobody is told to open until PRD 2 exists. An operation of a review batch that corrects or retires an entry whose author is `MemoryAuthor::User` refuses the whole batch (batches apply all or none, `store/memory.rs:241-279`), with the error "Entry {id} was written by a person, so a review cannot correct or retire it. Nothing changed; send the batch again without it, or add an entry that notes the disagreement.", so the review can send the batch without it. The tool result of an applied review batch is the one a conversation's batch gets today; the sentence "Nothing changed yet: this batch corrects or retires an entry, so it waits for the person" (`memory.rs:366`) is no longer sent. A conversation's own `memory` calls keep today's rule (a person is present to ask for a change). Pending proposals stored before stay listed and resolvable (TD9).

**TD7. Codex on Full access: no sandbox, approval policy `untrusted`.** Options, read in Codex's source (Research Findings):
- `workspace-write` with network and `on-request`: writes inside the bot's folder and network calls run with no request (`exec_policy.rs:926-935`), so the floors never read them, and a bot whose folder is the home folder writes `.ssh` unread.
- `danger-full-access` with `on-request`: every command not flagged dangerous runs with no request (`exec_policy.rs:918-925`); the floors read nothing.
- `externalSandbox`: read as unrestricted by `on-request` (same lines).
- `danger-full-access` with `untrusted`: every command and every patch asks (`exec_policy.rs:913-917`, `safety.rs:85-87`), the daemon's floors read each one, and Full access allows it at once. This is how Claude already runs (mode `default`, every gated tool call reaches the daemon).
Chosen: the last, with reviewer `user`, sent in `thread/start`, `thread/resume`, and each `turn/start` from the bot's level at that moment. Ask first keeps `on-request`, reviewer `user`, read-only, no network (on Ask first, `untrusted` would make every `ls` wait for a person).

The values of each level, as the daemon sends them and as it accepts them back:

| Level | `approvalPolicy` | `approvalsReviewer` | `sandbox` (`thread/start`, `thread/resume`) | `sandboxPolicy` (`turn/start`) | A reported sandbox matches when |
|---|---|---|---|---|---|
| Full access | `untrusted` | `user` | `danger-full-access` | `{ "type": "dangerFullAccess" }` | it is the string `danger-full-access` or an object whose `type` is `dangerFullAccess` |
| Ask first | `on-request` | `user` | `read-only` | `{ "type": "readOnly", "networkAccess": false }` | as today (`read_only`, `thread.rs:48-58`): `read-only`, or `readOnly` with no network |

Each thread remembers the level of the values it last sent (in `thread/start`, `thread/resume`, or `turn/start`); the answer to `thread/start` or `thread/resume` and every `thread/settings/updated` are compared with those, so a level change between turns never fails a turn. A mismatch keeps today's handling and its text names the expected values: "{provider} runs with {reported} instead of the approval policy `{policy}`, the reviewer `user`, and the {sandbox} sandbox, so Crow Bot would not receive its approval requests." followed by today's "No tool was run." or "The turn was stopped.", where {sandbox} is "full-access" or "read-only". The source read is near 0.166.0, not at it, and model behavior is not in the source: US-010 measures the pair on the pinned binary with a mock model before US-011 builds on it.

**TD8. Allow rules are retired, refuse rules stay.** Options: anchor allow rules on the bot's folder; read Codex's optional `cwd`; retire them. Anchoring is unsound for Claude, which keeps its own folder between commands (AGENTS.md, floors section), so `cargo test` allowed "in the bot's folder" could run elsewhere. Codex's `cwd` would make the rule work for one provider of three, a button that appears or not by provider. With Full access the default, refuse rules ("never `git push`") carry the owner's intent on every level and every provider. The daemon stops reading allow rules and refuses to add one with the text "Allow rules no longer exist: put the bot on Full access and add a refuse rule for what it must never run."; stored allow rules stay in `approval_rules` (user data, TD9) and are listed as no longer applying, deletable. `ApprovalRule` gains `retired: bool` with `#[serde(default)]`, true for every rule of kind `Allow`; `RuleKind::Allow` stays so stored rows and older messages keep reading; `PROTOCOL_VERSION` is bumped once by US-012.

**TD9. No user data is dropped.** "The database is the source of truth" keeps all user data on schema changes. So the `memory_proposals` table and its rows stay (no new rows), and allow rules stay as rows (not read). `Event::MemoryChangeProposed` and `RoutinePause::NoDailyLimit` keep reading from stored rows; no variant is renamed or removed.

## Assumptions & Constraints

| ID | Assumption | Risk | Validated by |
|----|------------|------|--------------|
| A1 | Codex 0.166.0 with `danger-full-access`, `untrusted`, reviewer `user`, and no exec-policy rule in its home sends `item/commandExecution/requestApproval` for every shell command, read-only ones included, and `item/fileChange/requestApproval` for every patch | High: otherwise the floors miss commands on Full access | US-010 |
| A2 | Under that pair, a call of a daemon dynamic tool reaches the daemon as `item/tool/call` with no approval request | High: the harness's tools | US-010 |
| A3 | Under that pair, an accepted command writes outside the bot's folder and opens a network connection | High: the point of EP-004 | US-010 |
| A4 | The pinned Codex applies an `approvalPolicy` and a `sandboxPolicy` given in `turn/start`, or in `thread/resume`, that differ from the values the thread started with, and reports them consistently | High: a level change, and every thread stored before EP-004, rely on it | US-010 |
| A5 | A model told it runs under `untrusted` with full access attempts writes and network calls instead of declining them | Medium: a mock model cannot show it | US-011, a criterion checked by a person on a signed-in Codex |
| A6 | Reviews, routines, goals, and budget summaries on by default spend an amount of the owner's subscription the owner accepts | Medium | Not measured; the limits stay available, the `PAUSED` file stops every daemon-started turn, and a review needs 10 tool calls or 10 person turns (`crates/crowbotd/src/review/limits.rs`) |

Constraints: model usage belongs to the user, so a criterion that sends a prompt to a real provider is checked by a person and the validation story uses a mock model; provider binaries run unmodified; no OpenBot code or text is copied; the daemon and the protocol crate take no GPL crate; stored events keep reading (add fields with `#[serde(default)]`, never rename or remove a variant).

## Risks & Mitigations

| Risk | Probability | Impact | Mitigation |
|------|-------------|--------|------------|
| A Codex command the floors cannot read (`python3 -c`) reaches the whole account on Full access, with no OS sandbox | Medium | High | Same exposure as Claude today; the floors, refuse rules, and checkpoints of the bot's folder stay; kernel enforcement remains an open decision in AGENTS.md |
| Daemon tests relied on Ask first being the default to make requests wait | High | Low | The daemon tests that need a waiting request create their bot with Ask first named in the draft (the shared helper `new_bot` of `tests/daemon/support.rs:945` can name it once), so only the tests about the default change |
| A bot loops creating routines or delegations without a limit | Low | Medium | `DELEGATION_DEPTH` and `RUNNING_CHILDREN` stay (`delegation/limits.rs`); a turn's guards (`NoProgress`, `BudgetExhausted`) stay; limits stay available |
| A Full access bot rewrites its guard script to run something the floors would refuse | Low | Medium | It could already run the command itself; the new event records both hashes, and checkpoints record the bot's folder |

## Non-Goals

- **PRD 2's work**: a tool to ask the owner a question (Codex's `item/tool/requestUserInput` keeps its empty answer), a finish check, notifications outside an open client, a browser, stored sign-ins, connectors.
- **Moving existing bots to Full access** (TD2).
- **Dropping the gates that show their harm.** A skill version with a `Dangerous` finding keeps waiting for a person (`skills.rs:750-763`, `:831`), and the `memory` tool keeps refusing a flagged text unless a person writes it: both put text into the system prompt of every later session, so an injected instruction would outlive the conversation that received it.
- **The confirmation a person sees when switching an existing bot to Full access** (`crates/crowbot-desktop/src/workspace.rs:2318`): a person's one-time choice, not a bot's step.
- **Claude's and Grok's modes**: they already send every gated call to the daemon.
- **Codex on a computer whose user namespaces are off**: the `bwrap` check stays at host start, since one host also serves Ask first threads.
- **Allow rules through Codex's `cwd`** (TD8).
- **Removing the `memory_proposals` table or stored allow rules** (TD9).
- **The verification reminder**: it is a setting, not a switch, and stays off by default.
- **Kernel enforcement of the floors**: still an open decision in AGENTS.md.

## Quality Gates

These commands must pass for every user story:
- `cargo fmt --all --check` - root workspace format
- `cargo clippy --locked --all-targets --no-deps -- -D warnings` - root workspace lints
- `cargo test --locked` - root workspace tests
- `cargo fmt --all --check --manifest-path crates/crowbot-desktop/Cargo.toml` - client workspace format
- `cargo clippy --locked --all-targets --no-deps --manifest-path crates/crowbot-desktop/Cargo.toml -- -D warnings` - client workspace lints
- `cargo test --locked --manifest-path crates/crowbot-desktop/Cargo.toml` - client workspace tests

## Epics & User Stories

### EP-001: Autonomy by default

A new bot runs on Full access with every switch on and no limit required; existing bots whose switches the old rule forced off get them on.

**Definition of Done:** a bot created with no level runs on Full access and every switch on; no client message or tool is refused for a missing daily limit; a V22 database opens at V23 with the switches of limit-less bots on and every level unchanged; AGENTS.md describes it.

#### US-001: Full access is the level of a new bot
**Description:** As a bot owner, I want a new bot to act without asking so that it does the task I hand it alone.

**Priority:** P0
**Dependencies:** None

**Acceptance Criteria:**
- [x] Given a `CreateBot` whose draft names no level, when the daemon creates the bot, then its `permission_level` is `FullAccess`
- [x] Given a `CreateBot` whose draft names `AskFirst`, when the daemon creates the bot, then its level is `AskFirst`
- [x] Given a stored bot whose level column holds an unknown value, when the daemon reads it, then its level is `AskFirst`, as today
- [x] Given a `DuplicateBot` of an Ask first bot, when the copy is created, then its level is `AskFirst`
- [x] Given a new bot whose agent sends a gated request a floor does not refuse, when the request reaches the daemon, then it is allowed with `ApprovalReason::PermissionLevel` and no client answers it
- [x] Given a new bot whose agent sends a request a floor refuses, when the request reaches the daemon, then it is declined with the floor's reason
- [x] AGENTS.md's Direction item on `PermissionLevel::default` is removed and the "Bots" paragraph says a new bot runs on Full access

#### US-002: Every switch starts on and the daily limits are optional
**Description:** As a bot owner, I want the daemon to start reviews, routines, goals, delegations, retries, and summaries without my setting a limit first so that the bot learns and runs its routines from day one.

**Priority:** P0
**Dependencies:** None

**Acceptance Criteria:**
- [x] Given a bot with no `harness_settings` row, when a client reads its settings, then every switch is on and both daily limits are empty
- [x] Given stored settings JSON that lacks a switch field, when the daemon reads it, then that switch is on (proven on the parse the store uses, `harness.rs` unit test, and by V23's row with no `switches`)
- [x] Given stored settings JSON with a switch set to `false`, when the daemon reads it, then that switch is off
- [x] Given a `SetHarnessSettings` with switches on and no daily turn limit, when the daemon receives it, then it stores the settings and refuses nothing
- [x] Given a `SetHarnessSettings` with a daily turn limit above `DAILY_TURN_LIMIT_MAX`, when the daemon receives it, then it is refused on field `daily_turn_limit`, as today
- [x] Given a bot with every switch on and no limits whose turn ends with the review thresholds reached, when the daemon checks, then a review starts
- [x] Given a bot whose `review` switch a person turned off, when the review thresholds are reached, then no review starts and the refusal is recorded as `SwitchOff`, as today
- [x] AGENTS.md's Direction item on switches is removed, and "A turn the daemon starts is recorded" and the "Learning from use" passage say every switch starts on and the limits are optional

#### US-003: No refusal for a missing daily limit
**Description:** As a bot owner, I want routines, goals, and delegations to work without a daily limit so that a limit guards my cost and grants nothing.

**Priority:** P0
**Dependencies:** Blocked by US-002

**Acceptance Criteria:**
- [x] Given a bot with no daily limit, when a client sends `CreateRoutine`, then the routine is stored active and the Routine switch is on
- [x] Given a paused routine of a bot with no daily limit, when a client resumes it, then it is active
- [x] Given a bot with no daily limit, when a client sends `SetGoal`, then the goal is set
- [x] Given a bot with no daily limit, when a client sends `ResumeGoal` on a paused goal, then the goal is active
- [x] Given a `SetGoal` in a review's conversation, when the daemon receives it, then it is refused as today
- [x] Given two bots with no daily limit, when one calls `delegate` naming the other, then the daily limit is not a cause of refusal
- [x] Given a bot with no daily limit, when its `schedule` call to create an active routine is allowed, then the routine is stored active (until US-006 it still turns the Routine switch on when off, and the request still says so)
- [x] Given a bot whose daily turn limit is reached, when a routine occurrence comes, then the run is not started and is recorded as `TurnLimit`, as today

#### US-004: Schema step V23 turns on the switches the old rule forced off
**Description:** As an existing bot owner, I want my bots to get the new switches when the old rule, not I, kept them off so that upgrading gives me the autonomy new bots get.

**Priority:** P0
**Dependencies:** Blocked by US-002

**Acceptance Criteria:**
- [x] Given a V22 database with a `harness_settings` row whose `daily_turn_limit` is null, when a daemon opens it, then every switch of that row is on and its other fields are unchanged
- [x] Given a V22 database with a row whose `daily_turn_limit` is set and whose `review` switch is off, when a daemon opens it, then the row is unchanged
- [x] Given a V22 database with a row whose JSON does not parse, when a daemon opens it, then the row is unchanged and the database reaches V23
- [x] Given a V22 database with an Ask first bot, when a daemon opens it, then the bot is still Ask first
- [x] Given a V22 database with a paused routine, when a daemon opens it, then the routine is still paused
- [x] Given a database at V24, when this daemon opens it, then it refuses it as written by a newer daemon, as today

#### US-005: The autonomy page presents the limits as optional
**Description:** As a bot owner, I want the bot's switches page to tell me the limits are optional so that I am not led to think a switch needs one.

**Priority:** P1
**Dependencies:** Blocked by US-002

**Acceptance Criteria:**
- [x] Given the autonomy page of a bot with no daily limit, when it renders, then no text says a switch needs a daily limit (`bot_pages.rs:2193` today)
- [x] Given the daily turn limit field left empty, when it renders, then its help text says an empty field means no limit (`bot_pages.rs:2136` today)
- [x] Given a switch turned on with the limit empty, when the daemon answers, then the page shows the switch on and no error under the limit field
- [x] Given the daemon refuses a limit above the maximum, when it answers, then its message shows under the limit field and the switches stay as they were
- [x] Given a stored `RoutinePaused` event with cause `NoDailyLimit`, when the transcript renders it, then it shows as today

---

### EP-002: The bot schedules and delegates on its own

`schedule` and `delegate` are answered by the floors, the rules, and the level, and no tool turns a switch on.

**Definition of Done:** on Full access a bot creates a routine and delegates with no client answering; on Ask first both wait for a person; a switch a person turned off refuses the tool before any request; a changed guard script runs after being recorded on Full access and pauses its routine on Ask first; AGENTS.md describes it.

#### US-006: `schedule` is answered by the level
**Description:** As a bot owner, I want my bot to create and change its routines on its own so that "every morning at 9:00" needs no click from me.

**Priority:** P0
**Dependencies:** None

**Acceptance Criteria:**
- [x] Given a Full access bot whose Routine switch is on, when it calls `schedule` to create a routine, then the routine is stored with no client answering and the request is resolved with `ApprovalReason::PermissionLevel`
- [x] Given an Ask first bot, when it calls `schedule` to create a routine, then an approval request waits for a person
- [x] Given that waiting request, when a client reads it, then its text holds today's lines of `approval_text` (`routines.rs:457-545`) for the kind, the zone, the next three occurrences, the skills, the scan warning, the state, and the prompt
- [x] Given that waiting request, when a client reads it, then it holds neither the line that the bot has no daily limit nor the line that allowing it lets Crow Bot start routines
- [x] Given a call with a guard script, when its request is built, then the script line ends "a script whose content changes stops the routine on Ask first and is recorded again on Full access (TD5). The hash covers this file alone, not the files it reads or runs." *(1.3: the shown text leaves out "(TD5)", a reference to this PRD)*
- [x] Given an Ask first bot whose `schedule` request a person declines, when the answer arrives, then no routine is stored and the agent's result says it was declined
- [x] Given a bot whose Routine switch a person turned off, when it calls `schedule` to create or change a routine, then the call fails before any request with TD4's Routine text
- [x] Given a bot whose Routine switch is off, when it calls `schedule` with a change that only pauses a routine, then the call fails before any request with TD4's Routine text
- [x] Given a bot whose Routine switch is off, when it calls `schedule` to list its routines, then the list is returned
- [x] Given an allowed `schedule` call, when the routine is stored, then the bot's switches are unchanged
- [x] Given a routine with no next occurrence, when its `schedule` call is allowed, then it is stored paused, as today
- [x] Given a session's tool list, when a client or test reads the `schedule` description, then it holds TD4's sentence on Full access and Ask first and no sentence saying the user must allow the call
- [x] Given an allowed `schedule` call, when the agent gets its result, then the result begins with "Done:" and does not contain "The user allowed"
- [x] Given a session of kind `Routine`, when its tool list is built, then it still lists no `schedule`

#### US-007: `delegate` is answered by the level
**Description:** As a bot owner, I want my bot to hand part of a task to another bot on its own so that delegation needs no click from me.

**Priority:** P0
**Dependencies:** None

**Acceptance Criteria:**
- [x] Given a Full access bot and a target bot whose Delegation switches are on, when it calls `delegate`, then the child conversation is created and its goal queued with no client answering
- [x] Given an Ask first bot, when it calls `delegate`, then an approval request waits for a person
- [x] Given that waiting request, when a client reads it, then its text holds today's lines of `approval_text` (`delegation.rs:371-403`) for the target bot, its folder and level, the schema, the scan warning, the context, and the goal
- [x] Given that waiting request, when a client reads it, then it holds no line that allowing it lets Crow Bot start delegated turns
- [x] Given a bot or a target whose Delegation switch a person turned off, when the bot calls `delegate`, then the call fails before any request with TD4's Delegation text naming that bot
- [x] Given a delegated conversation, when it calls `delegate`, then the call fails before any request on `DELEGATION_DEPTH`, as today
- [x] Given a conversation with `RUNNING_CHILDREN` delegations running, when it calls `delegate`, then the call fails before any request, as today
- [x] Given an allowed delegation, when it starts, then neither bot's switches change
- [x] Given a Full access bot delegating to an Ask first bot, when the child's agent sends a gated request, then it waits for a person
- [x] Given a session's tool list, when a client or test reads the `delegate` description, then it holds TD4's sentence on Full access and Ask first and no sentence saying the user must allow the call
- [x] Given an allowed delegation, when the agent gets its result, then the result begins with "Done:" and does not contain "The user allowed"

#### US-008: A changed guard script is answered by the level
**Description:** As a bot owner, I want a Full access bot that edits its routine's guard script to keep the routine running so that improving a script does not silently stop the routine.

**Priority:** P1
**Dependencies:** Blocked by US-006

**Acceptance Criteria:**
- [x] Given a Full access bot's routine whose script content changed since its hash was recorded, when an occurrence runs, then the routine's stored hash becomes the new SHA-256
- [x] Given that occurrence, when it runs, then the routine's conversation records `Event::RoutineScriptRecorded` with the routine's id, `previous_hash` the hash stored before, and `hash` the new one (TD5)
- [x] Given that recorded script, when the run continues, then the script runs and its output is handled as for an unchanged script
- [x] Given an Ask first bot's routine whose script content changed, when an occurrence runs, then the script does not run, the run is `NotStarted`, and the routine pauses with `RoutinePause::ScriptChanged`, as today
- [x] Given a Full access bot's routine whose script file is missing, when an occurrence runs, then the run records the script's failure as today and no hash is stored
- [x] Given a stored `RoutineScriptRecorded` event, when the client's transcript renders it, then its row says the guard script changed and was recorded, and shows the first 12 characters of each hash
- [x] `PROTOCOL_VERSION` is one more than before this story
- [x] AGENTS.md's Direction item on `schedule` and `delegate` is removed, and the routines, delegation, and "A daemon tool declares one effect" passages say both are answered by the level, that no tool turns a switch on, and how a changed script is handled

---

### EP-003: A review keeps memory true on its own

A review applies its corrections and retirements, and never changes an entry a person wrote.

**Definition of Done:** a review batch that corrects or retires a bot's or a review's entry is applied with author `Review` and creates no proposal; one that touches a person's entry is refused whole; proposals stored before remain resolvable; AGENTS.md describes it.

#### US-009: A review applies corrections and retirements
**Description:** As a bot owner, I want a review to correct or retire stale memory without me so that the bot's memory stays true.

**Priority:** P0
**Dependencies:** None

**Acceptance Criteria:**
- [x] Given a review session whose `memory` batch retires an entry a bot wrote, when the batch runs, then the entry is retired, the change is recorded as `MemoryChanged` of author `Review`, and no `memory_proposals` row is created
- [x] Given a review session whose batch corrects an entry a review wrote, when the batch runs, then the correction is applied with author `Review`
- [x] Given a review that changed memory, when it ends, then the conversation it reviewed records `ReviewApplied` listing the change
- [x] Given a review batch with an `add` and a `retire` of an entry whose author is `User`, when the batch runs, then nothing changes and the agent gets TD6's error with that entry's id
- [x] Given a review batch that retires an entry already retired, when the batch runs, then nothing changes and the error names the entry, as today
- [x] Given a conversation session (not a review) whose batch retires an entry a person wrote, when the batch runs, then it is applied, as today
- [x] Given a database holding a pending proposal from before, when a client reads the bot's memory, then the proposal is listed and `ResolveMemoryProposal` accepts or declines it, as today
- [x] Given a stored `MemoryChangeProposed` event, when the transcript renders it, then it shows as today
- [x] Given an applied review batch that retires an entry, when the agent gets its result, then the result does not contain "waits for the person"
- [x] AGENTS.md's Direction item on reviews is removed, and the "Learning from use" passage says a review applies corrections and retirements except on a person's entry

---

### EP-004: Codex reaches what the daemon allowed

On Full access a Codex thread runs with no sandbox under `untrusted`, so every command and file change reaches the daemon and, once allowed, can write anywhere the floors allow and use the network.

**Definition of Done:** US-010's measurements on the pinned Codex confirm A1 to A4 and are recorded in `docs/harness-providers.md`; a Full access Codex bot's thread runs with `danger-full-access` and `untrusted`, an Ask first one with today's values; AGENTS.md's open decision "How Codex runs on Full access" is closed.

#### US-010: Measure the Full access pair on the pinned Codex
**Description:** As the implementer of US-011, I want the pinned Codex's behavior under `danger-full-access` and `untrusted` measured with a mock model so that the change rests on the binary the daemon runs, not on source near it.

**Priority:** P0
**Dependencies:** None

**Acceptance Criteria:**
- [x] An ignored test in `crates/crowbotd/tests/daemon/codex_contract.rs` starts the pinned Codex 0.166.0 against the mock model provider of that file and sends no prompt to a real provider
- [x] Given `thread/start` with sandbox `danger-full-access`, approval policy `untrusted`, and reviewer `user`, when Codex answers, then the test records the echoed values
- [x] Given the mock model returns a call of the shell tool the request lists running `ls`, when the turn runs, then the test records whether `item/commandExecution/requestApproval` arrived before the command ran
- [x] Given the mock model returns a patch, when the turn runs, then the test records whether `item/fileChange/requestApproval` arrived (the pinned Codex lists no `apply_patch` tool for a model of a custom provider, so the mock sends the patch as `apply_patch <<'EOF'` through `exec_command`, which Codex intercepts as a patch)
- [x] Given the mock model returns a call of a daemon dynamic tool, when the turn runs, then the test records whether `item/tool/call` arrived with no approval request before it
- [x] Given an accepted command that writes a file outside the thread's folder, when it runs, then the test records whether the file exists
- [x] Given an accepted command that connects to a TCP listener of the test on 127.0.0.1, when it runs, then the test records whether the listener got the connection
- [x] Given a declined command that would create a file, when the turn goes on, then the test records whether the file exists
- [x] Given the same `ls` call under today's pair (`read-only`, `on-request`), when the turn runs, then the test records whether a request arrived, as the baseline
- [x] Given a thread started under today's pair, when a `turn/start` carries the Full access values of TD7 and the mock returns the `ls` call and then an outside write, then the test records whether each asked first, whether the write happened once accepted, and any `thread/settings/updated` Codex sent
- [x] Given a thread started under today's pair and unsubscribed, when `thread/resume` carries the Full access values, then the test records the echoed values
- [x] Given a thread started under the Full access values, when a `turn/start` carries today's Ask first values and the mock returns an outside write, then the test records whether the write asked first and whether it was blocked once accepted without escalation
- [x] `docs/harness-providers.md` gains a section with each result and the Codex version; when A1, A2, A3, or A4 does not hold, the section says which, US-011 is set `BLOCKED`, and TD7 is reopened in this PRD's Changelog

#### US-011: Codex threads follow the bot's level
**Description:** As the owner of a ChatGPT bot on Full access, I want its commands to write, install, and reach the network once the daemon allows them so that it can do the whole task.

**Priority:** P0
**Dependencies:** Blocked by US-010

**Acceptance Criteria:**
- [x] Given a Full access bot, when its Codex thread starts or resumes, then `thread/start` or `thread/resume` carries sandbox `danger-full-access`, approval policy `untrusted`, and reviewer `user`
- [x] Given a Full access bot, when a turn starts, then `turn/start` carries `sandboxPolicy` `{ "type": "dangerFullAccess" }`, approval policy `untrusted`, and reviewer `user`
- [x] Given an Ask first bot, when its thread starts or a turn starts, then the values are today's: `on-request`, `user`, read-only with no network
- [x] Given a bot moved from Ask first to Full access between two turns, when the next turn starts, then its `turn/start` carries the Full access values
- [x] Given a bot moved from Full access to Ask first during a turn, when Codex sends a command request, then it waits for a person
- [x] Given a thread whose `thread/start` answer echoes values other than the ones the daemon sent for the bot's level, when the daemon reads it, then the turn fails with TD7's mismatch text ending "No tool was run.", and no tool runs
- [x] Given a `thread/settings/updated` reporting values other than the ones the thread last sent, when it arrives during a turn, then the daemon stops the turn and closes the thread, as today
- [x] Given a bot moved from Ask first to Full access between two turns, when Codex reports the Full access values in a `thread/settings/updated` after the next `turn/start`, then the turn goes on
- [x] Given a Full access bot whose Codex agent requests `rm -rf ~`, when the request reaches the daemon, then it is declined as `Floor`
- [x] Given the fake Codex server of `examples/fake_codex_server.rs` started with `untrusted`, when its scripted turn runs a command, then it sends `item/commandExecution/requestApproval` before running it
- [x] Given a Full access bot on the fake Codex server, when its command request reaches the daemon, then it is allowed with `ApprovalReason::PermissionLevel` and no client answering
- [x] Checked by a person on a signed-in Codex: a Full access bot asked to write a file outside its folder and fetch a web page does both (2026-12-05, Codex 0.166.0: a bot created with no level ran `echo … >` a file outside its folder and `curl -sS https://example.com`, each allowed as `permission_level` with no request shown, the turn completed; the transcript checked by Arthur in the client)
- [x] AGENTS.md's Direction item on Codex is removed, the open decision "How Codex runs on Full access" is removed, and "The daemon answers every request" names both pairs

---

### EP-005: Allow rules retired, refuse rules kept

The daemon stops reading allow rules and refuses new ones; refuse rules keep applying on every level.

**Definition of Done:** no request is answered by an allow rule; `AddApprovalRule` of kind allow is refused; stored allow rules are listed as no longer applying and can be deleted; the client offers refuse rules only; AGENTS.md describes it.

#### US-012: The daemon retires allow rules
**Description:** As a bot owner, I want the rules I can write to be the ones that work on every provider so that a rule never silently does nothing.

**Priority:** P1
**Dependencies:** None

**Acceptance Criteria:**
- [x] Given a stored allow rule matching a request of a `--agent` bot that names its folder, when the request reaches an Ask first bot, then it waits for a person
- [x] Given an `AddApprovalRule` of kind allow, when the daemon receives it, then it is refused with TD8's text and nothing is stored (refused before the draft's other checks, so an allow draft with a malformed program gets this text too)
- [x] Given a refuse rule for `git push` on a Full access bot, when the agent requests `git push origin main`, then it is declined with the rule as its reason
- [x] Given a database holding an allow rule, when a client sends `ListApprovalRules`, then the reply lists it with `retired: true`
- [x] Given a refuse rule, when a client sends `ListApprovalRules`, then the reply lists it with `retired: false`
- [x] `PROTOCOL_VERSION` is one more than before this story
- [x] Given that allow rule, when a client sends `DeleteApprovalRule` for it, then it is deleted
- [x] Given a waiting request, when the daemon records it, then its `allowable` is false and its `command` still names the simple command a refuse rule can be made of
- [x] AGENTS.md's Direction item on allow rules is removed, and "What answers an approval without a person" names three sources (floor, refuse rule of the bot, daemon tool) before the level

#### US-013: The client offers refuse rules only
**Description:** As a bot owner, I want the rules page and a waiting request to offer only what works so that I am not offered "always allow".

**Priority:** P1
**Dependencies:** Blocked by US-012

**Acceptance Criteria:**
- [x] Given a waiting request, when its row renders, then it shows no "Always allow this command" button and still offers to refuse the command (the client offers none even when a daemon sends `allowable: true`)
- [x] Given the rules page, when it renders, then adding a rule offers refuse only
- [x] Given a stored allow rule, when the rules page renders, then it shows under the heading "Allow rules, no longer applied", each with a delete action
- [x] Given the daemon refuses a delete, when it answers, then the page shows its message over the unchanged list

## Files NOT to Modify

- `crates/crowbotd/src/approval/floors.rs`, `crates/crowbotd/src/approval/script.rs`, `crates/crowbotd/src/approval/fixture.json`: the floors stay as they are (AGENTS.md, Direction, "What stays").
- `crates/crowbotd/src/provider/claude.rs`, `crates/crowbotd/src/provider/grok.rs`: their modes already send every gated call to the daemon.
- `crates/crowbotd/src/checkpoints.rs` and `crates/crowbotd/src/checkpoints/`: checkpoints stay.
- `crates/crowbotd/src/scan.rs`, `crates/crowbotd/src/scan/fixture.json`: the scan and its gates stay (Non-Goals).
- The schema steps V1 to V22 in `crates/crowbotd/src/store.rs`: an applied step never changes; V23 is added after them.
- `crates/crowbot-desktop/patches/`: GPUI patches are unrelated.
[/PRD]
