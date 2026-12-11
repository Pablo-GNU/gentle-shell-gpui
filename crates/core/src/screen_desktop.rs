//! `gentle-screen`'s desktop-control mode: the grant the user gives in the
//! app so an agent's input may reach any app, not only the ones
//! `gentle-screen launch` started (see [`crate::screen::may_drive`]).
//!
//! The grant lasts [`SESSION_MS`] and ends at once with Stop, the panic
//! shortcut or its timeout; every end bumps the epoch, so input asked for
//! under an earlier grant is refused. Yolo mode (skip risky-action
//! confirmations for [`YOLO_MS`]) has its own switch; Stop leaves it on,
//! panic turns it off. Ported from Gentle Dot's computer-control session.

use crate::screen_blocklist::{AppIdentity, blocked_reason};

pub const SESSION_MS: u64 = 30 * 60 * 1000;
pub const YOLO_MS: u64 = 60 * 60 * 1000;

/// Why a grant ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Stopped,
    Panic,
    Timeout,
}

#[derive(Debug, Default)]
pub struct Session {
    ends_at: Option<u64>,
    epoch: u64,
    yolo_ends_at: Option<u64>,
}

impl Session {
    pub fn is_active(&self, now_ms: u64) -> bool {
        self.ends_at.is_some_and(|end| now_ms < end)
    }

