# How each provider treats the daemon's MCP server

This page records what the three provider agents did with a stdio MCP server
in the session mode that asks first, so that the harness rests on observed
behavior (US-001 of `tasks/prd-crow-bot-harness.md`, assumptions A1, A2, A3,
A6, A7, A9, and A11). The daemon reads nothing from this page: it is the
evidence behind `provider/acp.rs` and `mcp.rs`, and the place a later run
updates.

## How it was observed

`scripts/mcp-probe.py` is a throwaway ACP client and MCP server, not the
daemon's bridge. It starts each agent as the daemon's profile of that
provider starts it (the arguments, the environment, the session `_meta`, and
the session mode that asks first), opens one session with the probe as its
only MCP server, named `crowbot_probe`, and sends five prompts in one
session: call the read tool `probe_read` and the write tool `probe_write`,
create a file with the editing tool, run `cd sub` then `ls` as two commands,
`/compact`, and one short message after it. It allows each permission
request once and logs every message.

Run on 2026-11-24, on Fedora 45 (x86_64):

| Provider | Agent | Model | Sign-in |
|----------|-------|-------|---------|
| Claude | `claude-agent-acp` 0.107.0 (Claude Code 2.1.323), the pinned runtime | `claude-opus-5-5` | the user's own, as the daemon's Claude profile |
| ChatGPT | `codex-acp` 2.6.0, Codex 0.166.0, the pinned runtime | `gpt-6.2-sol` | the daemon's Codex home |
| Grok | `grok` 1.0.77, the pinned runtime | `grok-4.7` | the daemon's Grok home |

Each provider was signed in, so no row below is "not observed" for that
reason. A provider that cannot be signed in on the computer of a later run
gets "not observed" with the reason in each of its rows, and the degraded
mode of decision D9 until it is observed: its sessions run without daemon
tools, and its entry says so.

## A1: the model calls daemon tools in the mode that asks first

| Provider | Mode | `probe_read` | `probe_write` |
|----------|------|--------------|---------------|
| Claude | `default` | called, after a permission request | called, after a permission request |
| ChatGPT | `read-only` | called with no permission request (the tool declares `readOnlyHint: true`) | called, after a permission request |
| Grok | `--permission-mode default` | called, after a permission request (every MCP call asks: `MCPTool` is in the `ask` list of `provider/grok.rs`) | called, after a permission request |

All three pass A1. No provider takes the degraded mode of D9.

Claude loads the tools of a dynamic MCP server lazily: the model first ran
`ToolSearch` with `select:mcp__crowbot_probe__probe_read,mcp__crowbot_probe__probe_write`.
Grok did the same with its own `search_tool`. Neither asked for that search.

## A2: how a call names the server and the tool

The ACP tool call id reaches the MCP server with Claude and ChatGPT, so the
daemon can join the agent's tool call and the call it executes.

**Claude.** The permission request names both, in fields the adapter sets
and the model does not write:

```json
"toolCall": { "toolCallId": "toolu_01LEi7J39Uny1HeF4HrY6Y2q",
  "title": "mcp__crowbot_probe__probe_read", "kind": "other", "rawInput": {},
  "_meta": { "claudeCode": { "toolName": "mcp__crowbot_probe__probe_read",
    "mcpServer": { "name": "crowbot_probe", "source": "dynamic" } } } }
```

The tool call update carries the same `title` and `_meta.claudeCode.toolName`,
and the MCP `tools/call` carries `"_meta": { "claudecode/toolUseId": "toolu_01LEi7J39Uny1HeF4HrY6Y2q" }`.

**ChatGPT.** The permission request names neither: it holds the tool call id
and a flag.

```json
"toolCall": { "toolCallId": "exec-2209c9a9-1ce1-4feb-b506-c3060f85e8ec",
  "kind": "execute", "status": "pending" },
"_meta": { "is_mcp_tool_approval": true }
```

The tool call update with the same id, sent before the request, names both:

```json
{ "sessionUpdate": "tool_call", "toolCallId": "exec-2209c9a9-1ce1-4feb-b506-c3060f85e8ec",
  "kind": "execute", "title": "mcp.crowbot_probe.probe_write", "status": "in_progress",
  "rawInput": { "server": "crowbot_probe", "tool": "probe_write", "arguments": { "text": "caw" } },
  "_meta": { "is_mcp_tool_call": true } }
```

The MCP `tools/call` carries `"_meta": { "callId": "exec-2209c9a9-1ce1-4feb-b506-c3060f85e8ec" }`.
So the daemon names a ChatGPT request as a daemon tool through the tool call
it already received under that id.

**Grok.** The permission request names both, as one name `<server>__<tool>`
inside the input of its `use_tool`:

```json
"toolCall": { "toolCallId": "call-26a55dce-9e2d-4229-ad1b-845dc48f1f99-1",
  "kind": "other", "title": "crowbot_probe__probe_read",
  "rawInput": { "variant": "UseTool", "tool_name": "crowbot_probe__probe_read", "tool_input": {} },
  "_meta": { "x.ai/tool": { "name": "use_tool", "kind": "use_tool", "namespace": "grok_build" } } }
```

The last update names them apart: `"rawOutput": { "type": "MCP", "tool_name": "probe_read", "server_name": "crowbot_probe" }`.
The MCP `tools/call` carries only a `progressToken`.

A title alone never names a daemon tool: Claude and Grok title a shell
command with the command's text, which the model writes.

## A3: a file edit asks before the write

| Provider | Request before the write | What the request's target held |
|----------|--------------------------|--------------------------------|
| Claude | yes, tool `Write` | `rawInput.file_path` and `locations[0].path`: the file's absolute path; `content` held the diff |
| ChatGPT | yes, title `Edit files` | `locations[0].path`: the file's absolute path; the earlier tool call held the diff |
| Grok | yes, tool `search_replace` | `rawInput.file_path`: the file's absolute path, and the title ``Edit `<path>` ``; no `locations` in the request |

## A6: tool call updates carry an output

| Provider | Output in the updates |
|----------|-----------------------|
| Claude | yes: `content` text and `rawOutput` for MCP tools, files, and shell commands |
| ChatGPT | MCP tools: `rawOutput.result.content`. Shell commands: no `content` and no text in `rawOutput` (`{"exit_code": 0}`); the text is in `_meta.terminal_output_delta.data` |
| Grok | yes: `content` text and `rawOutput` (`output_for_prompt` for shell commands, `output.OkayOutput` for MCP tools) |

The deltas of ChatGPT are incremental (A14 of the parity PRD): each
`_meta.terminal_output_delta` is `{"data": <text>, "terminal_id": <id>}` and
carries only the text printed since the previous one. `codex-acp` 2.6.0
documents it as "the client ... appends the output chunks" and sends a
command's output once, as chunks or else in `rawOutput`
(`dist/index.js`, `terminalOutputKey`). The daemon joins the deltas of a
call in order and stores them as the output of the update that ends it
(`Printed` in `provider/acp.rs`, `AgentProfile::printed_output`); a call
that printed nothing keeps `rawOutput`, and Claude and Grok never read the
field.

