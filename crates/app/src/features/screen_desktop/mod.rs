//! Desktop control: the one app-wide grant that lets an agent's
//! `gentle-screen` input reach the user's apps, not only the ones it
//! launched. The grant lives only here, in the running app's memory, and
//! only the user starts it; `gentle-screen` asks before each input
//! ([`request`]) and any failure to ask is a refusal. The rules are
//! `gentle_core::screen_desktop`.

use std::time::Instant;

use gentle_core::screen_desktop::{self as rules, Request, Session};
use gpui_kit::{App, Global};

struct DesktopControl {
    session: Session,
    /// Times are milliseconds since this, so a clock change can't stretch
    /// a grant.
    started: Instant,
}

impl Global for DesktopControl {}

pub fn init(cx: &mut App) {
    cx.set_global(DesktopControl {
        session: Session::default(),
        started: Instant::now(),
    });
}

impl DesktopControl {
    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }
}

/// Answer one `gentle-screen` request. A risky input waits for a
/// confirmation, which this answer never gives on its own: until the user
/// confirms, it is declined.
pub fn request(
    request: serde_json::Value,
    reply: std::sync::mpsc::Sender<serde_json::Value>,
    cx: &mut App,
) {
    let answer = match serde_json::from_value::<Request>(request) {
        Ok(request) => {
            let control = cx.global::<DesktopControl>();
            rules::reply(&rules::answer(
                &control.session,
                control.now_ms(),
                std::process::id(),
                &request,
            ))
        }
        Err(e) => gentle_core::screen::error("bad_request", e.to_string()),
    };
    let _ = reply.send(answer);
}
