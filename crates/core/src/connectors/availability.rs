//! Provider-independent connector eligibility for an agent session.

use crate::backend::Backend;
use crate::remote_machines::THIS_MACHINE;

/// How the agent is hosted, established from trusted session state.
#[derive(Clone, Copy, Debug)]
pub enum Origin<'a> {
    /// A process launched directly by this desktop.
    DirectProcess,
    /// An agent hosted by the server identified by its machine key.
    Server(&'a str),
}

/// Whether a session may use connectors; this alone does not enforce access.
///
/// Supply the actual backend fixed for the agent, never a saved preference or
/// fallback, and its trusted execution origin (not the connecting client's
/// location). Use `None` for unknown or untrusted facts. A server key must come
/// from the trusted connection, not a request. `host_os` is this host's OS as
/// in `std::env::consts::OS`. Recheck at registration and execution.
pub fn eligible(backend: Option<&Backend>, origin: Option<Origin<'_>>, host_os: &str) -> bool {
    let here = match origin {
        Some(Origin::DirectProcess) => true,
        Some(Origin::Server(machine)) => machine == THIS_MACHINE,
        None => false,
    };
    if !here {
        return false;
    }
    match backend {
        Some(Backend::Local) => matches!(host_os, "windows" | "linux" | "macos"),
        Some(Backend::Wsl { .. }) => host_os == "windows",
        Some(Backend::Command { .. }) | None => false,
    }
}
