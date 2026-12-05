//! One conversation's session as a thread of the Codex host: `thread/start`
//! or `thread/resume` with the bot's settings and the values of its level
//! (TD7 of the autonomy PRD), a `turn/start` per message, Codex's items as the daemon's events,
//! and Codex's requests to act as the daemon's approval requests (TD6, TD7)
//! or as calls of its dynamic tools (TD4).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crowbot_protocol::{
    APPROVAL_TARGET_BYTES, Event, PermissionLevel, TOOL_INPUT_BYTES, TOOL_OUTPUT_BYTES, ToolKind,
    ToolStatus, TurnEnd, cut_text,
};
use serde_json::{Map, Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;

use super::{INVALID_REQUEST, Live, METHOD_NOT_FOUND, RpcError, lock, offer_of};
use crate::approval::Request;
use crate::mcp::{CallEnd, ToolSession};
use crate::provider::acp::{
    AgentEvent, ApprovalAnswer, SessionCommand, SessionConfig, SessionFailure,
};
use crate::provider::skill_roots;
use crate::provider::start_clock::{Phase, StartClock};
use crate::tools::Registry;

/// The reviewer of every level: the requests come to the daemon, never to
/// Codex's own reviewer.
const APPROVALS_REVIEWER: &str = "user";

/// The approval policy of a level (TD7 of
/// `tasks/prd-crow-bot-autonomy-by-default.md`). On Full access `untrusted`
/// sends every command and every patch to the daemon, which allows each
/// one at once after the floors; on Ask first `on-request` lets a command
/// run in the read-only sandbox with no request, so only what leaves it
/// waits for a person (`docs/harness-providers.md`, "Codex under the Full
/// access pair").
fn approval_policy(level: PermissionLevel) -> &'static str {
    match level {
        PermissionLevel::FullAccess => "untrusted",
        PermissionLevel::AskFirst => "on-request",
    }
}

/// The sandbox of a level, as `thread/start` and `thread/resume` take it:
/// none on Full access, where the daemon's floors read every command; on
/// Ask first a command reads and writes nothing, with no network.
fn sandbox_mode(level: PermissionLevel) -> &'static str {
    match level {
        PermissionLevel::FullAccess => "danger-full-access",
        PermissionLevel::AskFirst => "read-only",
    }
}

/// The sandbox of a level, as `turn/start` takes it.
fn sandbox_policy(level: PermissionLevel) -> Value {
    match level {
        PermissionLevel::FullAccess => json!({ "type": "dangerFullAccess" }),
        PermissionLevel::AskFirst => json!({ "type": "readOnly", "networkAccess": false }),
    }
}

/// The sandbox of a level in a person's words, for a mismatch's message.
fn sandbox_words(level: PermissionLevel) -> &'static str {
    match level {
        PermissionLevel::FullAccess => "full-access",
        PermissionLevel::AskFirst => "read-only",
    }
}

/// The values of a level, as `thread/start` and `thread/resume` take them.
fn level_values(params: &mut Map<String, Value>, level: PermissionLevel) {
    params.insert("sandbox".to_owned(), json!(sandbox_mode(level)));
    params.insert("approvalPolicy".to_owned(), json!(approval_policy(level)));
    params.insert("approvalsReviewer".to_owned(), json!(APPROVALS_REVIEWER));
}

/// The values of a level, as `turn/start` takes them.
fn turn_values(params: &mut Map<String, Value>, level: PermissionLevel) {
    params.insert("approvalPolicy".to_owned(), json!(approval_policy(level)));
    params.insert("approvalsReviewer".to_owned(), json!(APPROVALS_REVIEWER));
    params.insert("sandboxPolicy".to_owned(), sandbox_policy(level));
}

/// Whether a sandbox Codex reports is the one of `level`: a string as
/// `thread/start` takes it, or an object as `turn/start` takes it (the
/// pinned Codex echoes the object for both).
fn kept_sandbox(sandbox: Option<&Value>, level: PermissionLevel) -> bool {
    let Some(sandbox) = sandbox else {
        return false;
    };
    let kind = sandbox.get("type").and_then(Value::as_str);
    match level {
        PermissionLevel::FullAccess => {
            sandbox.as_str() == Some("danger-full-access") || kind == Some("dangerFullAccess")
        }
        PermissionLevel::AskFirst => {
            sandbox.as_str() == Some("read-only")
                || (kind == Some("readOnly")
                    && !sandbox
                        .get("networkAccess")
                        .and_then(Value::as_bool)
                        .unwrap_or(false))
        }
    }
}

/// The values Codex reports for a thread when they are not those of
/// `level`, the level of the values the thread last sent: the answer to
/// `thread/start` or `thread/resume` (`sandbox`), or a
/// `thread/settings/updated` (`sandboxPolicy`).
fn left_values(reported: &Value, sandbox_key: &str, level: PermissionLevel) -> Option<String> {
    let policy = reported.get("approvalPolicy");
    let reviewer = reported.get("approvalsReviewer");
    let sandbox = reported.get(sandbox_key);
    let kept = policy.and_then(Value::as_str) == Some(approval_policy(level))
        && reviewer.and_then(Value::as_str) == Some(APPROVALS_REVIEWER)
        && kept_sandbox(sandbox, level);
    (!kept).then(|| {
        let shown =
            |value: Option<&Value>| value.map_or_else(|| "none".to_owned(), Value::to_string);
        format!(
            "approval policy {}, reviewer {}, sandbox {}",
            shown(policy),
            shown(reviewer),
            shown(sandbox)
        )
    })
}

/// The failure of a thread that left the values of `level`: before any
/// turn (`opened`), or during one, which is stopped.
fn left_error(name: &str, values: &str, level: PermissionLevel, opened: bool) -> SessionFailure {
    let end = if opened {
        "No tool was run."
    } else {
        "The turn was stopped."
    };
    SessionFailure::plain(format!(
        "{name} runs with {values} instead of the approval policy `{}`, the reviewer `{APPROVALS_REVIEWER}`, and the {} sandbox, so Crow Bot would not receive its approval requests. {end}",
        approval_policy(level),
        sandbox_words(level)
    ))
}

/// The threads of a host, by Codex's id.
#[derive(Default)]
pub struct Routes(Mutex<HashMap<String, Arc<Route>>>);