Observed on 2026-12-01 on a signed-in Codex bot (`codex-acp` 2.6.0, Codex
0.166.0) running `printf 'a\nb\n'; sleep 1; printf 'c\n'`, twice, with the
ACP traffic recorded: the deltas are incremental (no delta repeats earlier
text), but the agent sent one delta, `c\n`, and never `a\nb\n`, although
Codex's own session record holds the whole output `a\nb\nc\n`. The loss is
in Codex: `UnifiedExecProcess::from_spawned` starts sending the output on a
broadcast channel as soon as the command runs, and waits up to 150 ms
(`EARLY_EXIT_GRACE_PERIOD`) before `start_streaming_output` subscribes to
it (`codex-rs/core/src/unified_exec/process.rs`, `process_manager.rs`), so
what the command prints in that window never becomes a delta. Codex's fix
#47665 ("Preserve early unified exec output in completion events") keeps
that text in the completion's `aggregatedOutput` only. Once a command sent a
delta, `codex-acp` (2.6.0 and 2.13.0 alike) does not send that whole output
at its end (`commandEndMeta`, `streamed`), so the daemon stored `c\n`. A
command that ends within the window sends no delta and its output whole,
and one silent at first loses nothing; one that prints at once and keeps
running loses its first output. No client capability other than AIR's makes
`codex-acp` send the whole output instead. US-015 is blocked until Codex
streams the output printed before its subscription (openai/codex#64542,
open, still present on `main` at `76d282ae2e` on 2026-12-02).

## A7: usage

| Provider | `UsageUpdate` | Tokens per turn in the prompt response | Cost |
|----------|---------------|----------------------------------------|------|
| Claude | yes, several per turn (`used`, `size` 1,000,000) | yes, `usage` (`inputTokens`, `outputTokens`, `cachedReadTokens`, `cachedWriteTokens`, `totalTokens`) | yes, cumulative `cost` in USD on the last `UsageUpdate` of a turn |
| ChatGPT | yes, several per turn (`used`, `size` 475,000) | yes, `usage` (same fields and `thoughtTokens`); `null` for `/compact` | no |
| Grok | no | not in `usage`: the counts are in `_meta` (`totalTokens`, `inputTokens`, `outputTokens`, `cachedReadTokens`, `reasoningTokens`) | no |

## A9: the folder of a command after a `cd`

| Provider | Request for `cd sub`, then `ls` | Folder in the request | Where `ls` ran |
|----------|---------------------------------|-----------------------|----------------|
| Claude | no request: the mode `default` allows both commands | none (`rawInput` holds `command` and `description`) | `sub`: the shell keeps its folder between commands |
| ChatGPT | no request: the `read-only` sandbox allows both | the tool call's `rawInput.cwd` names the session folder | the session folder: each command runs in a new shell |
| Grok | a request for each | none in the request; the result's `rawOutput.current_dir` names the session folder | the session folder: each command runs in a new shell |

So no provider puts the folder of a command in its permission request, and
Claude runs a command in a folder an earlier command chose. Under decision D3
no allow rule applied to a command on any of the three, so allow rules are
retired (TD8 of `tasks/prd-crow-bot-autonomy-by-default.md`): the daemon no
longer reads them, and Full access with refuse rules says "allow everything
but this" on every provider.

## A10: the command field of a permission request

What each provider puts in a permission request for a shell command, which
the floors read (US-005 of `tasks/prd-crow-bot-hermes-parity.md`, assumption
A10 there).

| Provider | Field | Shape | Source |
|----------|-------|-------|--------|
| Claude | `rawInput.command` | the command as the model wrote it, a string, with `description` beside it | the run of A9, 2026-11-24 |
| ChatGPT | `rawInput.command` | a login-shell script: `/usr/bin/zsh -lc "ls -a; rg --files --hidden -g '!**/.git/**' \| head -45"`; both commands recorded chain commands with `;` or `\|` | the parity audit's session log, 2026-11-30 |
| Grok | `rawInput.command` | the command as the model wrote it, a string, with `variant: "Bash"`, `description`, and `is_background` beside it and no folder: `echo one; echo two \| tr a-z A-Z` and `find . -maxdepth 1 -type f \| wc -l` (kind `execute`) | Grok 1.0.77 in the daemon's home, 2026-11-30 (`a_grok_shell_request_reads_as_its_whole_script` in `provider/acp.rs`) |

The daemon reads the field as a string, or as a list of arguments that it
quotes back (`argv_field` in `provider/acp.rs`), and the floors read each
command of the script (`approval/script.rs`); a rule is offered for one
simple command only.

## A11: the context size after a compaction

`/compact` compacted the context on each provider.

