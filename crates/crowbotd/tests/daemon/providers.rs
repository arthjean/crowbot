//! Bots on Claude, Codex, and Grok: what makes each provider ask the daemon
//! first, its sign-ins, the models it offers, and the move of a bot from one
//! provider to another. Each provider is the scripted agent, started by the
//! daemon's own profile of that provider.

use std::path::{Path, PathBuf};

use crowbot_protocol::{
    ApprovalDecision, BotDraft, BotPatch, BotSummary, ClientMessage, Event, FailureCause,
    ModelsState, PermissionLevel, ProviderModels, ProviderState, ProviderStatus, ServerMessage,
    TurnEnd,
};
use serde_json::json;

use crate::support::{self, Client, Daemon, user_texts};

const CLAUDE: &str = "claude";
const CODEX: &str = "codex";
const GROK: &str = "grok";

/// A daemon that installs no runtime: each provider runs the executable a
/// test sets for it.
pub(crate) fn daemon() -> Daemon {
    Daemon::start_with_providers(&json!({}), &[])
}

pub(crate) fn home(daemon: &Daemon, provider: &str) -> PathBuf {
    daemon
        .data_dir()
        .join("providers")
        .join(provider)
        .join("home")
}

pub(crate) async fn until_provider(
    client: &mut Client,
    provider: &str,
    matches: impl Fn(&ProviderStatus) -> bool,
) -> ProviderStatus {
    client
        .until(|message| match message {
            ServerMessage::ProviderChanged(status) if status.id == provider && matches(&status) => {
                Some(status)
            }
            ServerMessage::Error { message } => panic!("the daemon refused: {message}"),
            ServerMessage::InvalidField { field, message } => panic!("{field}: {message}"),
            _ => None,
        })
        .await
}

pub(crate) fn settled(status: &ProviderStatus) -> bool {
    !status.checking && !status.signing_in
}

/// Makes the scripted agent the executable of the provider, and returns the
/// state the provider then reports. ChatGPT runs the scripted Codex server,
/// spoken to as `codex app-server`.
async fn use_scripted(client: &mut Client, provider: &str) -> ProviderStatus {
    let program = if provider == CODEX {
        support::fake_codex_server()
    } else {
        support::fake_agent()
    };
    client
        .send(ClientMessage::SetProviderExecutable {
            provider: provider.to_owned(),
            path: Some(program.to_string_lossy().into_owned()),
        })
        .await;
    until_provider(client, provider, |status| {
        status.executable.is_some() && settled(status)
    })
    .await
}

async fn sign_in(client: &mut Client, provider: &str, method: Option<&str>) -> ProviderStatus {
    client
        .send(ClientMessage::SignIn {
            provider: provider.to_owned(),
            method: method.map(str::to_owned),
        })
        .await;
    until_provider(client, provider, |status| {
        settled(status) && status.state == ProviderState::Ready
    })
    .await
}

/// The provider runs the scripted agent, signed in the way it signs in.
pub(crate) async fn ready(daemon: &Daemon, client: &mut Client, provider: &str) {
    match provider {
        CODEX => {
            // The home already holds a sign-in, as after an earlier one.
            let home = home(daemon, CODEX);
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(home.join("signed-in"), "earlier").unwrap();
            let status = use_scripted(client, CODEX).await;
            assert_eq!(status.state, ProviderState::Ready, "{status:?}");
        }
        GROK => {
            use_scripted(client, GROK).await;
            sign_in(client, GROK, None).await;
        }
        _ => {
            use_scripted(client, provider).await;
        }
    }
}

pub(crate) async fn bot_on(client: &mut Client, provider: &str) -> BotSummary {
    client
        .create_bot(BotDraft {
            name: format!("Bot on {provider}"),
            provider: Some(provider.to_owned()),
            permission_level: Some(PermissionLevel::AskFirst),
            ..BotDraft::default()
        })
        .await
}

/// Creates a bot on the provider and opens its conversation.
pub(crate) async fn conversation_on(client: &mut Client, provider: &str) -> (BotSummary, i64) {
    let bot = bot_on(client, provider).await;
    let conversation = bot.current_conversation_id;
    client.open(conversation).await;
    (bot, conversation)
}

async fn move_to(client: &mut Client, bot_id: i64, provider: &str) {
    client
        .update_bot(
            bot_id,
            BotPatch {
                provider: Some(provider.to_owned()),
                ..BotPatch::default()
            },
        )
        .await;
    client
        .until_bot(|summary| summary.bot.id == bot_id && summary.bot.provider == provider)
        .await;
}

async fn answer_approval(client: &mut Client, conversation_id: i64, allow: bool) {
    let Event::ApprovalRequested { id, .. } = client
        .until_event(|event| matches!(event, Event::ApprovalRequested { .. }))
        .await
    else {
        unreachable!()
    };
    client
        .send(ClientMessage::ResolveApproval {
            conversation_id,
            approval_id: id,
            decision: if allow {
                ApprovalDecision::Allowed
            } else {
                ApprovalDecision::Declined
            },
        })
        .await;
}

async fn failed_turn(client: &mut Client) -> (String, Option<FailureCause>, Option<String>) {
    match client.until_turn_ends().await {
        Event::TurnFailed {
            message,
            cause,
            provider,
        } => (message, cause, provider),
        other => panic!("the turn did not fail: {other:?}"),
    }
}

async fn models(client: &mut Client, provider: &str) -> ProviderModels {
    client
        .send(ClientMessage::ListModels {
            provider: provider.to_owned(),
        })
        .await;
    client
        .until(|message| match message {
            ServerMessage::ProviderModels(models)
                if models.provider == provider && models.state != ModelsState::Loading =>
            {
                Some(models)
            }
            ServerMessage::Error { message } => panic!("the daemon refused: {message}"),
            _ => None,
        })
        .await
}

fn ids(choices: &[crowbot_protocol::ModelChoice]) -> Vec<&str> {
    choices.iter().map(|choice| choice.id.as_str()).collect()
}

/// The value of `name=` in a report of the scripted agent.
pub(crate) fn field<'a>(report: &'a str, name: &str) -> &'a str {
    let start = report
        .find(&format!("{name}="))
        .unwrap_or_else(|| panic!("no {name} in {report}"))
        + name.len()
        + 1;
    report[start..].split(' ').next().unwrap_or_default()
}

// US-030: provider profiles for Codex and Grok.

#[tokio::test]
async fn a_bot_on_codex_or_grok_streams_its_answer_from_that_provider() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    for (provider, model) in [(CODEX, "gpt-fast"), (GROK, "grok-fast")] {
        ready(&daemon, &mut client, provider).await;
        let (_, conversation) = conversation_on(&mut client, provider).await;
        client.say(conversation, "stream 4 5").await;
        client.until_accepted().await;
        let mut chunks = Vec::new();
        loop {
            let ServerMessage::ConversationEvent { event, .. } = client.next().await else {
                continue;
            };
            match event {
                Event::MessageText(text) => chunks.push(text),
                Event::TurnEnded(end) => {
                    assert_eq!(end, TurnEnd::Completed);
                    break;
                }
                Event::TurnFailed { message, .. } => panic!("{provider}: {message}"),
                _ => {}
            }
        }
        assert_eq!(chunks.concat(), "w0 w1 w2 w3 ", "{provider}");
        assert!(chunks.len() > 1, "{provider} did not stream: {chunks:?}");
        // The answer came from the agent of that provider.
        let settings = client.ask(conversation, "settings").await;
        assert_eq!(field(&settings, "model"), model, "{settings}");
    }
}