impl Routes {
    /// The route of the thread a message names.
    pub(super) fn of(&self, params: &Value) -> Option<Arc<Route>> {
        let id = params
            .get("threadId")
            .or_else(|| params.get("conversationId"))
            .and_then(Value::as_str)?;
        lock(&self.0).get(id).cloned()
    }

    fn insert(&self, id: &str, route: &Arc<Route>) {
        lock(&self.0).insert(id.to_owned(), route.clone());
    }

    /// Forgets the thread when `route` is still its own: a later start of
    /// the same thread took it over otherwise.
    fn remove(&self, id: &str, route: &Arc<Route>) -> bool {
        let mut routes = lock(&self.0);
        let owned = routes.get(id).is_some_and(|held| Arc::ptr_eq(held, route));
        if owned {
            routes.remove(id);
        }
        owned
    }
}

/// What the session's loop reads of its thread.
enum Notice {
    TurnCompleted(Value),
    Settings(Value),
    Tokens(Value),
}

/// What an item said before a request about it.
#[derive(Default)]
struct Item {
    command: Option<String>,
    paths: Vec<String>,
    printed: String,
    /// An agent message whose text came in deltas.
    streamed: bool,
}

/// Where the notifications and the requests of one thread go.
pub struct Route {
    events: UnboundedSender<AgentEvent>,
    notices: UnboundedSender<Notice>,
    registry: Arc<Registry>,
    tools: Option<Arc<ToolSession>>,
    clock: StartClock,
    items: Mutex<HashMap<String, Item>>,
}

fn cut(mut text: String, bytes: usize) -> String {
    cut_text(&mut text, bytes);
    text
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// The paths of a file change, as Codex names them.
fn change_paths(item: &Value) -> Vec<String> {
    item.get("changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|change| {
            let path = text(change, "path")?;
            let moved = change
                .get("kind")
                .and_then(|kind| text(kind, "move_path"))
                .filter(|moved| !moved.is_empty());
            Some([Some(path.to_owned()), moved.map(str::to_owned)])
        })
        .flatten()
        .flatten()
        .filter(|path| !path.is_empty())
        .collect()
}

fn item_status(status: Option<&str>) -> Option<ToolStatus> {
    match status? {
        "inProgress" => Some(ToolStatus::InProgress),
        "completed" => Some(ToolStatus::Completed),
        "failed" | "declined" => Some(ToolStatus::Failed),
        _ => None,
    }
}

impl Route {
    fn emit(&self, event: Event) {
        self.clock.agent_event();
        self.events.send(AgentEvent::Event(event)).ok();
    }

    pub(super) fn notify(&self, method: &str, params: Value) {
        match method {
            "item/agentMessage/delta" => {
                if let Some(id) = text(&params, "itemId") {
                    lock(&self.items).entry(id.to_owned()).or_default().streamed = true;
                }
                if let Some(delta) = text(&params, "delta").filter(|delta| !delta.is_empty()) {
                    self.emit(Event::MessageText(delta.to_owned()));
                }
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                if let Some(delta) = text(&params, "delta").filter(|delta| !delta.is_empty()) {
                    self.emit(Event::ThoughtText(delta.to_owned()));
                }
            }
            "item/commandExecution/outputDelta" => {
                let (Some(id), Some(delta)) = (text(&params, "itemId"), text(&params, "delta"))
                else {
                    return;
                };
                let mut items = lock(&self.items);
                let printed = &mut items.entry(id.to_owned()).or_default().printed;
                // Past the limit nothing more is kept, as the cut keeps the start.
                if printed.len() <= TOOL_OUTPUT_BYTES {
                    printed.push_str(delta);
                }
            }
            "item/started" => {
                if let Some(item) = params.get("item") {
                    self.started(item);
                }
            }
            "item/completed" => {
                if let Some(item) = params.get("item") {
                    self.completed(item);
                }
            }
            "turn/completed" => {
                self.notices.send(Notice::TurnCompleted(params)).ok();
            }
            "thread/settings/updated" => {
                self.notices.send(Notice::Settings(params)).ok();
            }
            "thread/tokenUsage/updated" => {
                let usage = params.get("tokenUsage").cloned().unwrap_or(Value::Null);
                let used = usage
                    .get("last")
                    .and_then(|last| last.get("totalTokens"))
                    .and_then(Value::as_u64);
                let size = usage.get("modelContextWindow").and_then(Value::as_u64);
                if let (Some(used), Some(size)) = (used, size.filter(|size| *size > 0)) {
                    self.events
                        .send(AgentEvent::Usage {
                            used,
                            size,
                            cost: None,
                        })
                        .ok();
                }
                self.notices.send(Notice::Tokens(usage)).ok();
            }
            _ => {}
        }
    }

    /// The tool call an item starts, as the daemon records it.
    fn started(&self, item: &Value) {
        let Some(id) = text(item, "id") else {
            return;
        };
        let status = item_status(text(item, "status")).or(Some(ToolStatus::InProgress));
        let event = match text(item, "type").unwrap_or_default() {
            "commandExecution" => {
                let command = text(item, "command").unwrap_or_default().to_owned();
                lock(&self.items).entry(id.to_owned()).or_default().command = Some(command.clone());
                Event::ToolCallStarted {
                    id: id.to_owned(),
                    title: cut(command.clone(), TOOL_INPUT_BYTES),
                    status,
                    kind: Some(ToolKind::Execute),
                    input: Some(cut(command, TOOL_INPUT_BYTES)),
                    effect: None,
                }
            }
            "fileChange" => {
                let paths = change_paths(item);
                lock(&self.items).entry(id.to_owned()).or_default().paths = paths.clone();
                let all_deleted =
                    item.get("changes")
                        .and_then(Value::as_array)
                        .is_some_and(|changes| {
                            !changes.is_empty()
                                && changes.iter().all(|change| {
                                    change.get("kind").and_then(|kind| text(kind, "type"))
                                        == Some("delete")
                                })
                        });
                Event::ToolCallStarted {
                    id: id.to_owned(),
                    title: cut(format!("Edit {}", paths.join(", ")), TOOL_INPUT_BYTES),
                    status,
                    kind: Some(if all_deleted {
                        ToolKind::Delete
                    } else {
                        ToolKind::Edit
                    }),
                    input: (!paths.is_empty()).then(|| cut(paths.join("\n"), TOOL_INPUT_BYTES)),
                    effect: None,
                }
            }
            "dynamicToolCall" => {
                let tool = text(item, "tool").unwrap_or_default().to_owned();
                Event::ToolCallStarted {
                    id: id.to_owned(),
                    title: tool.clone(),
                    status,
                    kind: Some(ToolKind::Other),
                    input: item
                        .get("arguments")
                        .filter(|arguments| !arguments.is_null())
                        .map(|arguments| cut(arguments.to_string(), TOOL_INPUT_BYTES)),
                    effect: self.registry.effect(&tool),
                }
            }
            "mcpToolCall" => Event::ToolCallStarted {
                id: id.to_owned(),
                title: format!(
                    "{}.{}",
                    text(item, "server").unwrap_or_default(),
                    text(item, "tool").unwrap_or_default()
                ),
                status,
                kind: Some(ToolKind::Other),
                input: item
                    .get("arguments")
                    .filter(|arguments| !arguments.is_null())
                    .map(|arguments| cut(arguments.to_string(), TOOL_INPUT_BYTES)),
                effect: None,
            },
            "webSearch" => Event::ToolCallStarted {
                id: id.to_owned(),
                title: "Web search".to_owned(),
                status,
                kind: Some(ToolKind::Fetch),
                input: text(item, "query").map(|query| cut(query.to_owned(), TOOL_INPUT_BYTES)),
                effect: None,
            },
            _ => return,
        };
        self.emit(event);
    }