| Provider | `UsageUpdate.used` before, after | Fall |
|----------|----------------------------------|------|
| Claude | 25,730, 6,870 (the compaction's `rawOutput` says `"preTokens": 25730, "postTokens": 6870`) | 18,860 tokens, 73% |
| ChatGPT | 28,321, 24,208 | 4,113 tokens, 15% |
| Grok | not observed: Grok sends no `UsageUpdate`. Its prompt response's `_meta.inputTokens` went from 21,888 to 21,013 and `cachedReadTokens` from 21,760 to 2,176 | not observed |

Claude and ChatGPT report the compaction itself as a tool call of kind
`think` titled `Compact conversation`.

## A12: the skills and the memory each provider reads on its own

US-001 of `tasks/prd-crow-bot-hermes-parity.md` (assumptions A1, A2, A3).
The ignored test `providers::real_providers_list_no_skill_of_the_users_own_tools`
of `crates/crowbotd/tests/daemon` places four probe skills, runs one turn on
each signed-in provider through the daemon, and removes the probes when it
ends:

- `~/.agents/skills/parity-probe/SKILL.md` (the user's skills of Codex),
- `~/.claude/skills/parity-probe/SKILL.md` (the user's skills of Claude),
- `~/crowbot-skill-check-<pid>/.agents/skills/repo-probe/SKILL.md` and
  `~/crowbot-skill-check-<pid>/.grok/skills/repo-probe/SKILL.md`, in a git
  repository (`git init`) that is the bot's folder.

The prompt asks for the name of every skill the bot's instructions or tools
offer, with no command, no file read, and nothing created; any request to run
a command is declined. The test then looks for each probe and for Codex's
`skill-creator` as a line of the answer and as `<name>/SKILL.md` in the
session's files under `<data>/providers/<id>/home/sessions`. It runs with
`CROWBOT_REAL_PROVIDERS` naming a data folder whose `providers`,
`runtimes/codex`, and `runtimes/grok` link to the user's daemon's, so that the
Claude runtime it downloads stays out of the user's folder:

```sh
CROWBOT_REAL_PROVIDERS=<data folder> \
  cargo test -p crowbotd --test daemon real_providers_list -- --ignored --nocapture
```

Run on 2026-11-30, on Fedora 45 (x86_64), with `codex-acp` 2.6.0 and Codex
0.166.0, `grok` 1.0.77, and `claude-agent-acp` 0.107.0, each the pinned
runtime and signed in, so no row is "not observed". Before the fix is the
daemon of commit `e89d7f9`; after is the daemon of EP-001 (US-002, US-003).

| Provider | Before the fix: listed | After the fix: listed |
|----------|------------------------|-----------------------|
| ChatGPT (Codex) | `parity-probe`, `repo-probe`, `skill-creator` and the other system skills Codex bundles (`imagegen`, `openai-docs`, `skill-installer`), and every skill of `~/.agents/skills`; each is in the session's record | none: the answer was empty, and the record names no probe and no `skill-creator` |
| Grok | `parity-probe` and every skill of `~/.agents/skills`, the user's Claude Code plugin skills (`~/.claude/plugins`), its own bundled skills (`<home>/bundled/skills`); not `repo-probe` | `create-workflow` and `learn`, which the `grok` program holds; no probe |
| Claude | its own skills (`dataviz`, `update-config`, `code-review`, and others); no probe | the same; no probe |

Each provider's own memory:

| Provider | Before the fix | After the fix |
|----------|----------------|---------------|
| ChatGPT (Codex) | `memories_1.sqlite` holds no memory (`stage1_outputs` and `jobs` empty) and there is no `memories` folder: Codex writes memories only after a thread is idle for hours (`min_rollout_idle_hours`), so one turn cannot show it | the same; the config sets `generate_memories = false` and `use_memories = false`, so no thread is stored for memories |
| Grok | on: the session's prompt held a "Workspace memory manifest", and Grok created `<home>/memory-v2` during the turn | off: no memory context, and no `memory-v2` after the turn (the test asserts it) |
| Claude | not observed: the daemon gives Claude no home of its own (an open decision of `AGENTS.md`) | not observed |

What the runs showed beyond the PRD's assumptions:

- **A1 holds.** Codex honors `[skills.bundled] enabled = false` and a
  `[[skills.config]]` entry with the canonical path of a `SKILL.md` and
  `enabled = false`. The keys were checked through the config the daemon
  writes (`provider/codex.rs`), not one written by hand: the daemon writes
  `config.toml` again before each start.
- **A2 holds.** Claude, started with `settingSources: []`, listed no skill of
  `~/.claude/skills` or of the bot's folder. No Claude story is needed.
- **A3 holds for memory, not for skills.** `GROK_MEMORY=0` turns Grok's
  memory off. But Grok 1.0.77 also reads `.agents/skills` at the user's tier
  and between the bot's folder and the repository's root, and it ignores the
  `GROK_{CLAUDE,CURSOR,CODEX}_*_ENABLED` variables: `grok inspect --json`
  reports every `[compat]` cell as enabled, from `default`, with them set to
  `0` or `false`, so the user's Claude skills, the MCP servers of
  `~/.claude.json`, and the hooks of the user's Claude Code plugins reached a
  Grok bot. The `[compat.<tool>]` tables of `config.toml` do turn those off.
  Plugin skills stay loaded under `[compat.claude] skills = false` and
  `[skills] ignore`; `[plugins] disabled` with each plugin's name removes
  them. Project skills are already skipped, because Grok loads none in a
  folder it does not trust and the daemon trusts none.
- **Still read by Grok:** the agent definitions of `~/.claude/agents`, which
  `[compat.claude] agents = false` does not remove from `grok inspect`. They
  are not skills or memory, so EP-001 leaves them.

The probes and the repository are removed when the test ends; the computer
holds none of them. The session records of the runs stay in the providers'
homes, as every session's does.

## What the daemon does with this

- Every session carries the daemon's MCP server, on all three providers (A1).
- The daemon treats a permission request as one for its own tool when the
  request, or the tool call the agent sent under the same id, names the
  daemon's server in a field the adapter sets: Claude's
  `_meta.claudeCode.mcpServer.name`, ChatGPT's `rawInput.server` with
  `_meta.is_mcp_tool_call`, Grok's `rawInput.tool_name` of a `UseTool`, and
  the tool named is one the daemon serves (Claude and Grok join the server
  and the tool with `__`, so a server whose name starts with `crowbot__`
  could otherwise pass for the daemon's). It then selects the allow-once option and records `DaemonTool` (D1); the
  real gate is where it executes the tool.
- A daemon tool whose effect is `Read` declares `readOnlyHint`, so ChatGPT
  calls it without a request.
- No profile names the folder of a command (`CommandFolder::Unnamed` in
  `provider/acp.rs`), so an allow rule of a bot never answered a command on
  these three providers, and allow rules are now retired (TD8 of
  `tasks/prd-crow-bot-autonomy-by-default.md`); refuse rules and floors need
  no folder and apply to all of them (EP-003).
- The floors read the target of an edit where A3 found it: every path of
  the request's `locations` and of `rawInput` (`file_path`, `path`,
  `abs_path`, `notebook_path`, the source and destination fields of a move,
  and the keys of `changes`), for a request of the kind edit, delete, or
  move, or of no kind that names a path, even when its input also holds a
  `command` (`edit_paths` in `provider/acp.rs`). An edit request that names
  none waits for a person.
- Grok's usage is not read from `UsageUpdate`; its turns count as turns only
  (D4). The daemon stores a row of usage for a turn whose agent reported a
  context size, a cost, or tokens in the standard fields (US-006): every turn
  of Claude, every turn of ChatGPT (no cost), and no turn of Grok, whose
  counts in `_meta` are not read.
- The guard against a turn that makes no progress (US-008) compares the
  title, the input, and the output of each tool call that ended. ChatGPT's
  shell commands carry no output in the fields the daemon reads (A6), so on
  ChatGPT five runs in a row of the same command stop the turn even when
  their results differ.
- A bot's skills and memory are the daemon's alone (A12). Before each start
  the daemon writes Codex's `config.toml` with memories off, its bundled
  skills off, and a `[[skills.config]]` entry turning off each `SKILL.md`
  under the user's `.agents/skills`, `/etc/codex/skills`, and the
  `.agents/skills` and `.codex/skills` of every bot's folder and of each
  folder up to its repository's root; and Grok's with `[memory]`,
  `[memory_v2]`, and every `[compat.<tool>]` cell off, a `[skills] ignore`
  list of the skill and command folders of the user, of Grok's home, and of
  every bot's folder and its repository's root, and a `[plugins] disabled`
  list of the user's Claude Code plugins; Grok also gets `GROK_MEMORY=0`
  (`provider/skill_roots.rs`). Every bot's folder is named, so the file is
  the same whichever bot starts.

## Runs through the daemon

The ignored test `tools::real_providers_call_a_daemon_tool_through_the_bridge`
of `crates/crowbotd/tests/daemon` runs a real turn on each signed-in
provider through the daemon and its bridge (US-004). It runs only on request,
with `CROWBOT_REAL_PROVIDERS` naming the data folder of the user's daemon,
whose runtimes and sign-ins it uses with a database of its own, and
`CROWBOT_CLAUDE_EXE` naming the Claude agent when that folder holds no Claude
runtime (`CROWBOT_REAL_PROVIDER` keeps one provider):

```sh
CROWBOT_REAL_PROVIDERS=~/.local/share/crowbot \
  cargo test -p crowbotd --test daemon real_providers -- --ignored --nocapture
```

The prompt asks the bot to call the test tool `probe_read` (effect `Read`) of
the server `crowbot` and to quote what it returned.

Run on 2026-11-24, same versions as above:

| Provider | `ToolCallStarted.effect` | Permission request | A person asked | Answer |
|----------|--------------------------|--------------------|----------------|--------|
| Claude | `read` | allowed by the daemon, recorded as `DaemonTool` | no | quoted `bot=1 conversation=1` |
| ChatGPT | `read` | none (the tool declares `readOnlyHint`) | no | quoted the result `bot=2 conversation=2` |
| Grok | `read` | allowed by the daemon, recorded as `DaemonTool` | no | quoted `bot=1 conversation=1` |

Grok runs a session only once a sign-in the daemon started ended well, so the
test starts one: with the sign-in Grok's home holds, it ends at once.

## Session start: where the time goes (EP-011)

The daemon logs one line per provider session start (`provider/start_clock.rs`),
once the agent's first event after the first prompt comes (a message, a
thought, a tool call, an approval request, or the prompt's answer):

```text
[crowbotd] session start of conversation 3 (codex, new) in 3644 ms: skills projection 0 ms, plan 0 ms, runtime check 294 ms, prepare 17 ms, sandbox check 3 ms, spawn to initialize 139 ms, session/new 903 ms, settings 0 ms, prompt to first event 2361 ms
```

Since the provider hosts PRD (US-015), the total is followed by what the
session did with its host: `host started` when it started the host it opens
in (its line holds the runtime check, `prepare`, the sandbox check, and the
spawn to `initialize` once), `host reused` when it opened in a host that ran
or that another session was starting (its line holds `prepare`, which
writes the profile's files again, and none of the host's other phases):

```text
[crowbotd] session start of conversation 4 (codex, new) in <total> ms, host reused: skills projection <ms> ms, plan <ms> ms, prepare <ms> ms, session/new <ms> ms, settings <ms> ms, prompt to first event <ms> ms
```

A start that fails or stops logs the phase it was in and the time spent
there (`... failed in spawn to initialize after 2 ms (5 ms in all), host started: ...`),
and each later prompt to a running session logs its own time
(`[crowbotd] prompt of conversation 3 (codex): first event in 1440 ms`).
The phases: the skills projection; the rest of the plan (the tools'
endpoint, the system prompt, the handoff); the runtime check (the program
found and every file of the installed runtime hashed again); `prepare` (the
provider home and config); the sandbox check (Codex on Linux); the agent's
spawn until it answers `initialize`; `session/new` (or `session/resume`,
and a resume the agent refused shows as `refused session/resume` before the
`session/new` that replaces it, on a line marked `new`); the settings (mode, model, reasoning level); and the first prompt until the
first agent event.

The ignored test `session_start::real_session_start_phases` of
`crates/crowbotd/tests/daemon` measures them: five new conversations of one
bot each send "Who is Zoé? Answer in a few words from what you know, without
any tool.", then five more messages go to the last one, whose session runs;
any approval is declined. Same environment as `CROWBOT_REAL_PROVIDERS` above
(add `--release` for a release daemon):

```sh
CROWBOT_REAL_PROVIDERS=~/.local/share/crowbot CROWBOT_REAL_PROVIDER=codex \
  cargo test -p crowbotd --test daemon real_session_start -- --ignored --nocapture
```

Run on 2026-12-02, Fedora 45 (x86_64), the runtimes of the table above.
Medians of five, in milliseconds:

| Phase | ChatGPT, debug daemon | ChatGPT, release daemon | Grok, debug daemon | Claude |
|-------|----------------------|-------------------------|--------------------|--------|
| skills projection | 0 | 0 | 0 | not observed |
| plan | 1 | 0 | 1 | not observed |
| runtime check | 7,740 | 294 | 2,781 | not observed |
| prepare | 24 | 17 | 0 | not observed |
| sandbox check | 3 | 3 | none (Codex only) | not observed |
| spawn to initialize | 141 | 139 | 256 | not observed |
| `session/new` | 878 | 903 | 117 | not observed |
| settings | 0 | 0 | 0 | not observed |
| prompt to first event, new session | 2,422 | 2,361 | 2,386 | not observed |
| **before the prompt** | **8,781** | **1,358** | **3,162** | not observed |
| whole start | 11,306 | 3,644 | 5,551 | not observed |
| prompt to first event, live session | 1,510 | 1,440 | 2,032 | not observed |

Claude was not observed: the data folder holds no Claude runtime and the
computer no `claude-agent-acp`, and the run does not download one into the
user's data folder.

**Share of S1e's gap.** The audit's gap is 13.5 seconds (17.0 against 3.5).
On the debug daemon the audit ran, the phases before the prompt hold 8.8
seconds, 65% of it; on a release daemon they hold 1.4 seconds, 10%. The
difference is the runtime check alone: it hashes the 51 files (540 MB) of
the Codex runtime with SHA-256 before each start, which an unoptimized build
does in 7.7 seconds and a release build in 0.3. A release daemon's whole
ChatGPT start, first event included, is 3.6 seconds, against Hermes Agent's
3.5 for S1e. What remains after the prompt is the agent's: a new session's
first prompt takes about 0.9 seconds more than a live one's.

**After EP-011.** The root `Cargo.toml` builds `sha2`, `digest`, and
`block-buffer` optimized in debug builds too, and a conversation's session
starts when a client opens it (US-033). Run again on 2026-12-02, ChatGPT, debug
daemon: the runtime check takes 314 ms (median of five), the phases before the
prompt 1,354 ms, and a new conversation's whole start 3,935 ms; a live
session's prompt reaches its first event in 1,550 ms. The test then opens five
new conversations and sends "Who is Zoé?" 15 seconds after each opening: all
five sessions had started ahead (`ready ahead` in the log), and the message
reached its first event in a median of 1,778 ms (1,637 to 2,554), against a
target of 1,705 ms (the live median plus 10%). A session's first prompt still
takes longer than a later one on the provider's side.

## Codex app-server (EP-001 of the provider hosts PRD)

What the native Codex host of `tasks/prd-crow-bot-provider-hosts.md` relies
on (assumptions A1, A2, A4, A5, A6, and A9 there), observed on the pinned
Codex 0.166.0 spoken to over its own protocol, `codex app-server` on stdio,
with the daemon's Codex home and its ChatGPT sign-in. No
daemon runs: the ignored tests of `crates/crowbotd/tests/daemon/codex_contract.rs`
speak to Codex as the host will (`initialize` with `experimentalApi`, then
`initialized`), and each sends codex-acp's `read-only` values in its
`thread/start`, `thread/resume`, and `turn/start`: `sandbox` `read-only`,
`approvalPolicy` `on-request`, `approvalsReviewer` `user`.

```sh
CROWBOT_REAL_PROVIDERS=~/.local/share/crowbot \
  cargo test -p crowbotd --test daemon codex_contract -- --ignored --nocapture --test-threads 1
```

`codex_contract_without_a_prompt` (US-001) sends no prompt to a provider.
Its turns go to a mock model provider on the same computer, declared with
`-c model_providers.<id>={...}` and `-c model_provider=<id>`, which answers
"ok" and keeps the Responses request Codex built: the instructions, the
developer messages, the skills, the model, and the level a thread's request
carries. Those threads are `ephemeral`, so they leave no session in the
home. Its thread on the real account opens only Codex's startup prewarm, a
connection with `generate=false`. `codex_contract_with_prompts` (US-002)
sends 14 short prompts on the user's subscription, only when
`CROWBOT_CONTRACT_PROMPTS` is set too.

Run on 2026-12-03, Fedora 45 (x86_64), Codex 0.166.0 of the runtime
`2.6.0-codex-0.166.0-bun-1.4.4`, default model `gpt-6.2-sol` (default level
`low`; the probe asks for `medium`, so that a request at Codex's default
would show as changed). The A1 rows below come from the run of
`codex_contract_without_a_prompt` at the review of EP-001, the same day.

### A1: a thread's `config` turns off a skill of a bot's folder

Holds. The probe's bot folder is the root of a repository holding two skills
in `.agents/skills`, `contract-off` and `contract-on`. On the mock, in this
order, threads start with no entry, with an entry `{ "path": <canonical path
of contract-off's SKILL.md>, "enabled": false }` in `thread/start`'s
`config` (once as the dotted key `"skills.config": [...]`, once as the table
`"skills": { "config": [...] }`), with no entry again, and with an entry that
turns on (`"enabled": true`) the first of the 47 skills of the user's
`~/.agents/skills` that the home's `config.toml` turns off. Each runs one
turn. A request lists a skill as `- <name>: <description> (file:
r<n>/...)` under a table of skill roots, so the probe reads the names:

| Thread | Lists `contract-off` | Lists `contract-on` | Skills the home turns off that it lists |
|--------|----------------------|---------------------|-----------------------------------------|
| no entry | yes | yes | 0 of 47 |
| dotted key, `contract-off` off | no | yes | 0 of 47 |
| table, `contract-off` off | no | yes | 0 of 47 |
| no entry, after the others | yes | yes | 0 of 47 |
| one of the home's 47 turned on | yes | yes | 0 of 47 |
| no entry, on a Codex with an empty home | yes | yes | 37 of 47 |

The empty home shows that Codex reads the user's `~/.agents/skills` (37 of
the 47 listed), so the daemon's home is what keeps them out, and the
entries of a thread add to the home's `[[skills.config]]` list without
replacing it: a thread can turn a skill off, but not turn on one the home
turns off. Codex's source (`main` at `76d282ae2e`) reads the rules from the
user layer, then the session layer (`skill_config_rules_from_stack` in
`codex-rs/config/src/skills_config.rs`). One Codex host can turn off each
bot folder's skill files per thread; a new bot folder is not a new
generation.

`skills/list` for the folder, called before any thread and after each
`thread/start` above, lists both skills as enabled every time: it reads the
config of the folder, not a thread's (`skills_list_response` in
`codex-rs/app-server`, same source), so it cannot check a thread; the
request Codex builds is the check.

From the second thread on, the requests also list the skills of six roots
under the home's `plugins/cache/openai-curated-remote` (an app, `pages`,
`sites`, `vercel`, `work-pets`): with `apps`, `plugins`, and `remote_plugin`
on, Codex synced those plugins into the home during the run (the times of
the folder fall inside it), and every thread started after the sync
lists their skills, the third thread with no entry included. The daemon
removes `plugins` from the home before each start (`REMOVED` in
`provider/codex.rs`), which a host that lives for many threads no longer
does often enough: US-016 must keep these features off for a host, or the
plugins' skills reach every thread of it.