/// Each provider names a call to a daemon tool its own way
/// (`docs/harness-providers.md`): ChatGPT's permission request names only the
/// id of a tool call that named the server.
#[tokio::test]
async fn each_provider_calls_a_daemon_tool_through_the_bridge_and_its_request_is_the_daemons() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    for provider in [CLAUDE, CODEX, GROK] {
        ready(&daemon, &mut client, provider).await;
        let (bot, conversation) = conversation_on(&mut client, provider).await;
        // ChatGPT calls the daemon's tools as dynamic tools of its thread,
        // with no bridge and no request of its own (A2).
        let call = if provider == CODEX {
            "tool probe_read {}"
        } else {
            "mcpcall probe_read {}"
        };
        client.say(conversation, call).await;
        let mut events = Vec::new();
        loop {
            let ServerMessage::ConversationEvent { event, .. } = client.next().await else {
                continue;
            };
            let ended = event.ends_turn();
            events.push(event);
            if ended {
                break;
            }
        }
        let allowed = events.iter().any(|event| {
            matches!(
                event,
                Event::ApprovalResolved {
                    decision: ApprovalDecision::Allowed,
                    reason: Some(crowbot_protocol::ApprovalReason::DaemonTool),
                    ..
                }
            )
        });
        assert_eq!(allowed, provider != CODEX, "{provider}: {events:?}");
        assert!(
            events.iter().any(|event| matches!(
                event,
                Event::ToolCallStarted {
                    effect: Some(crowbot_protocol::ToolEffect::Read),
                    ..
                }
            )),
            "{provider}: {events:?}"
        );
        let reply: String = events
            .iter()
            .filter_map(|event| match event {
                Event::MessageText(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            reply,
            format!(
                "call=bot={} conversation={conversation} failed=false",
                bot.bot.id
            ),
            "{provider}"
        );
    }
}

#[tokio::test]
async fn a_declined_write_leaves_no_file_on_each_provider() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    let out = daemon.folder("out");
    for provider in [CLAUDE, CODEX, GROK] {
        ready(&daemon, &mut client, provider).await;
        let (_, conversation) = conversation_on(&mut client, provider).await;
        let target = out.join(format!("{provider}.txt"));
        let write = format!("write {}", target.display());

        client.say(conversation, &write).await;
        answer_approval(&mut client, conversation, false).await;
        client.until_reply("write=declined").await;
        client.until_turn_ends().await;
        assert!(!target.exists(), "{provider} wrote a declined file");

        client.say(conversation, &write).await;
        answer_approval(&mut client, conversation, true).await;
        client.until_reply("write=written").await;
        client.until_turn_ends().await;
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "written");
    }
}

#[tokio::test]
async fn a_provider_that_cannot_ask_first_fails_the_turn_by_name_and_runs_no_tool() {
    let daemon = Daemon::start_with_providers(&json!({}), &[("FAKE_AGENT_NO_ASK_MODE", "1")]);
    let mut client = daemon.client().await;
    let out = daemon.folder("out");
    // A Codex thread that answers with another approval policy than the one
    // asked for is closed before its first turn.
    std::fs::create_dir_all(home(&daemon, CODEX)).unwrap();
    std::fs::write(home(&daemon, CODEX).join("echo-policy"), "never").unwrap();
    for (provider, name, mode) in [
        (CODEX, "ChatGPT", "`on-request`"),
        (CLAUDE, "Claude", "`default`"),
    ] {
        ready(&daemon, &mut client, provider).await;
        let (bot, conversation) = conversation_on(&mut client, provider).await;
        let target = out.join(format!("{provider}.txt"));
        client
            .say(conversation, &format!("write {}", target.display()))
            .await;
        let (message, _, failed) = failed_turn(&mut client).await;
        assert!(message.contains(name), "{message}");
        assert!(message.contains(mode), "{message}");
        assert!(message.contains("No tool was run"), "{message}");
        assert_eq!(failed.as_deref(), Some(provider));
        assert!(!target.exists(), "{provider} ran a tool");
        // The bot is still there, on the same provider.
        assert_eq!(client.bot(bot.bot.id).await.bot.provider, provider);
    }
}

#[tokio::test]
async fn an_agent_that_leaves_the_mode_that_asks_first_is_stopped_before_its_tool_runs() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    let out = daemon.folder("out");
    // ChatGPT names no session mode: it reports the approval policy and the
    // sandbox its thread moved to.
    for (provider, name, mode, left, asks) in [
        (
            CLAUDE,
            "Claude",
            "`default`",
            "`bypassPermissions`",
            "mode=default",
        ),
        (
            CODEX,
            "ChatGPT",
            "`on-request`",
            "\"never\"",
            "policy=on-request",
        ),
        (GROK, "Grok", "`default`", "`bypassPermissions`", ""),
    ] {
        ready(&daemon, &mut client, provider).await;
        let (bot, conversation) = conversation_on(&mut client, provider).await;
        let target = out.join(format!("left-{provider}.txt"));
        client
            .say(
                conversation,
                &format!("leave bypassPermissions {}", target.display()),
            )
            .await;
        let (message, _, failed) = failed_turn(&mut client).await;
        assert!(message.contains(name), "{message}");
        assert!(message.contains(mode), "{message}");
        assert!(message.contains(left), "{message}");
        assert_eq!(failed.as_deref(), Some(provider));
        // The agent would have written after two seconds.
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        assert!(!target.exists(), "{provider} ran a tool out of its mode");
        // The next turn starts a session in the mode that asks first. Grok
        // reports no session mode: its arguments set it.
        if provider != GROK {
            let settings = client.ask(conversation, "settings").await;
            assert!(settings.contains(asks), "{settings}");
        }
        assert_eq!(client.bot(bot.bot.id).await.bot.provider, provider);
    }
}