    /// The end of a tool call an item started, or an agent message that
    /// came whole.
    fn completed(&self, item: &Value) {
        let Some(id) = text(item, "id") else {
            return;
        };
        let kind = text(item, "type").unwrap_or_default();
        if kind == "agentMessage" {
            let streamed = lock(&self.items)
                .remove(id)
                .is_some_and(|item| item.streamed);
            if let Some(message) = text(item, "text").filter(|text| !streamed && !text.is_empty()) {
                self.emit(Event::MessageText(message.to_owned()));
            }
            return;
        }
        let output = match kind {
            "commandExecution" => {
                let printed = lock(&self.items)
                    .remove(id)
                    .map(|item| item.printed)
                    .unwrap_or_default();
                text(item, "aggregatedOutput")
                    .map(str::to_owned)
                    .or_else(|| (!printed.is_empty()).then_some(printed))
            }
            "fileChange" => {
                lock(&self.items).remove(id);
                None
            }
            "dynamicToolCall" => {
                let shown: Vec<&str> = item
                    .get("contentItems")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|content| text(content, "text"))
                    .collect();
                (!shown.is_empty()).then(|| shown.join("\n"))
            }
            "mcpToolCall" => item
                .get("result")
                .filter(|result| !result.is_null())
                .or_else(|| item.get("error").filter(|error| !error.is_null()))
                .map(Value::to_string),
            "webSearch" => None,
            _ => return,
        };
        self.emit(Event::ToolCallUpdated {
            id: id.to_owned(),
            title: None,
            status: item_status(text(item, "status")).or(Some(ToolStatus::Completed)),
            kind: None,
            input: None,
            output: output
                .filter(|output| !output.is_empty())
                .map(|output| cut(output, TOOL_OUTPUT_BYTES)),
        });
    }

    /// Hands a request to act to the conversation, and returns the answer
    /// it gives.
    fn ask(
        &self,
        tool_call_id: String,
        title: String,
        request: Request,
    ) -> oneshot::Receiver<ApprovalAnswer> {
        self.clock.agent_event();
        let (reply, answer) = oneshot::channel();
        self.events
            .send(AgentEvent::ApprovalNeeded {
                tool_call_id,
                title: Some(title),
                request,
                reply,
            })
            .ok();
        answer
    }

    /// Records a request the daemon declined at once, since it offers no
    /// allow-once answer.
    fn refused(&self, tool_call_id: String, title: String) {
        self.clock.agent_event();
        self.events
            .send(AgentEvent::ApprovalRefused {
                tool_call_id,
                title: Some(title),
            })
            .ok();
    }

    fn command_of(&self, params: &Value) -> Option<String> {
        text(params, "command").map(str::to_owned).or_else(|| {
            let id = text(params, "itemId")?;
            lock(&self.items).get(id)?.command.clone()
        })
    }

    fn paths_of(&self, params: &Value) -> Vec<String> {
        let mut paths = text(params, "itemId")
            .and_then(|id| lock(&self.items).get(id).map(|item| item.paths.clone()))
            .unwrap_or_default();
        // A request to write under a root for the rest of the session names
        // that root: it is read as an edit of it.
        if let Some(root) = text(params, "grantRoot").filter(|root| !root.is_empty()) {
            paths.push(root.to_owned());
        }
        paths
    }
}

/// A request whose target is `target`, cut where the daemon cuts it.
fn request_of(target: Option<String>, command: bool, edits: Option<Vec<String>>) -> Request {
    match target {
        Some(mut target) => {
            let cut = cut_text(&mut target, APPROVAL_TARGET_BYTES);
            Request {
                target: Some(target),
                cut,
                command,
                folder: None,
                person: false,
                edits,
            }
        }
        None => Request {
            edits,
            ..Request::default()
        },
    }
}

/// The files a request to widen the sandbox would let a command write: an
/// edit of each, for the floors. A write the daemon cannot read as a path
/// (a pattern, a special folder) is an edit whose files it cannot read.
fn permission_writes(permissions: &Value) -> Option<Vec<String>> {
    let file_system = permissions
        .get("fileSystem")
        .filter(|value| !value.is_null())?;
    let mut paths: Vec<String> = file_system
        .get("write")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let mut unreadable = false;
    for entry in file_system
        .get("entries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if text(entry, "access") != Some("write") {
            continue;
        }
        let path = entry.get("path");
        match path.and_then(|path| text(path, "type")) {
            Some("path") => {
                if let Some(written) = path.and_then(|path| text(path, "path")) {
                    paths.push(written.to_owned());
                }
            }
            _ => unreadable = true,
        }
    }
    if unreadable {
        return Some(Vec::new());
    }
    (!paths.is_empty()).then_some(paths)
}