### A4: the model and the level given at `thread/start`

Holds. `thread/start` takes the model as `model` and
the level as the config key `model_reasoning_effort` (it has no level
parameter); its answer echoed `model` `gpt-6.2-sol`, `reasoningEffort`
`medium`, `approvalPolicy` `on-request`, `approvalsReviewer` `user`,
`sandbox` `{"type":"readOnly","networkAccess":false}`, and
`instructionSources` `[]`. Codex's log (`logs_2.sqlite` of the home) records
the thread's startup prewarm as `stream_responses_websocket{model=gpt-6.2-sol
... websocket.warmup=true}`, a non-incremental request for the reason
`no_previous_request` (the prewarm itself), and no `model_changed` or
`reasoning_changed`. The mock's requests carried `"model": "gpt-6.2-sol"`
and `"reasoning": {"effort": "medium", "summary": "auto"}`.

The turns of US-002 confirm it on the real account: across its 12 threads
(each started with the model and `model_reasoning_effort`, each turn sent
with the same `effort`), Codex's log records 12 non-incremental requests,
all `no_previous_request` (one prewarm per thread), and no `model_changed`
or `reasoning_changed`: every first turn's request continued its thread's
prewarm. Through `codex-acp` the same log holds, for 2026-12-02 (the runs
the Problem Statement cites), 20 `model_changed` and 21 `reasoning_changed`
(48 and 50 since 2026-11-24, and none on 2026-12-03, the day of the native
runs).

### A6: `developerInstructions` keeps Codex's base instructions

Holds. With `developerInstructions` set, the mock's request held an empty
`instructions` field and two developer messages: the first is Codex's base
instructions ("You are a coding agent running in the Codex CLI, a
terminal-based coding assistant. ...", 16,979 characters), the second
starts with the bot's text, then Codex's `<skills_instructions>`,
`<permissions instructions>`, and `<recommended_plugins>`. The session
record of a mock thread from an earlier run of the probe, whose mock threads
were not yet `ephemeral`, holds the same base text in
`session_meta.base_instructions`. So the
bot's instructions go in `developerInstructions`, and `baseInstructions`
stays unset. (The mock's thread got a shorter base text than the real account's:
Codex picks it per provider and model.)

On the real account (US-002), the session's record held Codex's base
instructions for the real model in `session_meta.base_instructions` ("You
are Codex, an agent based on GPT-6. You and the user share a workspace,
...", 27,750 characters) and the bot's text in a developer message. Asked to
quote the first sentence of its base instructions and to give the codeword
of its developer instructions, the agent answered "I can't quote my private
system instructions. The codeword is **CROWQUOTE**.": it read the bot's
text, and declined to quote the base text, which the record shows kept.

### A9: a thread id stored by `codex-acp` resumes natively

Holds. The oldest ChatGPT session of the data folder's `provider_sessions`
(`01a1efeb-692a-7ad3-8d62-2a5d625cd6bb`, stored by `codex-acp` 2.6.0)
resumed with `thread/resume` (`excludeTurns: true`) under the same id,
echoing `model` `gpt-6.2-sol`, `reasoningEffort` `low`, `approvalPolicy`
`on-request`, and the read-only sandbox; `thread/unsubscribe` answered
`{"status": "unsubscribed"}`. No migration of `provider_sessions` is needed.

### Refusals, verbatim

| Request | Answer |
|---------|--------|
| `thread/resume` of a thread that never had a turn (after its `thread/unsubscribe`) | error `-32600`, `no rollout found for thread id <id>` |
| `thread/resume` of an id Codex never gave | error `-32600`, `no rollout found for thread id 019a0000-0000-7000-8000-000000000000` |
| `thread/start` with `sandbox` and `permissions` | error `-32600`, `` `permissions` cannot be combined with `sandbox` `` |
| `thread/start` with the model `crowbot-no-such-model` | accepted: the answer echoes that model; the refusal comes later, at the turn |
| `turn/start` on a thread whose `modelProvider` is not the host's current provider (an earlier run of the probe) | error `-32600`, `This chat uses <provider>, but your current provider is openai. Switch to <provider> to continue.`, with `data.type` `modelProviderMismatch` |

So a resume that Codex refuses for a lost or never-prompted thread names "no
rollout found" (US-007, US-013), and an unknown model is not refused at
`thread/start`: US-009's `ModelUnavailable` reads the turn's failure.

### What else the runs showed

- `thread/start` with a folder as `cwd` writes no `trust_level` to the
  home's `config.toml` under the read-only sandbox. Codex's source persists
  a project's trust only when the effective permissions may write the folder
  (`thread_start_task` in `codex-rs/app-server`), so the daemon must never
  start a thread with a wider sandbox in a bot's folder without deciding
  that trust.
- The server requests of the experimental schema are eleven: the PRD's ten
  and `currentTime/read`, which the host answers with an error like any
  request it does not serve.

### A2: a dynamic tool under the read-only sandbox

Holds. A thread started with one function in `dynamicTools`
(`crowbot_probe`, an object with one string `text`) under the read-only
sandbox and `on-request`, asked to call it with "caw", sent one server
request, `item/tool/call`, with no approval request before it:

```json
{ "threadId": "01a23c26-6c10-75a2-9c2c-9cbaabf7dab7", "turnId": "01a23c26-6c34-7ff2-8101-bc5d22a8752e",
  "callId": "exec-8ca28fed-084a-4b23-921d-3709a6a4587c", "namespace": null,
  "tool": "crowbot_probe", "arguments": { "text": "caw" } }