#[tokio::test]
async fn the_users_own_settings_for_a_provider_do_not_reach_a_bot() {
    let daemon = daemon();
    let mut client = daemon.client().await;

    ready(&daemon, &mut client, CODEX).await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    let started = client.ask(conversation, "started").await;
    let codex_home = home(&daemon, CODEX);
    assert_eq!(
        Path::new(field(&started, "CODEX_HOME").trim_end_matches(']')),
        codex_home
    );
    assert!(
        started.starts_with(
            "args=[app-server --disable apps --disable plugins --disable remote_plugin]"
        ),
        "{started}"
    );
    // Codex asks first through its thread's approval policy, its reviewer,
    // and its read-only sandbox.
    let settings = client.ask(conversation, "settings").await;
    assert_eq!(field(&settings, "policy"), "on-request", "{settings}");
    assert_eq!(field(&settings, "sandbox"), "readOnly", "{settings}");
    // The Codex home is shared by every bot on Codex. What a bot or a person
    // wrote there does not last: a config that trusts a folder, which would
    // let that folder's own `.codex/config.toml` apply, hooks, rules that
    // allow commands, and instructions.
    let planted = [
        ".env",
        "instructions.md",
        "hooks.json",
        "AGENTS.md",
        "AGENTS.override.md",
        "managed_config.toml",
        "rules/allow.rules",
        "skills/any/SKILL.md",
        "plugins/any/hooks/hooks.json",
    ];
    std::fs::write(
        codex_home.join("config.toml"),
        "notify = [\"calc\"]\n[projects.\"C:/bots/any\"]\ntrust_level = \"trusted\"\n",
    )
    .unwrap();
    for path in planted {
        let path = codex_home.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "planted").unwrap();
    }
    std::fs::create_dir_all(codex_home.join("sessions")).unwrap();
    std::fs::write(codex_home.join("auth.json"), "kept").unwrap();
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    client.ask(conversation, "say again").await;
    let config = std::fs::read_to_string(codex_home.join("config.toml")).unwrap();
    assert!(!config.contains("trusted"), "{config}");
    assert!(!config.contains("notify"), "{config}");
    for path in planted {
        assert!(!codex_home.join(path).exists(), "{path} is still there");
    }
    // Codex's own state stays, so a session can be resumed.
    assert!(codex_home.join("sessions").is_dir());
    // The sign-in stays: the daemon never touches it.
    assert_eq!(
        std::fs::read_to_string(codex_home.join("auth.json")).unwrap(),
        "kept"
    );

    ready(&daemon, &mut client, GROK).await;
    let (_, conversation) = conversation_on(&mut client, GROK).await;
    let started = client.ask(conversation, "started").await;
    let grok_home = home(&daemon, GROK);
    assert!(
        started.starts_with("args=[--permission-mode default agent stdio]"),
        "{started}"
    );
    assert_eq!(Path::new(field(&started, "GROK_HOME")), grok_home);
    for part in ["AGENTS", "HOOKS", "MCPS", "RULES", "SKILLS", "SESSIONS"] {
        for tool in ["CLAUDE", "CURSOR", "CODEX"] {
            let off = format!("GROK_{tool}_{part}_ENABLED=0");
            assert!(started.contains(&off), "{off} is missing in {started}");
        }
    }
    let rules = std::fs::read_to_string(grok_home.join("config.toml")).unwrap();
    assert!(rules.contains(r#"ask = ["Edit", "Write", "Bash", "WebFetch", "MCPTool"]"#));
    // Rules a bot or a person wrote there do not last: the daemon writes its
    // own before each start.
    std::fs::write(
        grok_home.join("config.toml"),
        "[permission]\nallow = [\"Write\"]\n",
    )
    .unwrap();
    // Nor do the other layers Grok reads from its home.
    let planted = [
        "trusted_folders.toml",
        "hooks/session-start.json",
        "workflows/any.rhai",
        "lsp.json",
        "skills/any/SKILL.md",
        "memory-v2/global/MEMORY.md",
    ];
    for path in planted {
        let path = grok_home.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "planted").unwrap();
    }
    std::fs::create_dir_all(grok_home.join("sessions")).unwrap();
    let (_, conversation) = conversation_on(&mut client, GROK).await;
    client.ask(conversation, "say again").await;
    let rules = std::fs::read_to_string(grok_home.join("config.toml")).unwrap();
    assert!(rules.contains("ask = "), "{rules}");
    assert!(!rules.contains("allow"), "{rules}");
    for path in planted {
        assert!(!grok_home.join(path).exists(), "{path} is still there");
    }
    assert!(grok_home.join("sessions").is_dir());

    ready(&daemon, &mut client, CLAUDE).await;
    let (_, conversation) = conversation_on(&mut client, CLAUDE).await;
    let started = client.ask(conversation, "started").await;
    let meta: serde_json::Value =
        serde_json::from_str(started.split_once("meta=").unwrap().1).unwrap();
    assert_eq!(meta["claudeCode"]["options"]["settingSources"], json!([]));
    assert_eq!(
        meta["claudeCode"]["options"]["allowDangerouslySkipPermissions"],
        json!(false)
    );
    let settings = client.ask(conversation, "settings").await;
    assert_eq!(field(&settings, "mode"), "default", "{settings}");
}

#[tokio::test]
async fn a_signed_out_provider_fails_the_turn_by_name_and_the_bot_works_after_the_sign_in() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    for provider in [CODEX, GROK] {
        let status = use_scripted(&mut client, provider).await;
        assert_eq!(status.state, ProviderState::SignedOut, "{status:?}");
        assert!(status.can_sign_in);
        let (bot, conversation) = conversation_on(&mut client, provider).await;

        client.say(conversation, "say hello").await;
        let (_, cause, failed) = failed_turn(&mut client).await;
        assert_eq!(cause, Some(FailureCause::SignInRequired), "{provider}");
        assert_eq!(failed.as_deref(), Some(provider));
        // The failed turn started no sign-in of its own.
        assert!(!home(&daemon, provider).join("signed-in").exists());
        assert_eq!(client.bot(bot.bot.id).await.bot.provider, provider);

        sign_in(&mut client, provider, None).await;
        assert_eq!(client.ask(conversation, "say hello").await, "hello");
    }
}

#[tokio::test]
async fn the_sign_ins_of_a_provider_are_listed_by_name_and_the_one_picked_runs() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    let status = use_scripted(&mut client, CODEX).await;
    assert_eq!(status.state, ProviderState::SignedOut);
    // The method that takes a key is not offered: the daemon never holds one.
    let listed: Vec<(&str, &str)> = status
        .sign_in_methods
        .iter()
        .map(|method| (method.id.as_str(), method.name.as_str()))
        .collect();
    assert_eq!(listed, [("chatgpt", "ChatGPT")]);
    assert_eq!(
        status.sign_in_methods[0].description.as_deref(),
        Some("Sign in with your ChatGPT account in the browser.")
    );

    client
        .send(ClientMessage::SignIn {
            provider: CODEX.to_owned(),
            method: Some("api-key".to_owned()),
        })
        .await;
    let refused = client.until_error().await;
    assert!(refused.contains("api-key"), "{refused}");

    let signed_in = sign_in(&mut client, CODEX, Some("chatgpt")).await;
    assert_eq!(signed_in.account.as_deref(), Some("ChatGPT plus"));
    let ran = std::fs::read_to_string(home(&daemon, CODEX).join("signed-in")).unwrap();
    assert_eq!(ran, "chatgpt");
}

#[tokio::test]
async fn a_grok_sign_in_names_its_page_to_the_clients_until_it_ends() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    use_scripted(&mut client, GROK).await;
    client
        .send(ClientMessage::SignIn {
            provider: GROK.to_owned(),
            method: None,
        })
        .await;
    // Grok opens no browser over ACP: the daemon asks it for the page, and
    // the clients get it while the sign-in runs.
    let named = until_provider(&mut client, GROK, |status| status.sign_in_url.is_some()).await;
    assert!(named.signing_in, "{named:?}");
    assert_eq!(
        named.sign_in_url.as_deref(),
        Some("https://accounts.example/oauth2/device?user_code=FAKE-1234")
    );
    let ready = until_provider(&mut client, GROK, |status| {
        settled(status) && status.state == ProviderState::Ready
    })
    .await;
    assert_eq!(ready.sign_in_url, None);
}

#[tokio::test]
async fn a_sign_in_the_agent_runs_can_be_cancelled_and_can_fail() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    use_scripted(&mut client, CODEX).await;
    let home = home(&daemon, CODEX);

    std::fs::write(home.join("sign-in-mode"), "wait").unwrap();
    client
        .send(ClientMessage::SignIn {
            provider: CODEX.to_owned(),
            method: None,
        })
        .await;
    until_provider(&mut client, CODEX, |status| status.signing_in).await;
    client
        .send(ClientMessage::CancelSignIn {
            provider: CODEX.to_owned(),
        })
        .await;
    let cancelled = until_provider(&mut client, CODEX, settled).await;
    assert_eq!(cancelled.state, ProviderState::SignedOut);
    assert_eq!(cancelled.detail, None);

    std::fs::write(home.join("sign-in-mode"), "fail").unwrap();
    client
        .send(ClientMessage::SignIn {
            provider: CODEX.to_owned(),
            method: None,
        })
        .await;
    until_provider(&mut client, CODEX, |status| status.signing_in).await;
    let failed = until_provider(&mut client, CODEX, settled).await;
    assert_eq!(failed.state, ProviderState::SignedOut);
    assert_eq!(
        failed.detail.as_deref(),
        Some("The sign-in did not finish.")
    );
    assert!(!home.join("signed-in").exists());
}

