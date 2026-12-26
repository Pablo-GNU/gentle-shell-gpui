//! Personal Composio authorization belongs to this desktop, not the agent home.
mod oauth;

use super::{
    SettingsView,
    layout::{Tone, note, section},
};
use crate::shared::{button::ActionButton, data_dir, language};
use gpui_kit::{assets::IconName, prelude::FluentBuilder, *};
use pi_rpc::connector_credentials::{CredentialStore, StorageError};

#[derive(Default)]
pub(super) struct Connection {
    status: Status,
    task: Option<Task<()>>,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Status {
    #[default]
    Checking,
    SignedOut,
    Authorizing,
    Saving,
    Connected,
    LoginFailed,
    RefreshFailed,
    StoreFailed,
}

// Multiple Settings windows can share a login. Keep refresh and its write
// together so a late response cannot undo a local disconnect or a new login.
fn with_store<T>(
    op: impl FnOnce(&CredentialStore) -> Result<T, StorageError>,
) -> Result<T, StorageError> {
    static ACCESS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = ACCESS.lock().map_err(|_| StorageError::Unavailable)?;
    let root = data_dir::app().ok_or(StorageError::InvalidRoot)?;
    op(&CredentialStore::new(&root)?)
}

impl SettingsView {
    fn set_connection(&mut self, status: Status, cx: &mut Context<Self>) {
        self.connectors.status = status;
        cx.notify();
    }

    pub(super) fn check_composio(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        if cx.has_global::<super::InertSettingsProbes>() {
            return;
        }
        if matches!(self.connectors.status, Status::Authorizing | Status::Saving)
            || (self.connectors.status == Status::Checking && self.connectors.task.is_some())
        {
            return;
        }
        self.set_connection(Status::Checking, cx);
        self.connectors.task = Some(cx.spawn(async move |this, cx| {
            let status = smol::unblock(|| {
                match with_store(|store| {
                    let now = oauth::now().ok_or(StorageError::RefreshFailed)?;
                    store.read_current(now, oauth::refresh)
                }) {
                    Ok(Some(_)) => Status::Connected,
                    Ok(None) => Status::SignedOut,
                    Err(StorageError::RefreshFailed) => Status::RefreshFailed,
                    Err(_) => Status::StoreFailed,
                }
            })
            .await;
            let _ = this.update(cx, |view, cx| view.set_connection(status, cx));
        }));
    }

    fn composio_action(&mut self, cx: &mut Context<Self>) {
        match self.connectors.status {
            Status::Authorizing => {
                // Dropping the GPUI task drops its loopback listener. Only the UI
                // continuation can start a write after the exchange completes.
                self.connectors.task = None;
                self.set_connection(Status::SignedOut, cx);
            }
            Status::StoreFailed => self.check_composio(cx),
            Status::Connected | Status::RefreshFailed => {
                self.set_connection(Status::Saving, cx);
                self.connectors.task = Some(cx.spawn(async move |this, cx| {
                    let removed = smol::unblock(|| with_store(CredentialStore::delete)).await;
                    let _ = this.update(cx, |view, cx| {
                        view.set_connection(
                            if removed.is_ok() {
                                Status::SignedOut
                            } else {
                                Status::StoreFailed
                            },
                            cx,
                        )
                    });
                }));
            }
            Status::SignedOut | Status::LoginFailed => {
                self.set_connection(Status::Authorizing, cx);
                self.connectors.task = Some(cx.spawn(async move |this, cx| {
                    let credentials = async {
                        let listener =
                            smol::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                                .await
                                .ok()?;
                        let redirect = format!("http://{}/callback", listener.local_addr().ok()?);
                        let (login, url) = smol::unblock(move || oauth::begin(redirect)).await?;
                        this.update(cx, |_, cx| cx.open_url(&url)).ok()?;
                        login.finish(listener).await
                    }
                    .await;
                    let Some(credentials) = credentials else {
                        let _ = this
                            .update(cx, |view, cx| view.set_connection(Status::LoginFailed, cx));
                        return;
                    };
                    if this
                        .update(cx, |view, cx| view.set_connection(Status::Saving, cx))
                        .is_err()
                    {
                        return;
                    }
                    let saved =
                        smol::unblock(move || with_store(|store| store.write(&credentials))).await;
                    let _ = this.update(cx, |view, cx| {
                        view.set_connection(
                            if saved.is_ok() {
                                Status::Connected
                            } else {
                                Status::StoreFailed
                            },
                            cx,
                        )
                    });
                }));
            }
            Status::Checking | Status::Saving => {}
        }
    }

    pub(super) fn composio_section(&self, cx: &mut Context<Self>) -> Div {
        let (tone, message, action) = match self.connectors.status {
            Status::Checking => (Tone::Info, "connectors.checking", None),
            Status::SignedOut => (
                Tone::Info,
                "connectors.signed_out",
                Some("connectors.connect"),
            ),
            Status::Authorizing => (
                Tone::Info,
                "connectors.authorizing",
                Some("connectors.cancel"),
            ),
            Status::Saving => (Tone::Info, "connectors.saving", None),
            Status::Connected => (
                Tone::Success,
                "connectors.saved",
                Some("connectors.disconnect"),
            ),
            Status::LoginFailed => (
                Tone::Danger,
                "connectors.login_failed",
                Some("connectors.connect"),
            ),
            Status::RefreshFailed => (
                Tone::Danger,
                "connectors.refresh_failed",
                Some("connectors.disconnect"),
            ),
            Status::StoreFailed => (
                Tone::Danger,
                "connectors.store_failed",
                Some("connectors.retry"),
            ),
        };
        section(IconName::Bot, language::text(cx, "connectors.title"))
            .child(note(tone, language::text(cx, message)))
            .when_some(action, |section, action| {
                section.child(
                    div().pt_2().child(
                        ActionButton::new("composio-account")
                            .secondary()
                            .small()
                            .label(language::text(cx, action))
                            .on_click(cx.listener(|view, _, _, cx| view.composio_action(cx))),
                    ),
                )
            })
    }
}