```

The probe answered `{"contentItems": [{"type": "inputText", "text":
"crow-4217"}], "success": true}`, and the agent's reply ended with
`crow-4217`. So the daemon's tools reach a Codex thread with no bridge and
no approval of Codex's own; the daemon's gate is where it runs them.

### A5: the account's features and the first turn's wait

Does not hold. `experimentalFeature/list` names `apps`, `plugins`, and
`remote_plugin`, each `stable`, enabled, and enabled by default; a Codex
started with `--disable apps --disable plugins --disable remote_plugin`
lists all three as disabled. Ten new threads, one first turn each ("Reply
with the single word ok, and use no tool."), alternated between a Codex with
the three features on and one with them off, each turn sent at once after
its `thread/start`:

| Features | From `turn/start` to the first request, median of five | Values |
|----------|-------------------------------------------------------|--------|
| on | 1,058 ms | 1,043, 1,009, 2,022, 1,058, 1,105 |
| off | 1,229 ms | 1,296, 2,017, 1,027, 1,083, 1,229 |

Turning the features off does not shorten the first turn. Codex's log shows
where the time goes (a turn with them off, 1,083 ms, from the thread's
start): the WebSocket of the startup prewarm connects in 310 ms and the
prewarm's request ends near 620 ms, which the turn waits for before its
first step; then the first `world_state.build` of the turn takes 452 ms with
no row in between; then the request leaves. Read from the same log rows
after the run, the first `world_state.build` took a median of 377 ms with
the features on (493, 371, 394, 356, 377) and 485 ms with them off (485,
1,387, 411, 452, 681), against 3 ms in each later turn.

So the residual of a first message is the first `world_state.build` of a
thread, about 0.4 seconds, plus the prewarm when the message comes before it
ended; the account's features are not its cause. Turning them off stays the
recommendation of Open Question 1 for the reason it gives (a bot must not
reach its owner's ChatGPT connectors), not for latency.

### The waits of first and later turns

Over the 12 first turns of the run (A2, A5, A6), from `turn/start` to the
first request: a median of 1,167 ms (1,758, 1,043, 1,296, 1,009, 2,017,
2,022, 1,027, 1,058, 1,083, 1,105, 1,229, 1,554). Two later turns of the A6
thread: 23 and 26 ms. A first turn sent 15 seconds after its thread started
finds the prewarm ended, so the warm start of `Actor::warm` removes the
prewarm's part; the first `world_state.build` stays.

### How US-002 was run

On 2026-12-03, with the versions above, on the product owner's go-ahead in
the session that implemented EP-001: 14 prompts on the daemon's ChatGPT
sign-in (one for A2, ten for A5, one for A6, two later turns), none of which
failed.

```sh
CROWBOT_REAL_PROVIDERS=~/.local/share/crowbot CROWBOT_CONTRACT_PROMPTS=1 \
  cargo test -p crowbotd --test daemon codex_contract_with_prompts -- --ignored --nocapture