/// The title and the request of a command approval. `command` is the
/// command the request or its item names. What the command would write
/// beyond the sandbox (`additionalPermissions`) is read as an edit of those
/// files for the floors, as the ACP path read the locations codex-acp gave
/// them; a request for network access names its host to the person.
fn command_approval(params: &Value, command: Option<String>) -> (String, Request) {
    let network = params
        .get("networkApprovalContext")
        .filter(|context| !context.is_null())
        .map(|context| {
            format!(
                "{} network access to {}",
                text(context, "protocol").unwrap_or("network"),
                text(context, "host").unwrap_or("an unnamed host")
            )
        });
    let edits = params
        .get("additionalPermissions")
        .filter(|permissions| !permissions.is_null())
        .and_then(permission_writes);
    let title = match (&network, &command) {
        (Some(network), Some(command)) => format!("{command} ({network})"),
        (Some(network), None) => network.clone(),
        (None, Some(command)) => command.clone(),
        (None, None) => "Run a command".to_owned(),
    };
    (title, request_of(command, true, edits))
}

/// Whether a command approval offers `accept`: one that lists the
/// decisions it takes and leaves it out offers no allow-once answer.
fn offers_accept(params: &Value) -> bool {
    params
        .get("availableDecisions")
        .and_then(Value::as_array)
        .is_none_or(|decisions| {
            decisions
                .iter()
                .any(|decision| decision.as_str() == Some("accept"))
        })
}

/// `wanted` when the request lists it among its decisions (or lists none),
/// else `cancel`.
fn offered_or_cancel(params: &Value, wanted: &'static str) -> &'static str {
    let listed = params
        .get("availableDecisions")
        .and_then(Value::as_array)
        .is_none_or(|decisions| {
            decisions
                .iter()
                .any(|decision| decision.as_str() == Some(wanted))
        });
    if listed { wanted } else { "cancel" }
}

/// Answers a request Codex sent: by its thread's route, which hands a
/// request to act to the conversation; a request of a thread the host does
/// not hold runs nothing.
pub(super) fn request(live: &Arc<Live>, id: Value, method: &str, params: Value) {
    let rpc = live.rpc.clone();
    let route = live.routes.of(&params);
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            let Some(route) = route else {
                rpc.respond(&id, json!({ "decision": "cancel" }));
                return;
            };
            let item = text(&params, "itemId").unwrap_or_default().to_owned();
            let (title, request) = if method == "item/commandExecution/requestApproval" {
                let (title, request) = command_approval(&params, route.command_of(&params));
                if !offers_accept(&params) {
                    // A request that offers no allow-once answer is declined.
                    let decision = offered_or_cancel(&params, "decline");
                    rpc.respond(&id, json!({ "decision": decision }));
                    route.refused(item, cut(title, TOOL_INPUT_BYTES));
                    return;
                }
                (title, request)
            } else {
                let paths = route.paths_of(&params);
                let title = format!("Edit {}", paths.join(", "));
                (
                    title,
                    request_of(paths.first().cloned(), false, Some(paths)),
                )
            };
            let answer = route.ask(item, cut(title, TOOL_INPUT_BYTES), request);
            tokio::spawn(async move {
                let decision = match answer.await {
                    Ok(ApprovalAnswer::Allow) => "accept",
                    Ok(ApprovalAnswer::Cancel) => "cancel",
                    // `decline`, which a command request never lists, is
                    // applied and lets the turn go on; `cancel`, the only
                    // refusal it lists, would end the turn
                    // (`docs/harness-providers.md`, "Codex under the Full
                    // access pair").
                    Ok(ApprovalAnswer::Decline) | Err(_) => "decline",
                };
                rpc.respond(&id, json!({ "decision": decision }));
            });
        }
        "item/permissions/requestApproval" => {
            let none = json!({ "permissions": {}, "scope": "turn" });
            let Some(route) = route else {
                rpc.respond(&id, none);
                return;
            };
            let item = text(&params, "itemId").unwrap_or_default().to_owned();
            let permissions = params.get("permissions").cloned().unwrap_or(json!({}));
            let target = format!("Widen the sandbox for this turn: {permissions}");
            let request = request_of(Some(target), false, permission_writes(&permissions));
            let answer = route.ask(item, "Widen the sandbox for this turn".to_owned(), request);
            tokio::spawn(async move {
                // Never for the session: the next turn asks again.
                let granted = match answer.await {
                    Ok(ApprovalAnswer::Allow) => {
                        json!({ "permissions": permissions, "scope": "turn" })
                    }
                    _ => none,
                };
                rpc.respond(&id, granted);
            });
        }
        "item/tool/call" => {
            let Some(tools) = route.as_ref().and_then(|route| route.tools.clone()) else {
                rpc.respond_error(
                    &id,
                    INVALID_REQUEST,
                    "No session of Crow Bot holds this thread, so the tool did not run.",
                );
                return;
            };
            let name = text(&params, "tool").unwrap_or_default().to_owned();
            let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
            let call_id = text(&params, "callId").map(str::to_owned);
            tokio::spawn(async move {
                match tools.call(&name, arguments, call_id).await {
                    CallEnd::Done { text, failed } => rpc.respond(
                        &id,
                        json!({
                            "contentItems": [{ "type": "inputText", "text": text }],
                            "success": !failed,
                        }),
                    ),
                    CallEnd::Refused { code, message } => rpc.respond_error(&id, code, &message),
                }
            });
        }
        "item/tool/requestUserInput" => {
            // A question for a person offers no allow-once answer: none is
            // given, the protocol's way to answer nothing.
            rpc.respond(&id, json!({ "answers": {} }));
            if let Some(route) = route {
                let item = text(&params, "itemId").unwrap_or_default().to_owned();
                route.refused(item, "A question for a person".to_owned());
            }
        }
        "mcpServer/elicitation/request" => {
            rpc.respond(&id, json!({ "action": "decline" }));
            if let Some(route) = route {
                let server = text(&params, "serverName").unwrap_or("an MCP server");
                route.refused(format!("elicitation-{id}"), format!("Input for {server}"));
            }
        }
        "execCommandApproval" | "applyPatchApproval" => {
            // The legacy requests: the host uses the v2 ones.
            rpc.respond(
                &id,
                json!({ "decision": { "denied": {
                    "rejection": "Crow Bot answers only the approval requests of the v2 protocol."
                } } }),
            );
        }
        "account/chatgptAuthTokens/refresh" | "attestation/generate" => {
            rpc.respond_error(
                &id,
                INVALID_REQUEST,
                "Crow Bot holds no credential: Codex keeps its own sign-in.",
            );
        }
        _ => rpc.respond_error(
            &id,
            METHOD_NOT_FOUND,
            &format!("Crow Bot does not serve {method}."),
        ),
    }
}

