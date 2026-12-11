//! Desktop control: the one app-wide grant that lets an agent's
//! `gentle-screen` input reach the user's apps, not only the ones it
//! launched. The grant lives only here, in the running app's memory, and
//! only the user starts it; `gentle-screen` asks before each input
//! ([`request`]) and any failure to ask is a refusal. The rules are
//! `gentle_core::screen_desktop`.

use std::time::{SystemTime, UNIX_EPOCH};

use gentle_core::screen_desktop::{self as rules, Request, Session};
use gpui_kit::{App, Global};

#[derive(Default)]
struct DesktopControl {
    session: Session,
}

impl Global for DesktopControl {}

pub fn init(cx: &mut App) {
    cx.set_global(DesktopControl::default());
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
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
            let session = &cx.global::<DesktopControl>().session;
            rules::reply(&rules::answer(
                session,
                now_ms(),
                std::process::id(),
                &request,
            ))
        }
        Err(e) => gentle_core::screen::error("bad_request", e.to_string()),
    };
    let _ = reply.send(answer);
}