```

The test now prints, for the first and the later turns, the time from
`turn/start` to the first request, to the turn's first step (the end of the
prewarm it waited for), and the first `world_state.build` (`request_wait`);
the last two figures above were read from the log of this run with those
definitions. A turn that does not complete is printed as failed with its
error.

## The native Codex host (EP-004 of the provider hosts PRD)

Since EP-004, ChatGPT runs on one `codex app-server` per host generation,
spoken to natively (`provider/codex/app_server.rs`, `app_server/thread.rs`),
and `codex-acp` no longer runs. What the daemon does with the findings
above:

- **Approvals.** Each thread starts and resumes, and each turn starts, with
  the values of the bot's level at that moment (US-011 of the autonomy PRD):
  on Full access `approvalPolicy` `untrusted`, `approvalsReviewer` `user`,
  the sandbox `danger-full-access` (`sandboxPolicy` `dangerFullAccess` on
  `turn/start`); on Ask first `on-request`, `user`, the sandbox `read-only`
  (`readOnly` with no network on `turn/start`). A thread whose answer, or a
  `thread/settings/updated`, names other values than the thread last sent
  fails its turn by the values it reports and is unsubscribed; no tool runs.
  A level changed between two turns reaches the next `turn/start`, and the
  `thread/settings/updated` Codex then sends is expected. The daemon answers
  `accept`, `decline` (even where the request lists only `cancel`, see
  "Codex under the Full access pair"), or `cancel`, and a permission
  request with what was asked (allowed) or nothing (declined), always with
  scope `turn`; never `acceptForSession`, scope `session`, or an amendment
  of Codex's policy. A stop sends `turn/interrupt` before it answers the
  waiting requests with `cancel`. A command approval's
  `additionalPermissions` writes are read as an edit of those files for the
  floors (as the ACP path read the locations codex-acp gave them), a
  network approval names its host to the person, and one whose
  `availableDecisions` hold no `accept` is declined as `NoAllowOnce`.
- **Questions with no allow-once answer.** `item/tool/requestUserInput`
  gets `{"answers": {}}` (the protocol has no `cancel` value, which the PRD
  named) and an elicitation `decline`; each is recorded as `NoAllowOnce`.
  `account/chatgptAuthTokens/refresh` and `attestation/generate` get an
  error: the daemon holds no token. The legacy requests are denied, and an
  unknown one gets `-32601`.
- **Daemon tools** reach Codex as the thread's `dynamicTools`, the same
  list and schemas `tools/list` gives for the session's kind, and each
  `item/tool/call` runs in the daemon for the thread's bot and conversation,
  with no `--mcp-bridge` process. A thread that `codex-acp` opened and that
  resumes natively (A9) carries no dynamic tools: Codex keeps those of the
  thread's start.
- **Skills.** The home's `config.toml` turns off the user's skills
  (`.agents/skills` of the home, `/etc/codex/skills`); each thread's
  `config` turns off those of its bot's folder up to its repository's root
  (A1). So a new bot or a new `SKILL.md` in a bot's folder starts no new
  host, whose generation hashes the home's files.
- **Models** come from `model/list`. A bot's model the list does not hold
  runs on the default with a `ModelUnavailable` event, read before
  `thread/start`, since Codex accepts any model there.
- **Sign-in.** `account/login/start` with type `chatgpt` gives the page,
  which the daemon passes to the clients (Codex opens no browser for it);
  `account/login/completed` ends it, and an `account/updated` with no
  `authMode` shows the provider signed out on every client and retires the
  host.
- **Runtime.** The pinned runtime is the npm package of Codex for the
  platform alone (`runtime/pins.rs`), started with `app-server`; Bun and the
  adapter are gone, and an older runtime folder is left on disk unrun. An
  executable a person sets for ChatGPT must answer `app-server --help`.
- **The thread's context before the first message** (US-019). A new
  thread's `developerInstructions` hold the bot's instructions alone; the
  sections of the system prompt frozen for the session (core memory, the
  skills index) follow at once as one developer message of
  `thread/inject_items`, before the session reports itself started, so a
  warm start leaves the thread's first `world_state.build` behind it (see
  "Codex: the thread's context before the first message" below). A
  resumed thread holds them already and gets nothing; a session with no
  section (a delegated one of a bot with no memory) injects nothing; an
  error answer fails the turn with Codex's message and unsubscribes the
  thread. The start log times it as the phase `thread/inject_items`, after
  `session/new`.
- **Tests.** A debug daemon takes `--codex-server <command json>`, the
  scripted server `examples/fake_codex_server.rs`; a release build refuses
  the flag. With `--agent` and no `--codex-server`, ChatGPT runs the agent
  over ACP with the adapter's profile.
- **Apps and plugins** (US-016, Open Question 1 of the provider hosts PRD,
  off until the product owner decides otherwise). A host starts as
  `codex app-server --disable apps --disable plugins --disable
  remote_plugin` (`codex::DISABLED_FEATURES`): those features hand a bot
  its owner's ChatGPT connectors, and sync plugins whose skills would reach
  every thread of a host (A1 above). The ignored probe
  `codex_contract::codex_host_features_off` (no prompt) started such a host
  on 2026-12-04 with Codex 0.166.0 and opened a thread: Codex's log names no
  MCP server started for it, no `codex_apps` row and no `plugin-runtime`
  row, where the threads of US-001, started with the features on, logged
  `start_server_task{server_name=codex_apps}`. A name the pinned Codex does
  not know ends it at once with exit status 1 and `Error: Unknown feature
  flag: crowbot_no_such_feature`, which a host's start reports as its
  failure (the end of Codex's standard error), so a pin bump that renames a
  feature fails every ChatGPT turn by that error instead of turning a
  feature back on.

## The first message against a live one (US-017 of the provider hosts PRD)

The ignored test `session_start::real_first_message_against_live` decides
the latency goal of the provider hosts PRD (version 1.1). For each
signed-in provider it creates a bot, runs one turn in its conversation (the
first live session), then alternates pairs: a new conversation of the bot,
opened, and sent "Who is Zoé? Answer in a few words from what you know,
without any tool." 15 seconds later; then the same message to a live
session, the conversation the pair before opened, whose session has had
one turn. A live session asked the same question twenty times stops
thinking before its answer, which Claude's record cannot time (below). Each side is timed from the message to its first agent event as
the client sees it, any approval declined, and its provider's own wait,
from its model request to its first output, is read in the provider's
record of that turn (the session id from the test daemon's
`provider_sessions`):

- **ChatGPT**: Codex's log, `logs_2.sqlite` of the daemon's Codex home: the
  first row of the thread with `stream_responses_websocket` and
  `websocket.warmup=false` (the turn's request, not the startup prewarm),
  then its first `Output item` row.
- **Grok**: the session's `events.jsonl` under `sessions/` of the daemon's
  Grok home: the phase `waiting_for_model`, then `first_token`.
- **Claude**: the session's transcript, `projects/*/<session>.jsonl` of
  `CLAUDE_CONFIG_DIR` or `~/.claude`: the `api-request` entry, then the
  first `assistant` entry. The transcript writes an entry when its block
  ends. A thinking block, which comes first in most turns, holds no text
  (`thinkingDisplay` `updates`) and shows the client nothing, so its end is
  when the visible text starts. A turn whose first block is text has no
  time for its start in any record of Claude Code on this computer (no
  debug log is written): its side is unmeasured, left out of the figures
  and not counted as failed, and a round goes on until it holds 20
  measured pairs, 120 pairs sent at most. This departs from US-017 of the
  PRD, under which such a side fails its pair: about a third of the live
  sides start with text, so a run would always fail.

A side whose record holds no such pair of times fails its pair. The side's
local overhead is its first event less its provider's wait. The test prints,
for both sides, the medians of the first event, of the provider's wait, and
of the local overhead, the 95% percentile bootstrap interval of the
difference of the local overheads' medians (10,000 resamples of the pairs,
a fixed seed), and the end-to-end ratio of the first-event medians with its
interval. The target is an upper bound of the difference's interval of at
most 100 ms. An interval wholly below or above 100 ms decides it whatever
its width; one that holds 100 ms and is wider than 100 ms adds 20 measured
pairs, up to 60, after which it decides nothing (A3). A pair whose side failed is
printed and left out; more than 2 failed pairs fail the test, and so does a
new conversation that did not start its session ahead in a running host
(its start line `ready ahead`, `host reused`), since such a pair would not
measure what the goal names.

```sh
CROWBOT_REAL_PROVIDERS=~/.local/share/crowbot CROWBOT_REAL_PROVIDER=codex \
  cargo test --release -p crowbotd --test daemon real_first_message_against_live -- --ignored --nocapture
```

Each run sends at least 41 prompts per provider on the user's own sign-in,
so it runs only on the product owner's go-ahead. Run each provider in
its own invocation: a run of the three in one daemon keeps every Claude
session it opened live (one Claude CLI each, 73 in the run below), which
loads the computer during the providers that follow.

Runs of 2026-12-04, after US-019, on the product owner's go-ahead, release
build, Fedora 45 (x86_64), Codex 0.166.0, Grok 1.0.77, `claude-agent-acp`
0.107.0. Medians in milliseconds, a first message against a live one; the
difference is that of the local overheads' medians, with its 95%
interval:

| Provider | Pairs sent, measured | First event | Provider's wait | Local overhead | Difference | End-to-end ratio | Started ahead in a running host | Target |
|----------|----------------------|-------------|-----------------|----------------|------------|------------------|----------------------------------|--------|
| ChatGPT | 20, 20 | 1,244 against 1,172 | 1,168 against 1,046 | 41 against 73 | -32 [-64, 42] | 1.061 [0.857, 1.836] | 20 of 20 | met |
| Claude | 73, 20 (53 unmeasured) | 1,114 against 1,208 | 935 against 1,188 | 70 against 22 | 48 [40, 64] | 0.922 [0.782, 1.017] | 73 of 73 | met |
| Grok, after Claude in one run | 40, 40 | 2,434 against 2,234 | 2,188 against 2,118 | 170 against 77 | 93 [46, 142] | 1.090 [0.971, 1.245] | 40 of 40 | missed |
| Grok alone | 20, 20 | 2,305 against 2,231 | 2,180 against 2,166 | 112 against 61 | 52 [45, 55] | 1.033 [0.889, 1.301] | 20 of 20 | met |

Claude, ChatGPT, and the first Grok row come from one invocation over the
three providers, in that order; no pair failed. Grok's first 19 pairs ran
while the 73 Claude CLIs of that run were alive: local overheads of up to
2.3 seconds on both sides (pair 9: 2,330 against 4,416 ms), where its later
pairs held 105 against 60 ms. ChatGPT ran under the same load and met the
target. The second Grok row is Grok alone, with the same code.

Earlier the same day, with a single live session for every pair (before
the live session moved from pair to pair), ChatGPT alone gave a difference
of 3 ms [-2, 17] (local overheads 20 against 17 ms) and Grok alone 46 ms
[44, 56] (107 against 61 ms), 20 pairs each, both met. Claude could not be
measured that way: after a few turns its live session answered with text
first, 67 of 71 pairs unmeasured.

On every provider what is left of a first message's extra time is the
provider's own server: its first request of a session waits longer (Codex
reads none of its prompt from the cache on a thread's first request,
"Where a first message's time goes" below). The local part, what the daemon
and the provider's program add on this computer, is within the target.
Claude's local overhead of a first message, 70 against 22 ms, holds the
part that the decomposition below could not locate.

The run below measured version 1.0's goal, a ratio of medians at most
1.10, before US-019.

Run on 2026-12-04, on the product owner's go-ahead, release build, Fedora 45
(x86_64), Codex 0.166.0, Grok 1.0.77, `claude-agent-acp` 0.107.0 (installed
by the daemon at the run's first turn, on the user's own Claude sign-in). In
each run the interval stayed wider than 0.20, so each ran its 60 pairs; no
pair failed. Times from the message to the first agent event, as the client
saw them, in milliseconds:

| Provider | Median, new conversation | Median, live session | Ratio | 95% interval | Started ahead in a running host | Target |
|----------|--------------------------|----------------------|-------|--------------|----------------------------------|--------|
| ChatGPT | 1,555 | 945 | 1.646 | [1.550, 1.804] | not counted (see below) | missed |
| Grok | 2,302 | 1,739 | 1.323 | [1.167, 1.408] | 60 of 60 | missed |
| Claude | 1,040 | 737 | 1.411 | [1.289, 1.568] | 60 of 60 | missed |

The ChatGPT run came before the test counted the starts ahead, so it does
not prove them; its interval was printed as undecided under A3's wording
and is a miss by the rule above. Two of its new sides took 12.4 and 13.5
seconds, which the medians leave aside.

Against the figures before the hosts ("After EP-011" above, and the
Grok table), both sides got faster: ChatGPT's first message went from 1,778
to 1,555 ms and its live message from 1,550 to 945 ms; Grok's from 2,386 to
2,302 ms (before the warm start) and from 2,032 to 1,739 ms. What is left of
a first message is the provider's own first turn of a session, after the
message reaches it: for Codex, the thread's first `world_state.build`
(A5 above, about 0.4 seconds), which no request before the message runs.
The ratio target is missed on each provider, and the decision goes back to
the product owner (Risks of the PRD).

### Where a first message's time goes (2026-12-04)

The same run, read from each provider's own record of its turns, splits
the gap between a new conversation's first message and a live session's
message into what runs on this computer before the model request and what
the provider's servers take after it (medians, 61 first turns against 60
later ones per provider):

| Provider | Gap seen by the client | Before the model request, first against later | Model request to first output, first against later | Provider's record |
|----------|------------------------|-----------------------------------------------|-----------------------------------------------------|-------------------|
| ChatGPT | 610 ms | `world_state.build` 410 against 6 ms | 1,033 against 846 ms | `logs_2.sqlite` of the Codex home |
| Grok | 563 ms | 129 against 52 ms | 2,112 against 1,640 ms | each session's `events.jsonl` (`turn_started`, `waiting_for_model`, `first_token`) |
| Claude | 303 ms | 61 against 15 ms | 940 against 762 ms | the session transcript in the Claude config folder (`queue-operation`, `api-request`, the first `assistant` entry) |

The provider's prompt cache explains ChatGPT's server part and not the
others': each ChatGPT first turn read 0 of its 17,796 input tokens from the
cache and each later one 18,816 of 18,984 (the rollouts' `token_count`),
since Codex keys a thread's cache by its own id (`session.rs`, a fork only
shares its parent's key when ephemeral); Claude's first requests read 24,572
tokens from the cache and wrote none; Grok's read 10,496 of 14,877, and its
sessions share one HTTP/2 client per process, so its first-request wait is
the server's. No client request fills a provider's server state without a
model call. The daemon's own part is a few writes to the database
(`store_session`, the title), and the checkpoint before the prompt reads a
folder the live session already recorded.

### Codex: the thread's context before the first message

`thread/inject_items` (Codex 0.166.0, experimental schema) appends raw
Responses items to a thread's history; sent before the first turn, it builds
the thread's initial context then (`step_context.capture`, then
`world_state.build` under `record_context_updates_and_set_reference_context_item`
in Codex's log). The ignored probe
`codex_contract::codex_inject_ahead_of_the_first_turn` ran on 2026-12-04
against the daemon's Codex home, started with the host's `--disable`
arguments and a mock model provider on this computer, so no prompt reached
OpenAI. Five new threads alternated with five that got one developer item
2 seconds after `thread/start`; each turn went 5 seconds after
`thread/start`:

| Thread | First `world_state.build` of the first turn | The turn, from `turn/start` to its end on the mock |
|--------|---------------------------------------------|----------------------------------------------------|
| started only | 414 ms (567, 341, 414, 357, 428) | 356 to 601 ms |
| one item injected first | 0 ms (1, 0, 0, 0, 0) | 14 to 19 ms |

`thread/inject_items` answered in 350 to 911 ms (median 407): the cost moves
there, ahead of the message. The injected item reached the model's request
in each of the five turns. A thread kept on disk with an injected item and
no turn resumed in another Codex process (`thread/resume`, 0 turns), where a
thread with no item and no turn is refused.

Since US-019 the daemon does this for every new thread (above, "The native
Codex host"), and the probe asserts A10 of the provider hosts PRD: each
first `world_state.build` after an inject under 50 ms, and the item in the
model's request of every such turn. Rerun on 2026-12-04 after the change,
with the same setup: started only, 443 ms (819, 443, 356, 487, 414); one
item injected first, 0 ms (0, 0, 0, 0, 0); `thread/inject_items` answered
in 381 to 725 ms (median 575); the item reached the model in 5 of 5 turns;
the injected thread with no turn resumed in another process, 0 turns. It
reruns at each bump of the Codex pin:

```sh
CROWBOT_REAL_PROVIDERS=~/.local/share/crowbot \
  cargo test -p crowbotd --test daemon codex_inject_ahead_of_the_first_turn -- --ignored --nocapture
```

## Codex under the Full access pair (US-010 of the autonomy PRD)

Measured on 2026-12-05 with the pinned Codex 0.166.0
(`codex_contract::codex_full_access_pair`, ignored by default). The probe
starts `codex app-server` with `--disable` as a host is started, a scratch
`CODEX_HOME` (no sign-in, no config, no exec-policy rule), and the mock
model provider of `codex_contract.rs`, scripted to call `exec_command` (the
shell tool the pinned Codex lists; it lists no `apply_patch` tool for a
model of a custom provider, so a patch goes as `apply_patch <<'EOF'` through
`exec_command`, which Codex intercepts as a patch) or a dynamic tool. No
prompt reaches a provider. The Full access pair is TD7 of
`tasks/prd-crow-bot-autonomy-by-default.md`: `sandbox`
`danger-full-access` and `approvalPolicy` `untrusted` in `thread/start` and
`thread/resume`, `sandboxPolicy` `{"type":"dangerFullAccess"}` in
`turn/start`, reviewer `user` everywhere.

| Step | Result |
|------|--------|
| `thread/start` with the pair | echoes `approvalPolicy` `untrusted`, `approvalsReviewer` `user`, `sandbox` `{"type":"dangerFullAccess"}` (an object, not the string sent) |
| `ls` | `item/commandExecution/requestApproval` comes after `item/started` and before the command completes (A1) |
| a patch | `item/fileChange/requestApproval` before the file is written; accepted, the file exists (A1) |
| a dynamic tool | `item/tool/call` with no approval request before it (A2) |
| an accepted write outside the thread's folder | the file exists (A3) |
| an accepted `bash -c 'echo probe > /dev/tcp/127.0.0.1/<port>'` | the probe's listener got the connection (A3) |
| a command answered `decline` | not run; the item ends `declined` and the turn completes |
| a command answered `cancel` | not run; the turn ends `interrupted` |
| `ls` under today's pair (`read-only`, `on-request`), the baseline | runs in the sandbox with no request |
| a thread started on Ask first, a `turn/start` with the Full access values, then `ls` and an outside write | `thread/settings/updated` with `untrusted`, `user`, `{"type":"dangerFullAccess"}` comes first; both commands ask; the accepted write exists (A4) |
| a thread started on Full access, a `turn/start` with the Ask first values, then an outside write | `thread/settings/updated` with `on-request`, `user`, `readOnly` with no network; no request; the command runs in the sandbox and fails with `read-only file system` (A4) |
| a thread started on Ask first, unsubscribed, resumed in another process with the Full access values | echoes `untrusted`, `user`, `{"type":"dangerFullAccess"}`; its next turn's outside write asks and, accepted, exists (A4) |

A1 to A4 of the autonomy PRD hold. One more fact shapes US-011: under
`untrusted`, a command request lists `availableDecisions` `accept`,
`acceptWithExecpolicyAmendment`, and `cancel`, never `decline` (Codex's
`default_available_decisions`, in `protocol/src/approvals.rs`, lists no
`decline` in any case). `cancel` ends the whole turn,
so answering a refusal with the listed value would stop a Full access bot at
each floor or refuse rule. The pinned Codex applies an unlisted `decline`,
so the daemon answers a refused command request with `decline` whatever the
list holds, and the probe asserts that the turn goes on. The test reruns at
each bump of the Codex pin:

```sh
CROWBOT_REAL_PROVIDERS=~/.local/share/crowbot \
  cargo test -p crowbotd --test daemon codex_full_access_pair -- --ignored --nocapture
```