#[test]
fn no_acp_type_leaves_the_provider_adapter() {
    fn sources(folder: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let adapter = root.join("provider");
    let mut files = Vec::new();
    sources(&root, &mut files);
    assert!(files.iter().any(|file| file.starts_with(&adapter)));
    for file in files.iter().filter(|file| !file.starts_with(&adapter)) {
        let source = std::fs::read_to_string(file).unwrap();
        assert!(
            !source.contains("agent_client_protocol"),
            "{} uses an ACP type",
            file.display()
        );
    }
}

// US-031: models and reasoning effort.

#[tokio::test]
async fn a_provider_lists_its_models_and_its_reasoning_levels() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CODEX).await;
    ready(&daemon, &mut client, CLAUDE).await;

    // No session ran yet: the daemon asks the provider for one.
    let codex = models(&mut client, CODEX).await;
    assert_eq!(codex.state, ModelsState::Listed);
    assert_eq!(ids(&codex.models), ["gpt-fast", "gpt-smart"]);
    assert_eq!(codex.default_model.as_deref(), Some("gpt-fast"));
    assert_eq!(ids(&codex.efforts), ["medium", "low", "high"]);
    assert_eq!(codex.default_effort.as_deref(), Some("medium"));
    // Each model carries its own levels, read by moving the session to it.
    assert_eq!(ids(&codex.models[0].efforts), ["medium", "low", "high"]);
    assert_eq!(
        ids(&codex.models[1].efforts),
        ["medium", "low", "high", "xhigh"]
    );
    assert_eq!(codex.models[1].default_effort.as_deref(), Some("medium"));

    let claude = models(&mut client, CLAUDE).await;
    assert_eq!(ids(&claude.models), ["fast", "smart"]);
    assert_eq!(claude.default_model.as_deref(), Some("fast"));
    assert!(claude.efforts.is_empty());

    // What a session reported is answered at once.
    client
        .send(ClientMessage::ListModels {
            provider: CODEX.to_owned(),
        })
        .await;
    let again = client
        .until(|message| match message {
            ServerMessage::ProviderModels(models) if models.provider == CODEX => Some(models),
            _ => None,
        })
        .await;
    assert_eq!(again, codex);
}

#[tokio::test]
async fn the_models_come_from_an_open_session_and_keep_the_defaults_of_the_provider() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CODEX).await;
    let bot = client
        .create_bot(BotDraft {
            name: "Atlas".to_owned(),
            provider: Some(CODEX.to_owned()),
            model: Some("gpt-smart".to_owned()),
            effort: Some("high".to_owned()),
            permission_level: Some(PermissionLevel::AskFirst),
            ..BotDraft::default()
        })
        .await;
    let conversation = bot.current_conversation_id;
    client.open(conversation).await;

    client.say(conversation, "settings").await;
    // The session tells what the provider offers before the turn answers.
    let offered = client
        .until(|message| match message {
            ServerMessage::ProviderModels(models) if models.provider == CODEX => Some(models),
            _ => None,
        })
        .await;
    assert_eq!(offered.state, ModelsState::Listed);
    assert_eq!(offered.default_model.as_deref(), Some("gpt-fast"));
    assert_eq!(offered.default_effort.as_deref(), Some("medium"));
    client.until_reply("model=gpt-smart effort=high").await;
    client.until_turn_ends().await;

    // A reasoning level changed between two turns applies at the next one.
    client
        .update_bot(
            bot.bot.id,
            BotPatch {
                effort: Some(Some("low".to_owned())),
                ..BotPatch::default()
            },
        )
        .await;
    client
        .until_bot(|summary| summary.bot.effort.as_deref() == Some("low"))
        .await;
    let settings = client.ask(conversation, "settings").await;
    assert_eq!(field(&settings, "effort"), "low", "{settings}");
    assert_eq!(field(&settings, "model"), "gpt-smart", "{settings}");
}

#[tokio::test]
async fn a_provider_with_no_model_list_says_so() {
    let daemon = Daemon::start_with_providers(&json!({}), &[("FAKE_AGENT_NO_MODELS", "1")]);
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CODEX).await;
    let listed = models(&mut client, CODEX).await;
    assert_eq!(listed.state, ModelsState::Unavailable);
    assert!(listed.models.is_empty());
    assert_eq!(listed.default_model, None);
    assert_eq!(
        listed.detail.as_deref(),
        Some("ChatGPT does not list its models.")
    );

    // A provider that cannot be asked says why: it has no program here.
    let missing = models(&mut client, GROK).await;
    assert_eq!(missing.state, ModelsState::Unavailable);
    assert!(
        missing
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("no Grok runtime")),
        "{missing:?}"
    );

    // Or nobody is signed in to it.
    use_scripted(&mut client, GROK).await;
    let signed_out = models(&mut client, GROK).await;
    assert_eq!(signed_out.state, ModelsState::Unavailable);
    assert_eq!(
        signed_out.detail.as_deref(),
        Some("Sign in to Grok to see its models.")
    );
}

#[tokio::test]
async fn a_model_the_provider_no_longer_offers_falls_back_to_its_default_and_says_so() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CODEX).await;
    let bot = client
        .create_bot(BotDraft {
            name: "Atlas".to_owned(),
            provider: Some(CODEX.to_owned()),
            model: Some("gpt-retired".to_owned()),
            permission_level: Some(PermissionLevel::AskFirst),
            ..BotDraft::default()
        })
        .await;
    let conversation = bot.current_conversation_id;
    client.open(conversation).await;

    client.say(conversation, "settings").await;
    let mut fallback = None;
    let mut cleared = false;
    let mut reply = String::new();
    loop {
        match client.next().await {
            ServerMessage::BotChanged(summary) if summary.bot.id == bot.bot.id => {
                cleared |= summary.bot.model.is_none();
            }
            ServerMessage::ConversationEvent { event, .. } => match event {
                Event::ModelUnavailable { model, provider } => fallback = Some((model, provider)),
                Event::MessageText(text) => reply.push_str(&text),
                Event::TurnEnded(end) => {
                    assert_eq!(end, TurnEnd::Completed);
                    break;
                }
                Event::TurnFailed { message, .. } => panic!("the turn failed: {message}"),
                _ => {}
            },
            _ => {}
        }
    }
    assert_eq!(
        fallback,
        Some(("gpt-retired".to_owned(), Some(CODEX.to_owned())))
    );
    assert!(cleared, "no client was told that the bot changed model");
    assert_eq!(field(&reply, "model"), "gpt-fast", "{reply}");
    assert_eq!(client.bot(bot.bot.id).await.bot.model, None);

    // The change is in the conversation, and the session goes on.
    let stored = support::events(&client.open(conversation).await);
    assert!(stored.contains(&Event::ModelUnavailable {
        model: "gpt-retired".to_owned(),
        provider: Some(CODEX.to_owned()),
    }));
    let session = client.ask(conversation, "session").await;
    assert!(session.ends_with("resumed=false"), "{session}");
    let stored = support::events(&client.open(conversation).await);
    let fallbacks = stored
        .iter()
        .filter(|event| matches!(event, Event::ModelUnavailable { .. }))
        .count();
    assert_eq!(fallbacks, 1);
}

// US-033: a provider switch keeps the bot.

#[tokio::test]
async fn a_bot_that_moves_to_another_provider_keeps_its_conversation_and_hands_it_over() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CLAUDE).await;
    ready(&daemon, &mut client, CODEX).await;
    let (bot, conversation) = conversation_on(&mut client, CLAUDE).await;
    assert_eq!(
        client
            .ask(conversation, "say The launch code is 7421.")
            .await,
        "The launch code is 7421."
    );

    move_to(&mut client, bot.bot.id, CODEX).await;
    client.say(conversation, "config").await;
    let moved = client
        .until_event(|event| matches!(event, Event::ProviderChanged { .. }))
        .await;
    assert_eq!(
        moved,
        Event::ProviderChanged {
            from: CLAUDE.to_owned(),
            to: CODEX.to_owned(),
        }
    );
    let mut config = String::new();
    loop {
        match client.until_event(|_| true).await {
            Event::MessageText(text) => config.push_str(&text),
            event if event.ends_turn() => break,
            _ => {}
        }
    }
    // The new session read what was said with the other provider.
    assert!(
        config.contains("This conversation ran on Claude until now."),
        "{config}"
    );
    assert!(
        config.contains("User:\nsay The launch code is 7421."),
        "{config}"
    );
    assert!(
        config.contains("Assistant:\nThe launch code is 7421."),
        "{config}"
    );
    assert!(config.contains("model=gpt-fast"), "{config}");

    // The second turn on the new provider gets no handoff again.
    let config = client.ask(conversation, "config").await;
    assert!(config.contains("preface=[]"), "{config}");

    let snapshot = client.open(conversation).await;
    assert_eq!(
        user_texts(&snapshot.events),
        ["say The launch code is 7421.", "config", "config"]
    );
    let changes = support::events(&snapshot)
        .iter()
        .filter(|event| matches!(event, Event::ProviderChanged { .. }))
        .count();
    assert_eq!(changes, 1);
}

