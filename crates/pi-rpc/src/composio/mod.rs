//! Host-owned Composio MCP access for an authorized Pi child.
pub(crate) mod bridge;
mod client;

use crate::connector_credentials::{self, Credentials};
use gentle_core::{
    backend::Backend,
    connectors::availability::{Origin, eligible},
};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn login(root: &Path) -> Result<Credentials, &'static str> {
    connector_credentials::current(root)
        .map_err(|_| "Composio sign-in unavailable")?
        .ok_or("Sign in to Composio first")
}

fn unchanged(root: &Path, saved: &Credentials) -> bool {
    connector_credentials::CredentialStore::new(root)
        .and_then(|store| store.read())
        .is_ok_and(|current| same_login(current.as_ref(), saved))
}

fn same_login(current: Option<&Credentials>, saved: &Credentials) -> bool {
    // The bridge also checks the login generation. Rotation changes the
    // bearer and refresh tokens, not the identity of an in-flight call.
    current.is_some_and(|login| login.client_id == saved.client_id)
}

pub(crate) struct Access {
    root: PathBuf,
    backend: Backend,
    origin: Origin<'static>,
}

impl Access {
    fn allowed(&self) -> bool {
        eligible(Some(&self.backend), Some(self.origin), std::env::consts::OS)
    }

    pub(crate) fn attach(
        spec: &mut crate::LaunchSpec,
        root: PathBuf,
        backend: Backend,
        origin: Origin<'static>,
    ) -> Option<Self> {
        let access = Self {
            root,
            backend,
            origin,
        };
        if !access.allowed()
            || !access.root.is_absolute()
            || !connector_credentials::CredentialStore::new(&access.root)
                .and_then(|s| s.read())
                .is_ok_and(|v| v.is_some())
        {
            return None;
        }
        let dir = access.root.join("extensions");
        fs::create_dir_all(&dir).ok()?;
        let file = dir.join("gentle-connectors.ts");
        let script = include_str!("extension.ts");
        if fs::read_to_string(&file).ok().as_deref() != Some(script) {
            fs::write(&file, script).ok()?;
        }
        let path = access.backend.path(file.to_str()?)?;
        spec.args.extend(["--extension".into(), path]);
        Some(access)
    }
}
