//! Runs the real `crowbotd` binary against a scripted ACP agent
//! (`examples/fake_acp_agent.rs`) and talks to it over its real endpoint.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod approvals;
mod bots;
mod checkpoints;
mod claude;
mod codex_contract;
mod codex_native;
mod conversation;
mod delegation;
mod endpoint;
mod goals;
#[cfg(target_os = "linux")]
mod guard;
mod hosts;
mod learning;
mod lost_sessions;
mod memory;
mod prompt;
mod providers;
mod queue;
mod recall;
mod recovery;
mod routines;
mod runtimes;
#[cfg(target_os = "linux")]
mod service;
mod session_start;
mod settings;
mod shell;
#[cfg(unix)]
mod signals;
mod skills;
mod startup;
mod stop;
mod stops;
mod support;
mod tools;
mod turns;
mod warm;