    /// When the grant ends, while it is active.
    pub fn ends_at(&self, now_ms: u64) -> Option<u64> {
        self.ends_at.filter(|_| self.is_active(now_ms))
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn yolo(&self, now_ms: u64) -> bool {
        self.yolo_ends_at.is_some_and(|end| now_ms < end)
    }

    /// When yolo mode ends, while it is on.
    pub fn yolo_ends_at(&self, now_ms: u64) -> Option<u64> {
        self.yolo_ends_at.filter(|_| self.yolo(now_ms))
    }

    /// Starts (or renews) a grant of [`SESSION_MS`].
    pub fn grant(&mut self, now_ms: u64) {
        // A lapse nobody observed yet still ends the old grant first, so its
        // epoch can't carry over into the new one.
        self.expire(now_ms);
        self.ends_at = Some(now_ms + SESSION_MS);
    }

    /// Ends the grant; false when there was none to end.
    pub fn end(&mut self, why: End) -> bool {
        // Panic is the emergency stop, so it also turns yolo mode off.
        if why == End::Panic {
            self.yolo_ends_at = None;
        }
        if self.ends_at.take().is_none() {
            return false;
        }
        self.epoch += 1;
        true
    }

    /// Turns yolo mode on for [`YOLO_MS`], or off.
    pub fn set_yolo(&mut self, on: bool, now_ms: u64) {
        self.yolo_ends_at = on.then_some(now_ms + YOLO_MS);
    }

    /// Ends the grant (with [`End::Timeout`]) and yolo mode once `now_ms`
    /// reaches their end; true when either changed.
    pub fn expire(&mut self, now_ms: u64) -> bool {
        let yolo_over = self.yolo_ends_at.is_some_and(|end| now_ms >= end);
        if yolo_over {
            self.yolo_ends_at = None;
        }
        let grant_over = self.ends_at.is_some_and(|end| now_ms >= end) && self.end(End::Timeout);
        yolo_over || grant_over
    }
}

/// How input may reach a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// An app `gentle-screen launch` started: the rule that holds without a grant.
    Launched,
    /// The user's app, under an active desktop-control grant of this epoch.
    Desktop { epoch: u64 },
    /// The user's app, with no active grant.
    NotGranted,
    /// The user's app is one input may never reach (see [`crate::screen_blocklist`]).
    Blocked(&'static str),
}

/// How input may reach `app`'s window at `now_ms`: the one decision that
/// combines the launched-apps rule, the grant and the blocklist.
pub fn access(
    session: &Session,
    now_ms: u64,
    app: &AppIdentity,
    own_pid: u32,
    launched: &[u32],
    parent: impl Fn(u32) -> Option<u32>,
) -> Access {
    if crate::screen::may_drive(app.pid, launched, parent) {
        Access::Launched
    } else if !session.is_active(now_ms) {
        Access::NotGranted
    } else if let Some(reason) = blocked_reason(app, own_pid) {
        Access::Blocked(reason)
    } else {
        Access::Desktop {
            epoch: session.epoch,
        }
    }
}

impl Session {
    /// Whether input allowed under `epoch` may still go on at `now_ms`:
    /// the grant it came from is the active one. Checked before each piece
    /// of input, so Stop and panic cut an op that is under way.
    pub fn holds(&self, epoch: u64, now_ms: u64) -> bool {
        self.epoch == epoch && self.is_active(now_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_700_000_000_000;

    #[test]
    fn a_new_session_is_idle() {
        let session = Session::default();
        assert!(!session.is_active(NOW));
        assert_eq!(session.ends_at(NOW), None);
        assert_eq!(session.epoch(), 0);
        assert!(!session.yolo(NOW));
    }

    #[test]
    fn a_grant_lasts_thirty_minutes() {
        let mut session = Session::default();
        session.grant(NOW);
        assert!(session.is_active(NOW + SESSION_MS - 1));
        assert_eq!(session.ends_at(NOW + 5), Some(NOW + SESSION_MS));
        assert!(!session.is_active(NOW + SESSION_MS));
        assert_eq!(session.ends_at(NOW + SESSION_MS), None);
    }

    #[test]
    fn renewing_a_grant_restarts_its_thirty_minutes() {
        let mut session = Session::default();
        session.grant(NOW);
        session.grant(NOW + 1_000);
        assert_eq!(session.ends_at(NOW + 1_000), Some(NOW + 1_000 + SESSION_MS));
        assert_eq!(session.epoch(), 0);
    }

    #[test]
    fn renewing_after_an_unobserved_lapse_still_bumps_the_epoch() {
        let mut session = Session::default();
        session.grant(NOW);
        // The grant lapsed, but nothing called `expire` before the renewal.
        session.grant(NOW + SESSION_MS + 10);
        assert_eq!(session.epoch(), 1);
        assert!(session.is_active(NOW + SESSION_MS + 10));
    }

    #[test]
    fn stop_and_panic_end_the_grant_at_once_and_bump_the_epoch() {
        for why in [End::Stopped, End::Panic] {
            let mut session = Session::default();
            session.grant(NOW);
            assert!(session.end(why));
            assert!(!session.is_active(NOW));
            assert_eq!(session.epoch(), 1);
        }
    }

    #[test]
    fn ending_an_idle_session_changes_nothing() {
        let mut session = Session::default();
        assert!(!session.end(End::Stopped));
        assert_eq!(session.epoch(), 0);
    }

    #[test]
    fn the_grant_times_out_once() {
        let mut session = Session::default();
        session.grant(NOW);
        assert!(!session.expire(NOW + SESSION_MS - 1));
        assert!(session.expire(NOW + SESSION_MS));
        assert_eq!(session.epoch(), 1);
        assert!(!session.expire(NOW + SESSION_MS + 1));
        assert_eq!(session.epoch(), 1);
    }

    #[test]
    fn yolo_lasts_an_hour_then_turns_itself_off() {
        let mut session = Session::default();
        session.set_yolo(true, NOW);
        assert!(session.yolo(NOW + YOLO_MS - 1));
        assert_eq!(session.yolo_ends_at(NOW), Some(NOW + YOLO_MS));
        assert!(!session.yolo(NOW + YOLO_MS));
        assert!(session.expire(NOW + YOLO_MS));
        assert!(!session.expire(NOW + YOLO_MS + 1));
        session.set_yolo(true, NOW);
        session.set_yolo(false, NOW + 5);
        assert!(!session.yolo(NOW + 5));
    }

    #[test]
    fn stop_keeps_yolo_but_panic_turns_it_off() {
        let mut session = Session::default();
        session.set_yolo(true, NOW);
        session.grant(NOW);
        session.end(End::Stopped);
        assert!(session.yolo(NOW));
        session.grant(NOW);
        session.end(End::Panic);
        assert!(!session.yolo(NOW));
        // Panic with no grant still turns yolo off.
        session.set_yolo(true, NOW);
        assert!(!session.end(End::Panic));
        assert!(!session.yolo(NOW));
    }

    fn no_parent(_: u32) -> Option<u32> {
        None
    }

    const OWN: u32 = 4242;

    fn app(pid: u32, id: &str) -> AppIdentity {
        AppIdentity {
            pid,
            id: Some(id.into()),
            name: id.into(),
        }
    }

    #[test]
    fn launched_apps_keep_their_access_without_a_grant() {
        let session = Session::default();
        assert_eq!(
            access(&session, NOW, &app(42, "calc"), OWN, &[42], no_parent),
            Access::Launched
        );
        // A child of a launched app, as `may_drive` already allows.
        let child = |p| (p == 43).then_some(42);
        assert_eq!(
            access(&session, NOW, &app(43, "calc"), OWN, &[42], child),
            Access::Launched
        );
    }

    #[test]
    fn the_users_apps_need_a_grant() {
        let session = Session::default();
        assert_eq!(
            access(&session, NOW, &app(7, "firefox"), OWN, &[42], no_parent),
            Access::NotGranted
        );
    }

    #[test]
    fn the_users_apps_are_reachable_under_a_grant_with_its_epoch() {
        let mut session = Session::default();
        session.grant(NOW);
        session.end(End::Stopped);
        session.grant(NOW);
        assert_eq!(
            access(&session, NOW, &app(7, "firefox"), OWN, &[42], no_parent),
            Access::Desktop { epoch: 1 }
        );
    }

    #[test]
    fn a_grant_never_reaches_a_blocked_app() {
        let mut session = Session::default();
        session.grant(NOW);
        let blocked = access(&session, NOW, &app(7, "keepassxc"), OWN, &[], no_parent);
        assert_eq!(blocked, Access::Blocked("KeePassXC"));
        let me = access(&session, NOW, &app(OWN, "anything"), OWN, &[], no_parent);
        assert!(matches!(me, Access::Blocked(_)));
        let unknown = AppIdentity {
            pid: 0,
            id: None,
            name: String::new(),
        };
        assert_eq!(
            access(&session, NOW, &unknown, OWN, &[], no_parent),
            Access::Blocked(crate::screen_blocklist::UNIDENTIFIED)
        );
    }

    #[test]
    fn an_expired_or_stopped_grant_needs_a_new_one() {
        let mut session = Session::default();
        session.grant(NOW);
        let firefox = app(7, "firefox");
        assert_eq!(
            access(&session, NOW + SESSION_MS, &firefox, OWN, &[], no_parent),
            Access::NotGranted
        );
        session.end(End::Panic);
        assert_eq!(
            access(&session, NOW, &firefox, OWN, &[], no_parent),
            Access::NotGranted
        );
    }

    #[test]
    fn input_holds_only_under_the_grant_it_came_from() {
        let mut session = Session::default();
        assert!(!session.holds(0, NOW));
        session.grant(NOW);
        assert!(session.holds(0, NOW));
        assert!(!session.holds(0, NOW + SESSION_MS));
        session.end(End::Stopped);
        assert!(!session.holds(0, NOW));
        session.grant(NOW);
        assert!(
            !session.holds(0, NOW),
            "a stopped grant's input never resumes under the next one"
        );
        assert!(session.holds(1, NOW));
    }
}