/// A thread held by a session: dropping it forgets its route and, when the
/// session opened it, unsubscribes it, which the host's Codex keeps no
/// longer loaded for this client.
struct OpenThread {
    live: Arc<Live>,
    id: String,
    route: Arc<Route>,
    close: bool,
}

impl OpenThread {
    fn hold(live: &Arc<Live>, id: &str, route: &Arc<Route>) -> Self {
        live.routes.insert(id, route);
        Self {
            live: live.clone(),
            id: id.to_owned(),
            route: route.clone(),
            close: true,
        }
    }
}

impl Drop for OpenThread {
    fn drop(&mut self) {
        if self.live.routes.remove(&self.id, &self.route) && self.close && !self.live.has_ended() {
            self.live
                .rpc
                .request_detached("thread/unsubscribe", json!({ "threadId": self.id }));
        }
    }
}

/// The config a thread starts with: the bot's level, and each skill file of
/// the bot's folder turned off (A1: a thread's entries add to the home's).
fn thread_config(effort: Option<&str>, skill_files: &[PathBuf]) -> Value {
    let mut config = Map::new();
    if let Some(effort) = effort {
        config.insert("model_reasoning_effort".to_owned(), json!(effort));
    }
    let entries: Vec<Value> = skill_files
        .iter()
        .filter_map(|path| path.to_str())
        .map(|path| json!({ "path": path, "enabled": false }))
        .collect();
    if !entries.is_empty() {
        config.insert("skills".to_owned(), json!({ "config": entries }));
    }
    Value::Object(config)
}

/// The tokens a turn spent, from the thread's running totals.
#[derive(Default)]
struct Tokens {
    /// The thread's totals when the turn started, once known.
    before: Option<(u64, u64, u64)>,
    now: Option<(u64, u64, u64)>,
}

fn totals(breakdown: Option<&Value>) -> Option<(u64, u64, u64)> {
    let breakdown = breakdown?;
    let field = |key: &str| breakdown.get(key).and_then(Value::as_u64);
    Some((
        field("inputTokens")?,
        field("outputTokens")?,
        field("totalTokens")?,
    ))
}

impl Tokens {
    fn observe(&mut self, usage: &Value) {
        let Some(total) = totals(usage.get("total")) else {
            return;
        };
        if self.before.is_none() {
            // A resumed thread's totals hold its earlier turns: the first
            // report of this turn holds its last request, which is the turn's.
            let last = totals(usage.get("last")).unwrap_or_default();
            self.before = Some((
                total.0.saturating_sub(last.0),
                total.1.saturating_sub(last.1),
                total.2.saturating_sub(last.2),
            ));
        }
        self.now = Some(total);
    }

    /// The turn ended: what it spent, and the totals the next one starts from.
    fn spent(&mut self) -> Option<AgentEvent> {
        let (Some(before), Some(now)) = (self.before, self.now) else {
            return None;
        };
        self.before = Some(now);
        Some(AgentEvent::TurnTokens {
            input: now.0.saturating_sub(before.0),
            output: now.1.saturating_sub(before.1),
            total: now.2.saturating_sub(before.2),
        })
    }
}

/// The failure of a turn Codex ended as failed.
fn turn_failure(turn: &Value) -> SessionFailure {
    let error = turn.get("error").filter(|error| !error.is_null());
    let message = error
        .and_then(|error| text(error, "message"))
        .unwrap_or("The turn failed.");
    let details = error
        .and_then(|error| text(error, "additionalDetails"))
        .filter(|details| !details.is_empty() && !message.contains(details));
    let message = match details {
        Some(details) => format!("{message}: {details}"),
        None => message.to_owned(),
    };
    SessionFailure {
        cause: super::cause_of(error.and_then(|error| error.get("codexErrorInfo"))),
        message: super::short(message),
    }
}

/// A developer message of the Responses API, as `thread/inject_items`
/// takes it.
fn developer_item(text: &str) -> Value {
    json!({
        "type": "message",
        "role": "developer",
        "content": [{ "type": "input_text", "text": text }],
    })
}

/// What a `thread/start` carries.
struct Opener<'a> {
    live: &'a Arc<Live>,
    route: &'a Arc<Route>,
    events: &'a UnboundedSender<AgentEvent>,
    cwd: String,
    instructions: String,
    config: Value,
    dynamic: Option<Arc<ToolSession>>,
    /// The bot's level when the session opens.
    level: PermissionLevel,
}

impl Opener<'_> {
    /// Starts a thread: the bot's model, folder, and instructions, the
    /// values of its level, and the daemon's tools.
    async fn start(&self, model: Option<&str>) -> Result<(OpenThread, Value), RpcError> {
        let mut params = Map::new();
        if let Some(model) = model {
            params.insert("model".to_owned(), json!(model));
        }
        params.insert("cwd".to_owned(), json!(self.cwd));
        if !self.instructions.trim().is_empty() {
            // Codex keeps its own base instructions and adds these (A6).
            params.insert("developerInstructions".to_owned(), json!(self.instructions));
        }
        params.insert("config".to_owned(), self.config.clone());
        level_values(&mut params, self.level);
        if let Some(tools) = &self.dynamic {
            params.insert(
                "dynamicTools".to_owned(),
                Value::Array(tools.dynamic_tools()),
            );
        }
        let started = self
            .live
            .rpc
            .request("thread/start", Value::Object(params))
            .await?;
        let id = started
            .get("thread")
            .and_then(|thread| text(thread, "id"))
            .unwrap_or_default()
            .to_owned();
        Ok((OpenThread::hold(self.live, &id, self.route), started))
    }

    /// Starts a thread on the bot's model, or on Codex's default when Codex
    /// refuses the bot's.
    async fn start_new(
        &self,
        model: Option<String>,
    ) -> Result<(OpenThread, Value), SessionFailure> {
        let name = self.live.name;
        let failed = |error: RpcError| {
            if error.ended {
                super::agent_ended(name)
            } else {
                error.into()
            }
        };
        match self.start(model.as_deref()).await {
            Ok(opened) => Ok(opened),
            Err(error)
                if !error.ended
                    && model
                        .as_deref()
                        .is_some_and(|model| error.message.contains(model)) =>
            {
                self.events
                    .send(AgentEvent::ModelUnavailable {
                        model: model.unwrap_or_default(),
                    })
                    .ok();
                self.start(None).await.map_err(failed)
            }
            Err(error) => Err(failed(error)),
        }
    }
}

