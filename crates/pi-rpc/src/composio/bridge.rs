//! Reserved child-pipe requests never reach UI taps or a public listener.
use super::{Access, client::Client};
use crate::{PiProcess, UiMethod, UiRequest};
use serde_json::{Value, json};
use std::sync::{Arc, Weak, atomic::Ordering, mpsc};

struct Session {
    client_id: Option<String>,
    revision: Option<u64>,
    client: Client,
}

impl Session {
    fn new() -> Self {
        Self {
            client_id: None,
            revision: None,
            client: Client::new(),
        }
    }

    fn execute(
        &mut self,
        access: &Access,
        input: &str,
        current: impl Fn() -> bool,
    ) -> Result<Value, &'static str> {
        let request: Value =
            serde_json::from_str(input).map_err(|_| "Invalid connector request")?;
        let saved = match super::login(&access.root) {
            Ok(saved) => saved,
            Err(error) => {
                *self = Self::new();
                return Err(error);
            }
        };
        let revision = crate::connector_credentials::revision(&access.root)
            .map_err(|_| "Composio sign-in unavailable")?;
        if self.client_id.as_ref() != Some(&saved.client_id) || self.revision != Some(revision) {
            self.client = Client::new();
            self.client_id = Some(saved.client_id.clone());
            self.revision = Some(revision);
        }
        let authorized = || {
            current()
                && crate::connector_credentials::revision(&access.root) == Ok(revision)
                && super::unchanged(&access.root, &saved)
        };
        if !authorized() {
            return Err("Composio sign-in changed or disconnected");
        }
        let result = match request["operation"].as_str() {
            Some("list") if request.as_object().is_some_and(|o| o.len() == 1) => {
                self.client.list(&saved.access_token, authorized)
            }
            Some("call") if request.as_object().is_some_and(|o| o.len() == 3) => {
                let name = request["name"]
                    .as_str()
                    .ok_or("Invalid connector request")?;
                self.client.call(
                    &saved.access_token,
                    name,
                    request["arguments"].clone(),
                    authorized,
                )
            }
            _ => Err("Invalid connector request"),
        }?;
        if !authorized() {
            return Err("Composio sign-in changed or disconnected");
        }
        Ok(redact(result, &[&saved.access_token, &saved.refresh_token]))
    }
}

// Neither provider responses nor errors may disclose host credentials to Pi.
fn redact(value: Value, secrets: &[&str]) -> Value {
    fn text(mut s: String, secrets: &[&str]) -> String {
        for secret in secrets {
            if !secret.is_empty() {
                s = s.replace(secret, "[redacted]");
            }
        }
        s
    }
    match value {
        Value::String(s) => Value::String(text(s, secrets)),
        Value::Array(values) => {
            Value::Array(values.into_iter().map(|v| redact(v, secrets)).collect())
        }
        Value::Object(values) => Value::Object(
            values
                .into_iter()
                .map(|(k, v)| (text(k, secrets), redact(v, secrets)))
                .collect(),
        ),
        other => other,
    }
}

struct Call {
    id: String,
    input: String,
    run: Weak<()>,
}
impl Call {
    fn current(&self, child: &Weak<PiProcess>) -> bool {
        self.run.strong_count() != 0
            && child
                .upgrade()
                .is_some_and(|p| !p.stopping.load(Ordering::Acquire) && !p.ended())
    }
    fn execute(self, child: &Weak<PiProcess>, access: &Access, session: &mut Session) {
        let response = (access.allowed() && self.current(child)).then(|| {
            match session.execute(access, &self.input, || self.current(child)) {
                Ok(value) => json!({"result":value}),
                Err(error) => json!({"error":error}),
            }
        });
        if let Some(process) = child.upgrade() {
            // A discovery request has no tool abort signal. Always settle its
            // pending input, but never send a result from an invalidated run.
            let reply = match response {
                Some(value) if self.current(child) => {
                    json!({"type":"extension_ui_response","id":self.id,"value":value.to_string()})
                }
                _ => json!({"type":"extension_ui_response","id":self.id,"cancelled":true}),
            };
            let _ = process.write(&reply);
        }
    }
}