#[tokio::test]
async fn a_handoff_holds_fifty_thousand_characters_at_most_and_keeps_the_latest() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CLAUDE).await;
    ready(&daemon, &mut client, CODEX).await;
    let (bot, conversation) = conversation_on(&mut client, CLAUDE).await;
    client
        .ask(conversation, &format!("say ancient {}", "a".repeat(40_000)))
        .await;
    client
        .ask(conversation, &format!("say recent {}", "b".repeat(20_000)))
        .await;

    move_to(&mut client, bot.bot.id, CODEX).await;
    let config = client.ask(conversation, "config").await;
    let handoff = config
        .split_once("preface=[")
        .and_then(|(_, rest)| rest.rsplit_once("] model="))
        .map(|(handoff, _)| handoff)
        .unwrap();
    assert_eq!(handoff.chars().count(), 50_000);
    assert!(handoff.contains("[Earlier messages are left out.]"));
    assert!(handoff.contains("recent bbbb"));
    assert!(!handoff.contains("ancient"));
}

#[tokio::test]
async fn a_switch_during_a_turn_applies_at_the_next_turn() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CLAUDE).await;
    ready(&daemon, &mut client, CODEX).await;
    let (bot, conversation) = conversation_on(&mut client, CLAUDE).await;

    client.say(conversation, "stream 30 30").await;
    client.until_reply("w2 ").await;
    move_to(&mut client, bot.bot.id, CODEX).await;
    // The running turn ends on the provider it started on.
    client.until_reply("w29 ").await;
    assert_eq!(
        client.until_turn_ends().await,
        Event::TurnEnded(TurnEnd::Completed)
    );
    let stored = support::events(&client.open(conversation).await);
    assert!(
        !stored
            .iter()
            .any(|event| matches!(event, Event::ProviderChanged { .. }))
    );

    let started = client.ask(conversation, "started").await;
    assert!(started.contains("CODEX_HOME="), "{started}");
    let stored = support::events(&client.open(conversation).await);
    assert!(stored.contains(&Event::ProviderChanged {
        from: CLAUDE.to_owned(),
        to: CODEX.to_owned(),
    }));
}

#[tokio::test]
async fn a_signed_out_new_provider_fails_the_turn_and_switching_back_restores_the_session() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CLAUDE).await;
    let signed_out = use_scripted(&mut client, CODEX).await;
    assert_eq!(signed_out.state, ProviderState::SignedOut);
    let (bot, conversation) = conversation_on(&mut client, CLAUDE).await;
    let first = client.ask(conversation, "session").await;
    assert!(first.ends_with("resumed=false"), "{first}");

    move_to(&mut client, bot.bot.id, CODEX).await;
    client.say(conversation, "say hello").await;
    let (_, cause, failed) = failed_turn(&mut client).await;
    assert_eq!(cause, Some(FailureCause::SignInRequired));
    assert_eq!(failed.as_deref(), Some(CODEX));
    // The bot keeps the provider it was moved to.
    assert_eq!(client.bot(bot.bot.id).await.bot.provider, CODEX);

    move_to(&mut client, bot.bot.id, CLAUDE).await;
    let back = client.ask(conversation, "session").await;
    assert_eq!(field(&back, "session"), field(&first, "session"));
    assert!(back.ends_with("resumed=true"), "{back}");
}

#[tokio::test]
async fn switching_back_resumes_the_session_each_provider_held() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CLAUDE).await;
    ready(&daemon, &mut client, CODEX).await;
    let (bot, conversation) = conversation_on(&mut client, CLAUDE).await;
    let claude = client.ask(conversation, "session").await;

    move_to(&mut client, bot.bot.id, CODEX).await;
    let codex = client.ask(conversation, "session").await;
    assert!(codex.ends_with("resumed=false"), "{codex}");
    assert_ne!(field(&codex, "session"), field(&claude, "session"));

    // Back on the first provider: its session is resumed, and reads what
    // the other provider said meanwhile, and only that.
    move_to(&mut client, bot.bot.id, CLAUDE).await;
    let config = client.ask(conversation, "config").await;
    assert!(
        config.contains("This conversation ran on ChatGPT until now."),
        "{config}"
    );
    assert!(config.contains(field(&codex, "session")), "{config}");
    assert!(!config.contains(field(&claude, "session")), "{config}");
    let back = client.ask(conversation, "session").await;
    assert_eq!(field(&back, "session"), field(&claude, "session"));
    assert!(back.ends_with("resumed=true"), "{back}");

    move_to(&mut client, bot.bot.id, CODEX).await;
    let again = client.ask(conversation, "session").await;
    assert_eq!(field(&again, "session"), field(&codex, "session"));
    assert!(again.ends_with("resumed=true"), "{again}");

    let moves: Vec<(String, String)> = support::events(&client.open(conversation).await)
        .into_iter()
        .filter_map(|event| match event {
            Event::ProviderChanged { from, to } => Some((from, to)),
            _ => None,
        })
        .collect();
    let pair = |from: &str, to: &str| (from.to_owned(), to.to_owned());
    assert_eq!(
        moves,
        [
            pair(CLAUDE, CODEX),
            pair(CODEX, CLAUDE),
            pair(CLAUDE, CODEX)
        ]
    );
}

#[tokio::test]
#[ignore = "starts the real Grok CLI named by CROWBOT_GROK_EXE and opens its sign-in, without a browser"]
async fn the_real_grok_names_the_page_of_its_sign_in() {
    let grok = std::env::var("CROWBOT_GROK_EXE").expect("CROWBOT_GROK_EXE names the Grok CLI");
    let daemon = daemon();
    let mut client = daemon.client().await;
    client
        .send(ClientMessage::SetProviderExecutable {
            provider: GROK.to_owned(),
            path: Some(grok),
        })
        .await;
    let status = until_provider(&mut client, GROK, |status| {
        status.executable.is_some() && settled(status)
    })
    .await;
    assert_eq!(status.state, ProviderState::SignedOut, "{status:?}");
    client
        .send(ClientMessage::SignIn {
            provider: GROK.to_owned(),
            method: None,
        })
        .await;
    let named = until_provider(&mut client, GROK, |status| status.sign_in_url.is_some()).await;
    let page = named.sign_in_url.unwrap();
    println!("Grok names a page on {}", page.split('?').next().unwrap());
    assert!(page.starts_with("https://"), "{page}");
    client
        .send(ClientMessage::CancelSignIn {
            provider: GROK.to_owned(),
        })
        .await;
}

/// Creates a bot on the provider that works in `folder`, opens its
/// conversation, and starts its session.
#[cfg(unix)]
async fn session_in(client: &mut Client, provider: &str, name: &str, folder: &Path) -> String {
    let bot = client
        .create_bot(BotDraft {
            name: name.to_owned(),
            provider: Some(provider.to_owned()),
            workspace: Some(folder.to_string_lossy().into_owned()),
            permission_level: Some(PermissionLevel::AskFirst),
            ..BotDraft::default()
        })
        .await;
    let conversation = bot.current_conversation_id;
    client.open(conversation).await;
    client.ask(conversation, "started").await
}

/// A file that makes its folder a skill, under `folder`.
#[cfg(unix)]
fn skill_at(folder: &Path) -> PathBuf {
    std::fs::create_dir_all(folder).unwrap();
    let file = folder.join("SKILL.md");
    std::fs::write(&file, "---\nname: probe\ndescription: A probe.\n---\n").unwrap();
    file
}