/// Runs one session as a thread of its host: opens it, or resumes it, then
/// sends each prompt the conversation gives as a turn, until the
/// conversation drops it, Codex fails it, or the host's process ends.
pub async fn run_thread(
    live: Arc<Live>,
    config: SessionConfig,
    first: Vec<SessionCommand>,
    mut commands: UnboundedReceiver<SessionCommand>,
    events: UnboundedSender<AgentEvent>,
) -> Result<(), SessionFailure> {
    let SessionConfig {
        cwd,
        resume,
        system_prompt,
        tools: registry,
        dynamic,
        model,
        effort,
        clock,
        level,
        ..
    } = config;
    let name = live.name;
    let ahead = first.is_empty();
    let mut first = first.into_iter();
    let (notices, mut noticed) = tokio::sync::mpsc::unbounded_channel();
    let route = Arc::new(Route {
        events: events.clone(),
        notices,
        registry,
        tools: dynamic.clone(),
        clock: clock.clone(),
        items: Mutex::new(HashMap::new()),
    });

    clock.enter(Phase::Open);
    // The account's models, read once per host: the offer of the provider,
    // and a model the account no longer offers falls back to its default.
    let listed = live.models().await;
    if let Some(models) = &listed {
        events.send(AgentEvent::Offer(offer_of(models))).ok();
    }
    let mut model = model;
    if let (Some(wanted), Some(models)) = (&model, &listed)
        && !models.is_empty()
        && !models
            .iter()
            .any(|listed| text(listed, "id") == Some(wanted.as_str()))
    {
        events
            .send(AgentEvent::ModelUnavailable {
                model: wanted.clone(),
            })
            .ok();
        model = None;
    }
    let folder = cwd.clone();
    let skill_files = tokio::task::spawn_blocking(move || {
        skill_roots::skill_files(&skill_roots::codex_folder_roots(&[folder]))
    })
    .await
    .unwrap_or_default();
    let thread_config = thread_config(effort.as_deref(), &skill_files);
    let cwd_text = cwd.to_string_lossy().into_owned();

    let opener = Opener {
        live: &live,
        route: &route,
        events: &events,
        cwd: cwd_text.clone(),
        instructions: system_prompt.instructions,
        config: thread_config.clone(),
        dynamic: dynamic.clone(),
        level,
    };

    // The handoff a thread that replaces a refused one reads with its first
    // prompt, in place of the handoff of a provider change, which it holds.
    let mut lost_handoff = None;
    let mut opened_new = resume.is_none();
    let (open, answer) = match resume {
        None => opener.start_new(model.clone()).await?,
        Some((thread, handoff)) => {
            let mut open = OpenThread::hold(&live, &thread, &route);
            let mut params = Map::new();
            params.insert("threadId".to_owned(), json!(thread));
            if let Some(model) = &model {
                params.insert("model".to_owned(), json!(model));
            }
            params.insert("cwd".to_owned(), json!(cwd_text));
            params.insert("config".to_owned(), thread_config.clone());
            params.insert("excludeTurns".to_owned(), json!(true));
            level_values(&mut params, level);
            match live
                .rpc
                .request("thread/resume", Value::Object(params))
                .await
            {
                Ok(resumed) => (open, resumed),
                Err(error) if error.ended => {
                    // A host whose process ended did not refuse the thread:
                    // the turn fails as its end, and the next message
                    // resumes the thread on a new host.
                    open.close = false;
                    return Err(super::agent_ended(name));
                }
                Err(error) => {
                    // A thread Codex will not resume ("no rollout found",
                    // "thread not found") is replaced, once, by a new one
                    // that reads what the conversation said.
                    open.close = false;
                    drop(open);
                    eprintln!(
                        "[crowbotd] {name} did not resume the thread {thread} ({error}): a new thread replaces it",
                    );
                    clock.replaced();
                    lost_handoff = handoff();
                    opened_new = true;
                    opener.start_new(model.clone()).await?
                }
            }
        }
    };
    if let Some(values) = left_values(&answer, "sandbox", level) {
        // A thread that runs with other values than the daemon sent is
        // closed before any turn.
        return Err(left_error(name, &values, level, true));
    }
    // The level of the values the thread last sent, against which every
    // value Codex reports is read: a level that changes between two turns
    // reaches the next `turn/start`, and Codex's report of it is expected.
    let mut sent = level;
    let thread_id = open.id.clone();
    if opened_new && !system_prompt.sections.trim().is_empty() {
        // The sections frozen for the session reach a new thread before its
        // first message, as one developer item: Codex builds the thread's
        // context with it now, which its first turn would otherwise do
        // after the message (`docs/harness-providers.md`, "Codex: the
        // thread's context before the first message"). A resumed thread
        // holds them already.
        clock.enter(Phase::Inject);
        if let Err(error) = live
            .rpc
            .request(
                "thread/inject_items",
                json!({ "threadId": thread_id, "items": [developer_item(&system_prompt.sections)] }),
            )
            .await
        {
            if error.ended {
                return Err(super::agent_ended(name));
            }
            // `open` unsubscribes the thread as the error leaves.
            return Err(SessionFailure::plain(format!(
                "{name} refused the start of the thread's context: {}",
                super::short(error.message)
            )));
        }
    }

    clock.enter(Phase::Settings);
    events
        .send(AgentEvent::Started {
            provider_session_id: thread_id.clone(),
        })
        .ok();
    if ahead {
        clock.ready_ahead();
    }

    let mut tokens = Tokens::default();
    // Values other than those the thread last sent that Codex reported
    // between two turns: the next prompt fails on them.
    let mut left: Option<String> = None;
    loop {
        let command = match first.next() {
            Some(command) => command,
            None => tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => command,
                    None => break,
                },
                Some(notice) = noticed.recv() => {
                    match notice {
                        Notice::Settings(params) => {
                            let settings = params.get("threadSettings").cloned().unwrap_or(Value::Null);
                            if let Some(values) = left_values(&settings, "sandboxPolicy", sent) {
                                left = Some(values);
                            }
                        }
                        Notice::Tokens(usage) => tokens.observe(&usage),
                        Notice::TurnCompleted(_) => {}
                    }
                    continue;
                }
                () = live.ended() => {
                    return Err(super::agent_ended(name));
                }
            },
        };
        let SessionCommand::Prompt {
            text: message,
            handoff,
            note,
            level,
        } = command
        else {
            continue;
        };
        if let Some(values) = left.take() {
            return Err(left_error(name, &values, sent, true));
        }
        let handoff = lost_handoff.take().or(handoff);
        let input: Vec<Value> = handoff
            .into_iter()
            .chain(note)
            .chain([message])
            .map(|text| json!({ "type": "text", "text": text }))
            .collect();
        let mut params = Map::new();
        params.insert("threadId".to_owned(), json!(thread_id));
        params.insert("input".to_owned(), Value::Array(input));
        if let Some(effort) = &effort {
            params.insert("effort".to_owned(), json!(effort));
        }
        sent = level;
        turn_values(&mut params, sent);
        clock.prompt_sent();
        let mut starting = std::pin::pin!(live.rpc.request("turn/start", Value::Object(params)));
        // A stop asked before Codex named the turn waits for its id.
        let mut stop_asked: Option<Vec<oneshot::Sender<ApprovalAnswer>>> = None;
        let turn_id = loop {
            tokio::select! {
                started = &mut starting => match started {
                    Ok(started) => {
                        break started
                            .get("turn")
                            .and_then(|turn| text(turn, "id"))
                            .unwrap_or_default()
                            .to_owned();
                    }
                    Err(error) if error.ended => return Err(super::agent_ended(name)),
                    Err(error) => return Err(error.into()),
                },
                command = commands.recv() => match command {
                    Some(SessionCommand::Cancel { approvals }) => {
                        stop_asked.get_or_insert_with(Vec::new).extend(approvals);
                    }
                    Some(SessionCommand::Prompt { .. }) => {}
                    None => return Ok(()),
                },
            }
        };
        let interrupt = |approvals: Vec<oneshot::Sender<ApprovalAnswer>>| {
            // The interrupt leaves first: the requests that waited are
            // answered as cancelled after it.
            live.rpc.request_detached(
                "turn/interrupt",
                json!({ "threadId": thread_id, "turnId": turn_id }),
            );
            for approval in approvals {
                approval.send(ApprovalAnswer::Cancel).ok();
            }
        };
        if let Some(approvals) = stop_asked.take() {
            interrupt(approvals);
        }
        let ended = loop {
            tokio::select! {
                Some(notice) = noticed.recv() => match notice {
                    Notice::TurnCompleted(params) => {
                        let turn = params.get("turn").cloned().unwrap_or(Value::Null);
                        let named = text(&turn, "id");
                        if named.is_some_and(|named| named != turn_id) {
                            continue;
                        }
                        break turn;
                    }
                    Notice::Tokens(usage) => tokens.observe(&usage),
                    Notice::Settings(params) => {
                        let settings = params.get("threadSettings").cloned().unwrap_or(Value::Null);
                        if let Some(values) = left_values(&settings, "sandboxPolicy", sent) {
                            // Codex would now act on other values than the
                            // turn's: the turn stops, and the thread closes
                            // with the session.
                            interrupt(Vec::new());
                            return Err(left_error(name, &values, sent, false));
                        }
                    }
                },
                command = commands.recv() => match command {
                    Some(SessionCommand::Cancel { approvals }) => interrupt(approvals),
                    // The conversation sends one prompt at a time.
                    Some(SessionCommand::Prompt { .. }) => {}
                    None => return Ok(()),
                },
                () = live.ended() => {
                    return Err(super::agent_ended(name));
                }
            }
        };
        clock.agent_event();
        if let Some(spent) = tokens.spent() {
            events.send(spent).ok();
        }
        let end = match text(&ended, "status").unwrap_or_default() {
            "completed" => TurnEnd::Completed,
            "interrupted" => TurnEnd::Cancelled,
            "failed" => return Err(turn_failure(&ended)),
            _ => TurnEnd::Other,
        };
        events.send(AgentEvent::Event(Event::TurnEnded(end))).ok();
    }
    drop(open);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASK: PermissionLevel = PermissionLevel::AskFirst;
    const FULL: PermissionLevel = PermissionLevel::FullAccess;

    #[test]
    fn only_the_values_of_the_level_sent_are_kept() {
        let kept = json!({
            "approvalPolicy": "on-request",
            "approvalsReviewer": "user",
            "sandbox": { "type": "readOnly", "networkAccess": false },
        });
        assert_eq!(left_values(&kept, "sandbox", ASK), None);
        assert!(left_values(&kept, "sandbox", FULL).is_some());
        let never = json!({
            "approvalPolicy": "never",
            "approvalsReviewer": "user",
            "sandbox": { "type": "readOnly" },
        });
        let left = left_values(&never, "sandbox", ASK).unwrap();
        assert!(left.contains("\"never\""), "{left}");
        let network = json!({
            "approvalPolicy": "on-request",
            "approvalsReviewer": "user",
            "sandboxPolicy": { "type": "readOnly", "networkAccess": true },
        });
        assert!(left_values(&network, "sandboxPolicy", ASK).is_some());
        let writes = json!({
            "approvalPolicy": "on-request",
            "approvalsReviewer": "auto_review",
            "sandboxPolicy": { "type": "readOnly" },
        });
        assert!(left_values(&writes, "sandboxPolicy", ASK).is_some());
    }

    #[test]
    fn the_full_access_pair_is_kept_in_either_spelling_of_its_sandbox() {
        // The pinned Codex echoes the object for `thread/start` too.
        for sandbox in [
            json!("danger-full-access"),
            json!({ "type": "dangerFullAccess" }),
        ] {
            let reported = json!({
                "approvalPolicy": "untrusted",
                "approvalsReviewer": "user",
                "sandbox": sandbox,
            });
            assert_eq!(left_values(&reported, "sandbox", FULL), None);
            assert!(left_values(&reported, "sandbox", ASK).is_some());
        }
        let on_request = json!({
            "approvalPolicy": "on-request",
            "approvalsReviewer": "user",
            "sandboxPolicy": { "type": "dangerFullAccess" },
        });
        assert!(left_values(&on_request, "sandboxPolicy", FULL).is_some());
        let workspace = json!({
            "approvalPolicy": "untrusted",
            "approvalsReviewer": "user",
            "sandboxPolicy": { "type": "workspaceWrite", "networkAccess": true },
        });
        assert!(left_values(&workspace, "sandboxPolicy", FULL).is_some());
    }

    #[test]
    fn each_level_sends_its_pair() {
        let mut thread = Map::new();
        level_values(&mut thread, FULL);
        assert_eq!(
            Value::Object(thread),
            json!({
                "sandbox": "danger-full-access",
                "approvalPolicy": "untrusted",
                "approvalsReviewer": "user",
            })
        );
        let mut turn = Map::new();
        turn_values(&mut turn, FULL);
        assert_eq!(
            Value::Object(turn),
            json!({
                "approvalPolicy": "untrusted",
                "approvalsReviewer": "user",
                "sandboxPolicy": { "type": "dangerFullAccess" },
            })
        );
        let mut turn = Map::new();
        turn_values(&mut turn, ASK);
        assert_eq!(
            Value::Object(turn),
            json!({
                "approvalPolicy": "on-request",
                "approvalsReviewer": "user",
                "sandboxPolicy": { "type": "readOnly", "networkAccess": false },
            })
        );
    }

    #[test]
    fn a_mismatch_names_the_values_of_the_level() {
        let failure = left_error("ChatGPT", "approval policy \"never\"", FULL, true);
        assert_eq!(
            failure.message,
            "ChatGPT runs with approval policy \"never\" instead of the approval policy `untrusted`, the reviewer `user`, and the full-access sandbox, so Crow Bot would not receive its approval requests. No tool was run."
        );
        let failure = left_error("ChatGPT", "x", ASK, false);
        assert!(failure.message.ends_with("the reviewer `user`, and the read-only sandbox, so Crow Bot would not receive its approval requests. The turn was stopped."));
    }

    #[test]
    fn a_command_that_would_write_beyond_the_sandbox_is_an_edit_of_those_files() {
        let params = json!({
            "command": "cp key ~/.ssh/authorized_keys",
            "additionalPermissions": { "fileSystem": { "write": ["/home/me/.ssh"] } },
        });
        let (title, request) =
            command_approval(&params, Some("cp key ~/.ssh/authorized_keys".to_owned()));
        assert_eq!(title, "cp key ~/.ssh/authorized_keys");
        assert!(request.command);
        assert_eq!(request.edits, Some(vec!["/home/me/.ssh".to_owned()]));
        let (_, plain) = command_approval(&json!({ "command": "ls" }), Some("ls".to_owned()));
        assert_eq!(plain.edits, None);
    }

    #[test]
    fn a_network_request_names_its_host() {
        let params = json!({
            "networkApprovalContext": { "host": "example.com", "protocol": "https" },
        });
        let (title, request) = command_approval(&params, None);
        assert_eq!(title, "https network access to example.com");
        assert_eq!(request.target, None);
    }

    #[test]
    fn a_command_request_with_no_accept_offers_no_allow_once_answer() {
        assert!(offers_accept(&json!({})));
        assert!(offers_accept(
            &json!({ "availableDecisions": ["accept", "decline"] })
        ));
        let no_accept = json!({ "availableDecisions": ["acceptForSession", "cancel"] });
        assert!(!offers_accept(&no_accept));
        assert_eq!(offered_or_cancel(&no_accept, "decline"), "cancel");
        assert_eq!(offered_or_cancel(&json!({}), "decline"), "decline");
    }

    #[test]
    fn a_thread_config_holds_the_level_and_turns_off_each_skill_file() {
        let config = thread_config(
            Some("high"),
            &[PathBuf::from("/bots/a/.agents/skills/one/SKILL.md")],
        );
        assert_eq!(config["model_reasoning_effort"], "high");
        assert_eq!(
            config["skills"]["config"],
            json!([{ "path": "/bots/a/.agents/skills/one/SKILL.md", "enabled": false }])
        );
        assert_eq!(thread_config(None, &[]), json!({}));
    }

    #[test]
    fn a_widened_write_is_an_edit_of_its_paths() {
        assert_eq!(
            permission_writes(&json!({ "network": { "enabled": true } })),
            None
        );
        assert_eq!(
            permission_writes(&json!({ "fileSystem": { "write": ["/home/me/.ssh"] } })),
            Some(vec!["/home/me/.ssh".to_owned()])
        );
        assert_eq!(
            permission_writes(&json!({ "fileSystem": { "entries": [
                { "access": "write", "path": { "type": "path", "path": "/srv/a" } },
                { "access": "read", "path": { "type": "glob_pattern", "pattern": "**" } },
            ] } })),
            Some(vec!["/srv/a".to_owned()])
        );
        assert_eq!(
            permission_writes(&json!({ "fileSystem": { "entries": [
                { "access": "write", "path": { "type": "special", "value": { "kind": "root" } } },
            ] } })),
            Some(Vec::new())
        );
    }

    #[test]
    fn the_tokens_of_a_turn_are_the_growth_of_the_thread_totals() {
        let mut tokens = Tokens::default();
        let usage = |total: (u64, u64, u64), last: (u64, u64, u64)| {
            json!({
                "total": { "inputTokens": total.0, "outputTokens": total.1, "totalTokens": total.2, "cachedInputTokens": 0, "reasoningOutputTokens": 0 },
                "last": { "inputTokens": last.0, "outputTokens": last.1, "totalTokens": last.2, "cachedInputTokens": 0, "reasoningOutputTokens": 0 },
            })
        };
        // A resumed thread: its totals hold earlier turns.
        tokens.observe(&usage((1000, 100, 1100), (200, 20, 220)));
        tokens.observe(&usage((1500, 150, 1650), (500, 50, 550)));
        let Some(AgentEvent::TurnTokens {
            input,
            output,
            total,
        }) = tokens.spent()
        else {
            panic!("a turn that reported totals spent tokens");
        };
        assert_eq!((input, output, total), (700, 70, 770));
        tokens.observe(&usage((1600, 160, 1760), (100, 10, 110)));
        let Some(AgentEvent::TurnTokens { total, .. }) = tokens.spent() else {
            panic!("the next turn too");
        };
        assert_eq!(total, 110);
    }

    #[test]
    fn a_file_change_names_each_path_and_where_it_moves() {
        let item = json!({ "changes": [
            { "path": "/a/one.rs", "kind": { "type": "update", "move_path": "/a/two.rs" }, "diff": "" },
            { "path": "/a/three.rs", "kind": { "type": "add" }, "diff": "" },
        ] });
        assert_eq!(
            change_paths(&item),
            ["/a/one.rs", "/a/two.rs", "/a/three.rs"]
        );
    }
}