pub(crate) struct Bridge {
    process: Weak<PiProcess>,
    worker: Option<mpsc::SyncSender<Call>>,
    run: Arc<()>,
}
impl Bridge {
    pub(crate) fn new(process: Weak<PiProcess>, access: Option<Access>) -> Self {
        let worker = access.and_then(|access| {
            let child = process.clone();
            let (send, receive) = mpsc::sync_channel::<Call>(1);
            std::thread::Builder::new()
                .name("connector".into())
                .spawn(move || {
                    let mut session = Session::new();
                    for call in receive {
                        call.execute(&child, &access, &mut session);
                    }
                })
                .ok()?;
            Some(send)
        });
        Self {
            process,
            worker,
            run: Default::default(),
        }
    }
    pub(crate) fn abort(&mut self) {
        self.run = Default::default();
    }
    pub(crate) fn consume(&self, request: &UiRequest) -> bool {
        let UiMethod::Input { title, placeholder } = &request.method else {
            return false;
        };
        if title != "gentle.connectors.v1" {
            return false;
        }
        if let (Some(worker), Some(input)) = (&self.worker, placeholder)
            && input.len() <= 2 * 1024 * 1024
            && worker
                .try_send(Call {
                    id: request.id.clone(),
                    input: input.clone(),
                    run: Arc::downgrade(&self.run),
                })
                .is_ok()
        {
            return true;
        }
        if let Some(process) = self.process.upgrade() {
            let _ = process
                .write(&json!({"type":"extension_ui_response","id":request.id,"cancelled":true}));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn secrets_are_removed_from_nested_results_and_keys() {
        let value = json!({"access":{"text":"access refresh client"},"items":["refresh"]});
        let result = redact(value, &["access", "refresh", "client"]);
        assert_eq!(
            result,
            json!({"[redacted]":{"text":"[redacted] [redacted] [redacted]"},"items":["[redacted]"]})
        );
    }
    #[cfg(unix)]
    #[test]
    fn aborted_discovery_releases_the_waiting_extension() {
        let spec = crate::LaunchSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), r#"IFS= read -r line; printf '{"type":"answer","reply":%s}\n' "$line"; IFS= read -r line"#.into()],
            cwd: std::env::temp_dir(),
            env: vec![],
            launcher: "/bin/sh".into(),
            bundled: None,
        };
        let (process, rx) = PiProcess::spawn(&spec).unwrap();
        let mut bridge = Bridge::new(Arc::downgrade(&process), None);
        let call = Call {
            id: "list".into(),
            input: r#"{"operation":"list"}"#.into(),
            run: Arc::downgrade(&bridge.run),
        };
        bridge.abort();
        let access = Access {
            root: std::env::temp_dir(),
            backend: gentle_core::backend::Backend::Local,
            origin: gentle_core::connectors::availability::Origin::DirectProcess,
        };
        call.execute(&bridge.process, &access, &mut Session::new());
        process.write(&json!({"type":"sentinel"})).unwrap();
        let reply = rx.recv_blocking().unwrap();
        process.shutdown(std::time::Duration::from_secs(1));
        assert!(
            matches!(reply, crate::Incoming::Event(event) if event["reply"] == json!({"type":"extension_ui_response","id":"list","cancelled":true}))
        );
    }

    #[test]
    fn abort_invalidates_queued_calls_and_allows_next_run() {
        let (sender, receiver) = mpsc::sync_channel(2);
        let mut bridge = Bridge::new(Weak::new(), None);
        bridge.worker = Some(sender);
        let request = UiRequest {
            id: "one".into(),
            timeout: None,
            method: UiMethod::Input {
                title: "gentle.connectors.v1".into(),
                placeholder: Some("{\"operation\":\"list\"}".into()),
            },
        };
        assert!(bridge.consume(&request));
        let old = receiver.try_recv().unwrap();
        assert_ne!(old.run.strong_count(), 0);
        bridge.abort();
        assert_eq!(old.run.strong_count(), 0);
        assert!(bridge.consume(&request));
        assert_ne!(receiver.try_recv().unwrap().run.strong_count(), 0);
    }
}