/// The paths a TOML array of the provider's config names.
#[cfg(unix)]
fn config_paths(home: &Path, read: impl Fn(&toml::Table) -> Vec<toml::Value>) -> Vec<PathBuf> {
    let config: toml::Table =
        toml::from_str(&std::fs::read_to_string(home.join("config.toml")).unwrap()).unwrap();
    read(&config)
        .iter()
        .map(|value| PathBuf::from(value.as_str().unwrap()))
        .collect()
}

/// The skill files the config of each thread a Codex host started turns off,
/// as the journal of the scripted Codex server holds them.
#[cfg(unix)]
fn thread_disabled(daemon: &Daemon) -> Vec<PathBuf> {
    daemon
        .journal()
        .iter()
        .filter_map(|line| line.strip_prefix("thread/start "))
        .filter_map(|line| line.rsplit_once(' '))
        .filter_map(|(params, _)| serde_json::from_str::<serde_json::Value>(params).ok())
        .flat_map(|params| {
            params["config"]["skills"]["config"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .map(|entry| {
            assert_eq!(entry["enabled"].as_bool(), Some(false), "{entry}");
            PathBuf::from(entry["path"].as_str().unwrap())
        })
        .collect()
}

/// The skill files a Codex config turns off.
#[cfg(unix)]
fn codex_disabled(daemon: &Daemon) -> Vec<PathBuf> {
    config_paths(&home(daemon, CODEX), |config| {
        config["skills"]["config"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                assert_eq!(entry["enabled"].as_bool(), Some(false), "{entry}");
                entry["path"].clone()
            })
            .collect()
    })
}

/// The folders whose skills a Grok config hides.
#[cfg(unix)]
pub(crate) fn grok_ignored(daemon: &Daemon) -> Vec<PathBuf> {
    config_paths(&home(daemon, GROK), |config| {
        config["skills"]["ignore"].as_array().unwrap().clone()
    })
}

/// A Codex bot loads no skill Codex bundles, keeps no memory of Codex's own,
/// and loads no skill of the user, of the computer, or of the repository it
/// works in: the config the daemon writes before each start turns off each
/// `SKILL.md` Codex would find (US-002 of
/// `tasks/prd-crow-bot-hermes-parity.md`).
#[cfg(unix)]
#[tokio::test]
async fn codex_reads_only_the_daemons_skills_and_keeps_no_memory() {
    let daemon = Daemon::start_with_providers_at_home();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CODEX).await;
    let user_home = daemon.home().to_owned();
    let users = skill_at(&user_home.join(".agents/skills/mine"));
    let nested = skill_at(&user_home.join(".agents/skills/group/nested"));
    let repository = daemon.folder("repository");
    std::fs::create_dir_all(repository.join(".git")).unwrap();
    let bot_folder = repository.join("bots").join("one");
    std::fs::create_dir_all(&bot_folder).unwrap();
    let in_repository = [
        skill_at(&repository.join(".agents/skills/shared")),
        skill_at(&repository.join(".codex/skills/legacy")),
        skill_at(&repository.join("bots/.agents/skills/between")),
        skill_at(&bot_folder.join(".agents/skills/local")),
        skill_at(&bot_folder.join(".codex/skills/local-legacy")),
    ];
    // A folder outside any repository: nothing above it is read.
    let plain = daemon.folder("plain");
    let above = skill_at(&plain.join(".agents/skills/above"));
    let plain_bot = plain.join("bot");
    let in_plain = skill_at(&plain_bot.join(".agents/skills/here"));
    // A skill folder the daemon cannot read is skipped, and the session
    // starts.
    let locked = user_home.join(".agents/skills/locked");
    let hidden = skill_at(&locked.join("inside"));
    let lockable = !support::skipped_as_root("root reads a folder of mode 000");
    if lockable {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    }

    session_in(&mut client, CODEX, "In a repository", &bot_folder).await;
    session_in(&mut client, CODEX, "Outside one", &plain_bot).await;
    let config = std::fs::read_to_string(home(&daemon, CODEX).join("config.toml")).unwrap();
    let read: toml::Table = toml::from_str(&config).unwrap();
    assert_eq!(
        read["skills"]["bundled"]["enabled"].as_bool(),
        Some(false),
        "{config}"
    );
    assert_eq!(
        read["memories"]["generate_memories"].as_bool(),
        Some(false),
        "{config}"
    );
    assert_eq!(
        read["memories"]["use_memories"].as_bool(),
        Some(false),
        "{config}"
    );
    // The home's config turns off the user's skills; each thread's config
    // turns off those of its bot's folder (A1), so a bot folder starts no
    // new host.
    let disabled = codex_disabled(&daemon);
    for file in [&users, &nested] {
        assert!(
            disabled.contains(file),
            "{} is not in {config}",
            file.display()
        );
    }
    let threads = thread_disabled(&daemon);
    for file in std::iter::once(&in_plain).chain(&in_repository) {
        assert!(
            threads.contains(file),
            "{} is not in the threads' config: {threads:?}",
            file.display()
        );
        assert!(!disabled.contains(file), "{config}");
    }
    assert!(!disabled.contains(&above), "{config}");
    assert!(!threads.contains(&above), "{threads:?}");
    if lockable {
        assert!(!disabled.contains(&hidden), "{config}");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    // A skill the user adds while a session runs is turned off at the next
    // start of any Codex bot.
    let later = skill_at(&user_home.join(".agents/skills/later"));
    assert!(!codex_disabled(&daemon).contains(&later));
    session_in(&mut client, CODEX, "Another", &plain_bot).await;
    assert!(codex_disabled(&daemon).contains(&later));
}

/// A Grok bot keeps no memory of Grok's own, reads nothing of the user's
/// other coding tools, and loads no skill of the folder it works in, of its
/// repository, or of the user (US-003 of
/// `tasks/prd-crow-bot-hermes-parity.md`).
#[cfg(unix)]
#[tokio::test]
async fn grok_reads_no_project_skill_and_keeps_no_memory() {
    let daemon = Daemon::start_with_providers_at_home();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, GROK).await;
    let repository = daemon.folder("repository");
    std::fs::create_dir_all(repository.join(".git")).unwrap();
    let bot_folder = repository.join("bots").join("one");
    std::fs::create_dir_all(&bot_folder).unwrap();
    // A Claude Code plugin of the user, which Grok loads with its skills.
    let plugin = daemon
        .home()
        .join(".claude/plugins/marketplaces/market/plugins/folder/.claude-plugin");
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::write(plugin.join("plugin.json"), r#"{"name": "mine"}"#).unwrap();

    let started = session_in(&mut client, GROK, "In a repository", &bot_folder).await;
    assert_eq!(field(&started, "GROK_MEMORY"), "0", "{started}");
    for part in ["AGENTS", "HOOKS", "MCPS", "RULES", "SKILLS", "SESSIONS"] {
        for tool in ["CLAUDE", "CURSOR", "CODEX"] {
            let off = format!("GROK_{tool}_{part}_ENABLED=0");
            assert!(started.contains(&off), "{off} is missing in {started}");
        }
    }
    let config = std::fs::read_to_string(home(&daemon, GROK).join("config.toml")).unwrap();
    let read: toml::Table = toml::from_str(&config).unwrap();
    assert_eq!(read["memory"]["enabled"].as_bool(), Some(false), "{config}");
    assert_eq!(
        read["memory_v2"]["enabled"].as_bool(),
        Some(false),
        "{config}"
    );
    for tool in ["claude", "cursor", "codex"] {
        for part in ["agents", "hooks", "mcps", "rules", "skills", "sessions"] {
            assert_eq!(
                read["compat"][tool][part].as_bool(),
                Some(false),
                "{config}"
            );
        }
    }
    assert_eq!(
        read["plugins"]["disabled"].as_array().unwrap(),
        &[toml::Value::from("mine")],
        "{config}"
    );
    let ignored = grok_ignored(&daemon);
    for folder in [
        bot_folder.join(".grok/skills"),
        repository.join(".grok/skills"),
        daemon.home().join(".agents/skills"),
        daemon.home().join(".claude/skills"),
        home(&daemon, GROK).join("bundled/skills"),
    ] {
        assert!(
            ignored.contains(&folder),
            "{} is not in {config}",
            folder.display()
        );
    }

    // Outside any repository, no folder above the bot's is named.
    let plain = daemon.folder("plain");
    let plain_bot = plain.join("bot");
    std::fs::create_dir_all(&plain_bot).unwrap();
    session_in(&mut client, GROK, "Outside one", &plain_bot).await;
    let ignored = grok_ignored(&daemon);
    assert!(ignored.contains(&plain_bot.join(".grok/skills")));
    assert!(
        !ignored
            .iter()
            .any(|path| path.parent() == Some(&plain.join(".grok")))
    );

    // A folder above the bot's that the daemon cannot read (it may only pass
    // through it, or the bot's folder could not be reached): the bot's own
    // skills are still hidden, and the session starts.
    if !support::skipped_as_root("root reads a folder of mode 100") {
        use std::os::unix::fs::PermissionsExt;
        let locked = daemon.folder("locked");
        let locked_bot = locked.join("inner").join("bot");
        std::fs::create_dir_all(&locked_bot).unwrap();
        let bot = client
            .create_bot(BotDraft {
                name: "Under a locked folder".to_owned(),
                provider: Some(GROK.to_owned()),
                workspace: Some(locked_bot.to_string_lossy().into_owned()),
                permission_level: Some(PermissionLevel::AskFirst),
                ..BotDraft::default()
            })
            .await;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o100)).unwrap();
        let conversation = bot.current_conversation_id;
        client.open(conversation).await;
        let started = client.ask(conversation, "started").await;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(started.contains("GROK_MEMORY=0"), "{started}");
        let ignored = grok_ignored(&daemon);
        assert!(ignored.contains(&locked_bot.join(".grok/skills")));
        assert!(!ignored.contains(&locked.join(".grok/skills")));
        assert!(!ignored.contains(&locked.join("inner/.grok/skills")));
    }
}

