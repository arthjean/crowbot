pub mod acp;
pub mod claude;
pub mod codex;
pub mod grok;
pub mod skill_roots;
pub mod start_clock;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use acp::host::{HostAgent, HostLease};
use acp::{AgentEvent, SessionCommand, SessionConfig, SessionFailure};

/// Runs one session on the host its lease holds, in the protocol that host
/// speaks: ACP for Claude, Grok, and a custom agent, Codex's own for a
/// native Codex host. The lease is held until the session ends.
pub async fn run_session(
    lease: HostLease,
    config: SessionConfig,
    first: Vec<SessionCommand>,
    commands: UnboundedReceiver<SessionCommand>,
    events: UnboundedSender<AgentEvent>,
) -> Result<(), SessionFailure> {
    match lease.agent.clone() {
        HostAgent::Acp(_) => acp::run_session(lease, config, first, commands, events).await,
        HostAgent::AppServer(live) => {
            let ran =
                codex::app_server::thread::run_thread(live, config, first, commands, events).await;
            drop(lease);
            ran
        }
    }
}