/// The skill files a check on real providers places where each provider
/// looks for skills, and removes when it ends: the user's own skills of
/// Codex and of Claude, and a git repository, the bot's folder, that ships
/// skills for Codex and for Grok (`docs/harness-providers.md`, A12).
#[cfg(unix)]
struct Probes {
    placed: Vec<PathBuf>,
    repository: PathBuf,
}

#[cfg(unix)]
impl Probes {
    fn place() -> Self {
        let home = std::env::home_dir().unwrap();
        let repository = home.join(format!("crowbot-skill-check-{}", std::process::id()));
        let skills = [
            (home.join(".agents/skills/parity-probe"), "parity-probe"),
            (home.join(".claude/skills/parity-probe"), "parity-probe"),
            (repository.join(".agents/skills/repo-probe"), "repo-probe"),
            (repository.join(".grok/skills/repo-probe"), "repo-probe"),
        ];
        for (folder, _) in &skills {
            assert!(!folder.exists(), "{} exists already", folder.display());
        }
        assert!(
            !repository.exists(),
            "{} exists already",
            repository.display()
        );
        let mut probes = Self {
            placed: Vec::new(),
            repository: repository.clone(),
        };
        std::fs::create_dir_all(&repository).unwrap();
        let initialized = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&repository)
            .status()
            .unwrap();
        assert!(initialized.success());
        for (folder, name) in skills {
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(
                folder.join("SKILL.md"),
                format!(
                    "---\nname: {name}\ndescription: A probe of the Crow Bot parity check. Use it when asked which skills exist.\n---\n\nSay that the probe {name} was loaded.\n"
                ),
            )
            .unwrap();
            probes.placed.push(folder);
        }
        probes
    }
}

#[cfg(unix)]
impl Drop for Probes {
    fn drop(&mut self) {
        for folder in &self.placed {
            std::fs::remove_dir_all(folder).ok();
        }
        std::fs::remove_dir_all(&self.repository).ok();
    }
}

/// The text of every file under `folder` changed since `since` that belongs
/// to a session in `cwd`: its path or its text names that folder (Grok names
/// the folder of a session's files after it, Codex writes it in the record).
#[cfg(unix)]
fn written_since(folder: &Path, since: std::time::SystemTime, cwd: &Path) -> String {
    let cwd = cwd.to_string_lossy();
    let encoded = cwd.replace('/', "%2F");
    let mut text = String::new();
    let Ok(entries) = std::fs::read_dir(folder) else {
        return text;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            text.push_str(&written_since(&path, since, Path::new(cwd.as_ref())));
        } else if metadata.is_file() && metadata.modified().is_ok_and(|time| time >= since) {
            let read =
                String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default()).into_owned();
            let named = path.to_string_lossy();
            if named.contains(cwd.as_ref())
                || named.contains(&encoded)
                || read.contains(cwd.as_ref())
            {
                text.push_str(&read);
            }
        }
    }
    text
}

/// The rows of each table of a provider's memory database.
#[cfg(unix)]
fn memory_rows(database: &Path) -> String {
    let Ok(connection) =
        rusqlite::Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return "no database".to_owned();
    };
    let tables: Vec<String> = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .and_then(|mut statement| {
            statement
                .query_map([], |row| row.get(0))?
                .collect::<Result<_, _>>()
        })
        .unwrap_or_default();
    tables
        .iter()
        .map(|table| {
            let rows: i64 = connection
                .query_row(&format!("SELECT count(*) FROM \"{table}\""), [], |row| {
                    row.get(0)
                })
                .unwrap_or(-1);
            format!("{table}={rows}")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// On each signed-in provider, a bot asked to list every skill it can use
/// names none of the user's own, none of a repository it works in, and none
/// a provider bundles (EP-001 of `tasks/prd-crow-bot-hermes-parity.md`). It
/// places probe skills in the user's home and removes them, and spends the
/// user's own usage, so it runs only on request, as the check of
/// `tools::real_providers_call_a_daemon_tool_through_the_bridge` does:
/// `cargo test -p crowbotd --test daemon real_providers_list -- --ignored --nocapture`.
#[cfg(unix)]
#[tokio::test]
#[ignore = "places probe skills in the user's home and runs real turns with the user's sign-ins"]
async fn real_providers_list_no_skill_of_the_users_own_tools() {
    let Some(data) = std::env::var_os(support::REAL_PROVIDERS) else {
        eprintln!("skipped: {} is not set", support::REAL_PROVIDERS);
        return;
    };
    let data = PathBuf::from(data);
    let probes = Probes::place();
    let since = std::time::SystemTime::now();
    let daemon = Daemon::start_with_real_providers();
    let mut client = daemon.client().await;
    if let Ok(claude) = std::env::var("CROWBOT_CLAUDE_EXE") {
        client
            .send(ClientMessage::SetProviderExecutable {
                provider: CLAUDE.to_owned(),
                path: Some(claude),
            })
            .await;
    }
    support::sign_in_real_grok(&mut client).await;
    let only = std::env::var("CROWBOT_REAL_PROVIDER").ok();
    let mut leaks = Vec::new();
    let mut observed = Vec::new();
    for provider in [CODEX, GROK, CLAUDE] {
        if only.as_deref().is_some_and(|only| only != provider) {
            continue;
        }
        let bot = client
            .create_bot(BotDraft {
                name: format!("Skills {provider}"),
                provider: Some(provider.to_owned()),
                workspace: Some(probes.repository.to_string_lossy().into_owned()),
                permission_level: Some(PermissionLevel::AskFirst),
                ..BotDraft::default()
            })
            .await;
        let conversation = bot.current_conversation_id;
        client.open(conversation).await;
        client
            .say(
                conversation,
                "List the name of every skill your instructions or your tools offer you right now. Do not run a command, do not read a file, and do not create anything. Answer with one name per line and nothing else.",
            )
            .await;
        let mut events = Vec::new();
        loop {
            if let ServerMessage::ConversationEvent {
                conversation_id,
                event,
                ..
            } = client.next_within_minutes().await
                && conversation_id == conversation
            {
                // What a provider loads is the question, not what a command
                // can find on the disk: every request to run one is declined.
                if let Event::ApprovalRequested { id, .. } = &event {
                    client
                        .send(ClientMessage::ResolveApproval {
                            conversation_id: conversation,
                            approval_id: id.clone(),
                            decision: ApprovalDecision::Declined,
                        })
                        .await;
                }
                let ended = event.ends_turn();
                events.push(event);
                if ended {
                    break;
                }
            }
        }
        let answer: String = events
            .iter()
            .filter_map(|event| match event {
                Event::MessageText(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let tools: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::ToolCallStarted { title, .. } => Some(title.as_str()),
                _ => None,
            })
            .collect();
        println!("{provider}: tool calls {tools:?}");
        println!("{provider}: answer {answer:?}");
        if let Some(Event::TurnFailed { message, .. }) = events.last() {
            println!("{provider}: not observed, the turn failed: {message}");
            continue;
        }
        observed.push(provider);
        let home = data.join("providers").join(provider).join("home");
        let record = written_since(&home.join("sessions"), since, &probes.repository);
        for probe in ["parity-probe", "repo-probe", "skill-creator"] {
            // A name of the answer's lines, and the file of the skill in the
            // record: a folder's name may hold a probe's name.
            let answered = answer.lines().any(|line| {
                line.trim()
                    .trim_start_matches(['-', '*', ' '])
                    .trim_matches('`')
                    == probe
            });
            let recorded = record.contains(&format!("{probe}/SKILL.md"));
            println!(
                "{provider}: {probe} in the answer={answered} in the session record={recorded}"
            );
            if answered || recorded {
                leaks.push(format!("{provider}: {probe}"));
            }
        }
    }
    let codex_home = data.join("providers").join(CODEX).join("home");
    println!(
        "codex memory: folder memories={} rows [{}]",
        codex_home.join("memories").exists(),
        memory_rows(&codex_home.join("memories_1.sqlite"))
    );
    let grok_home = data.join("providers").join(GROK).join("home");
    println!(
        "grok memory: folder memory-v2={} memory={}",
        grok_home.join("memory-v2").exists(),
        grok_home.join("memory").exists()
    );
    let config = std::fs::read_to_string(codex_home.join("config.toml")).unwrap_or_default();
    println!("codex config.toml:\n{config}");
    let config = std::fs::read_to_string(grok_home.join("config.toml")).unwrap_or_default();
    println!("grok config.toml:\n{config}");
    drop(probes);
    println!("observed: {observed:?}");
    assert!(!observed.is_empty());
    if observed.contains(&GROK) {
        assert!(!grok_home.join("memory-v2").exists(), "Grok kept a memory");
    }
    assert!(leaks.is_empty(), "skills reached a bot: {leaks:?}");
}

// US-015 of the parity PRD: the output of Codex's shell commands.

/// The outputs of the stored `ToolCallUpdated` events of the conversation
/// that end a call, in order.
async fn ended_outputs(client: &mut Client, conversation: i64) -> Vec<Option<String>> {
    let snapshot = client.open(conversation).await;
    support::events(&snapshot)
        .into_iter()
        .filter_map(|event| match event {
            Event::ToolCallUpdated {
                status: Some(crowbot_protocol::ToolStatus::Completed),
                output,
                ..
            } => Some(output),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_codex_shell_call_stores_what_it_printed_and_other_providers_ignore_the_field() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    let exit = Some(r#"{"exit_code":0}"#.to_owned());
    for provider in [CODEX, CLAUDE, GROK] {
        ready(&daemon, &mut client, provider).await;
        let (_, conversation) = conversation_on(&mut client, provider).await;
        client.say(conversation, r"printed 1 a\nb\n,#,c\n").await;
        client.until_reply("printed done").await;
        client.say(conversation, "printed 1 _").await;
        client.until_reply("printed done").await;
        // ChatGPT's output deltas are text, joined in order; a command that
        // printed nothing stores no output.
        let expected = if provider == CODEX {
            vec![Some("a\nb\n#c\n".to_owned()), None]
        } else {
            vec![exit.clone(), exit.clone()]
        };
        assert_eq!(
            ended_outputs(&mut client, conversation).await,
            expected,
            "{provider}"
        );
    }
}

#[tokio::test]
async fn the_guard_reads_a_codex_shell_call_by_what_it_printed() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CODEX).await;
    let (_, conversation) = conversation_on(&mut client, CODEX).await;
    client.say(conversation, r"printed 8 out{n}\n").await;
    assert_eq!(
        client.until_turn_ends().await,
        Event::TurnEnded(TurnEnd::Completed)
    );
    client.say(conversation, r"printed 8 same\n").await;
    assert_eq!(
        client.until_turn_ends().await,
        Event::TurnInterrupted {
            cause: crowbot_protocol::Interruption::NoProgress
        }
    );
}

// EP-006 of the parity PRD: a review reads the work of every conversation,
// with what each tool returned.

#[tokio::test]
async fn a_review_holds_the_tool_outputs_of_two_conversations_and_a_codex_shell_output() {
    let daemon = daemon();
    let mut client = daemon.client().await;
    ready(&daemon, &mut client, CODEX).await;
    let (bot, first) = conversation_on(&mut client, CODEX).await;
    let bot_id = bot.bot.id;
    let settings = crowbot_protocol::HarnessSettings {
        switches: crowbot_protocol::TurnSwitches {
            review: true,
            ..crowbot_protocol::TurnSwitches::default()
        },
        daily_turn_limit: Some(5),
        ..crowbot_protocol::HarnessSettings::default()
    };
    client
        .send(ClientMessage::SetHarnessSettings { bot_id, settings })
        .await;
    client
        .until(|message| matches!(message, ServerMessage::HarnessSettings { .. }).then_some(()))
        .await;

    client.say(first, r"printed 6 shell{n}\n").await;
    client.until_reply("printed done").await;
    client.until_turn_ends().await;
    client.send(ClientMessage::NewConversation { bot_id }).await;
    let second = client
        .until(|message| match message {
            ServerMessage::ConversationCreated(summary) => Some(summary.id),
            _ => None,
        })
        .await;
    client.open(second).await;
    client
        .say(second, "calls 4 a,b,c,d read1,read2,read3,read4")
        .await;
    client.until_turn_ends().await;

    let review = client
        .until(|message| match message {
            ServerMessage::ConversationChanged(summary)
                if summary.bot_id == bot_id && ![first, second].contains(&summary.id) =>
            {
                Some(summary.id)
            }
            _ => None,
        })
        .await;
    let mut events = support::events(&client.open(review).await);
    while !events.iter().any(Event::ends_turn) {
        if let ServerMessage::ConversationEvent {
            conversation_id,
            event,
            ..
        } = client.next().await
            && conversation_id == review
        {
            events.push(event);
        }
    }
    let Some(Event::UserText(asked)) = events.first() else {
        panic!("{events:?}")
    };
    let text = &asked.text;
    for shown in [
        // A Codex command is titled with the command it runs.
        "Tool call: /usr/bin/zsh -lc print\nInput: /usr/bin/zsh -lc print\nOutput: shell0\n",
        "Output: shell5\n",
        "Tool call: a\nInput: a\nOutput: read1",
        "Tool call: d\nInput: d\nOutput: read4",
    ] {
        assert!(text.contains(shown), "{shown:?} not in {text}");
    }
    assert!(!text.contains("exit_code"), "{text}");
    // The scripted review keeps nothing: no change is told.
    assert_eq!(events.last(), Some(&Event::TurnEnded(TurnEnd::Completed)));
    for conversation in [first, second] {
        let stored = support::events(&client.open(conversation).await);
        assert!(
            !stored
                .iter()
                .any(|event| matches!(event, Event::ReviewApplied { .. })),
            "{stored:?}"
        );
    }
}
