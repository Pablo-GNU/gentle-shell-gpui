//! Streamable HTTP MCP transport. The endpoint is fixed by the host.
use gentle_core::connectors::RESOURCE;
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

const PROTOCOL: &str = "2025-06-18";
const LIMIT: u64 = 2 * 1024 * 1024;
const SESSION_EXPIRED: &str = "MCP session expired";
type Result<T> = std::result::Result<T, &'static str>;

pub(super) struct Client {
    agent: ureq::Agent,
    #[cfg(test)]
    endpoint: String,
    session: Option<String>,
    protocol: Option<String>,
    next_id: u64,
    names: HashMap<String, String>,
}

#[cfg(test)]
type MockRequest = Box<dyn FnMut(Value) -> Value>;

#[cfg(test)]
thread_local! {
    static MOCK: std::cell::RefCell<Option<MockRequest>> = const { std::cell::RefCell::new(None) };
}

impl Client {
    pub(super) fn new() -> Self {
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(20)))
            .build()
            .into();
        Self {
            agent,
            #[cfg(test)]
            endpoint: RESOURCE.into(),
            session: None,
            protocol: None,
            next_id: 1,
            names: HashMap::new(),
        }
    }

    fn request(&mut self, token: &str, method: &str, params: Option<Value>) -> Result<Value> {
        let notification = method == "notifications/initialized";
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or("MCP request limit reached")?;
        let mut body = json!({"jsonrpc":"2.0", "method":method});
        if !notification {
            body["id"] = json!(id);
        }
        if let Some(params) = params {
            body["params"] = params;
        }
        #[cfg(test)]
        if let Some(value) = MOCK.with_borrow_mut(|mock| mock.as_mut().map(|f| f(body.clone()))) {
            return Ok(value);
        }
        #[cfg(test)]
        let endpoint = self.endpoint.as_str();
        #[cfg(not(test))]
        let endpoint = RESOURCE;
        let mut request = self
            .agent
            .post(endpoint)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(session) = &self.session {
            request = request.header("Mcp-Session-Id", session);
        }
        if let Some(protocol) = &self.protocol {
            request = request.header("Mcp-Protocol-Version", protocol);
        }
        let mut response = match request.send(body.to_string()) {
            Ok(response) => response,
            Err(ureq::Error::StatusCode(404)) if self.session.is_some() => {
                self.session = None;
                self.protocol = None;
                self.names.clear();
                return Err(SESSION_EXPIRED);
            }
            Err(_) => return Err("MCP request failed"),
        };
        if !response.status().is_success() {
            return Err("MCP request failed");
        }
        if let Some(session) = response.headers().get("mcp-session-id") {
            let session = session.to_str().map_err(|_| "invalid MCP session")?;
            if self.session.as_deref().is_some_and(|old| old != session) {
                return Err("invalid MCP session");
            }
            self.session = Some(session.to_owned());
        }
        if notification {
            return Ok(Value::Null);
        }
        let events = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        let value: Value = if events {
            use std::io::{BufRead, BufReader, Read};

            // A complete event, not the end of the HTTP body, ends this RPC.
            let mut reader = BufReader::new(response.body_mut().as_reader().take(LIMIT));
            let mut line = String::new();
            let mut data = String::new();
            loop {
                line.clear();
                if reader
                    .read_line(&mut line)
                    .map_err(|_| "invalid MCP response")?
                    == 0
                {
                    return Err("invalid MCP response");
                }
                if let Some(part) = line.strip_prefix("data:") {
                    data.push_str(part);
                } else if line == "\n" || line == "\r\n" {
                    if data.trim().is_empty() {
                        data.clear();
                        continue;
                    }
                    let parsed: Value =
                        serde_json::from_str(&data).map_err(|_| "invalid MCP response")?;
                    if parsed["id"].as_u64() == Some(id) {
                        break parsed;
                    }
                    data.clear();
                }
            }
        } else {
            let text = response
                .body_mut()
                .with_config()
                .limit(LIMIT)
                .read_to_string()
                .map_err(|_| "invalid MCP response")?;
            serde_json::from_str(&text).map_err(|_| "invalid MCP response")?
        };
        if value["jsonrpc"] != "2.0"
            || value["id"].as_u64() != Some(id)
            || (value.get("result").is_some() == value.get("error").is_some())
        {
            return Err("invalid MCP response");
        }
        Ok(value)
    }

    fn initialize(&mut self, token: &str) -> Result<()> {
        if self.protocol.is_some() {
            return Ok(());
        }
        let init = self.request(token, "initialize", Some(json!({"protocolVersion":PROTOCOL,"capabilities":{},"clientInfo":{"name":"gentle-shell","version":"1"}})))?;
        let version = init
            .pointer("/result/protocolVersion")
            .and_then(Value::as_str)
            .ok_or("invalid MCP initialization")?;
        if version != PROTOCOL {
            return Err("unsupported MCP protocol");
        }
        self.protocol = Some(version.to_owned());
        if let Err(error) = self.request(token, "notifications/initialized", None) {
            self.protocol = None;
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn list(&mut self, token: &str, current: impl Fn() -> bool) -> Result<Value> {
        // Restart discovery from page one, never replay a tools/call.
        match self.discover(token, &current) {
            Err(SESSION_EXPIRED) => self.discover(token, &current),
            result => result,
        }
    }

    fn discover(&mut self, token: &str, current: &impl Fn() -> bool) -> Result<Value> {
        self.names.clear();
        if !current() {
            return Err("Connector request cancelled");
        }
        self.initialize(token)?;
        let mut cursor: Option<String> = None;
        let mut cursors = HashSet::new();
        let mut names = HashMap::new();
        let mut tools = Vec::new();
        loop {
            if !current() {
                return Err("Connector request cancelled");
            }
            let params = cursor
                .as_ref()
                .map_or_else(|| json!({}), |c| json!({"cursor":c}));
            let response = self.request(token, "tools/list", Some(params))?;
            let result = response.get("result").ok_or("MCP tool listing failed")?;
            for tool in result
                .get("tools")
                .and_then(Value::as_array)
                .ok_or("invalid tool list")?
            {
                let name = tool
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or("invalid tool name")?;
                let schema = tool
                    .get("inputSchema")
                    .filter(|s| s.is_object())
                    .ok_or("invalid tool schema")?;
                // Keep names recognizable within model providers' 64-character tool limit.
                let public = if name.len() <= 55
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    format!("composio_{name}")
                } else {
                    let hash = digest(&SHA256, name.as_bytes());
                    let suffix = hash.as_ref()[..16]
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>();
                    format!("composio_{suffix}")
                };
                if names.insert(public.clone(), name.to_owned()).is_some() {
                    return Err("duplicate tool name");
                }
                tools.push(json!({"name":public,"description":tool.get("description").and_then(Value::as_str).unwrap_or(name),"inputSchema":schema}));
            }
            match result.get("nextCursor") {
                None | Some(Value::Null) => break,
                Some(Value::String(next)) if !next.is_empty() && cursors.insert(next.clone()) => {
                    cursor = Some(next.clone())
                }
                _ => return Err("invalid MCP cursor"),
            }
        }
        if !current() {
            return Err("Connector request cancelled");
        }
        self.names = names;
        Ok(json!({"tools":tools}))
    }

    pub(super) fn call(
        &mut self,
        token: &str,
        name: &str,
        arguments: Value,
        current: impl Fn() -> bool,
    ) -> Result<Value> {
        if !current() {
            return Err("Connector request cancelled");
        }
        let original = self
            .names
            .get(name)
            .ok_or("Unknown connector tool")?
            .clone();
        if !arguments.is_object() {
            return Err("invalid tool arguments");
        }
        let response = self.request(
            token,
            "tools/call",
            Some(json!({"name":original,"arguments":arguments})),
        )?;
        if !current() {
            return Err("Connector request cancelled");
        }
        if let Some(error) = response.get("error") {
            return Ok(json!({"rpcError":error}));
        }
        let result = response
            .get("result")
            .filter(|v| v.is_object())
            .ok_or("invalid tool result")?;
        Ok(json!({"toolResult":result}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

    #[test]
    fn matching_sse_result_finishes_while_stream_stays_open() {
        use std::{
            io::{BufRead, BufReader, Read, Write},
            net::TcpListener,
            sync::mpsc,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = Client::new();
        client.endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
        client.names.insert("composio_write".into(), "write".into());
        let (done, wait) = mpsc::channel();
        let provider = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&socket);
            let mut size = 0;
            for line in reader.by_ref().lines() {
                let line = line.unwrap().to_ascii_lowercase();
                if line.is_empty() {
                    break;
                }
                if let Some(len) = line.strip_prefix("content-length: ") {
                    size = len.parse().unwrap();
                }
            }
            let mut body = vec![0; size];
            reader.read_exact(&mut body).unwrap();
            let request: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(request["method"], "tools/call");
            let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{"content":[],"structuredContent":{"written":true}}});
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n: ping\r\n\r\ndata:\n\ndata: {{\"jsonrpc\":\"2.0\",\"id\":99,\"result\":{{}}}}\r\n\r\nevent: message\r\ndata: {reply}\r\n\r\n").unwrap();
            socket.flush().unwrap();
            let acknowledged = wait.recv_timeout(Duration::from_secs(3)).is_ok();
            drop(socket);
            acknowledged
        });
        let result = client.call("fixture", "composio_write", json!({}), || true);
        let _ = done.send(());
        assert!(provider.join().unwrap(), "client waited for EOF");
        assert_eq!(
            result.unwrap()["toolResult"]["structuredContent"]["written"],
            true
        );
    }

    #[test]
    fn expired_session_restarts_discovery_but_never_replays_a_call() {
        use std::{
            io::{BufRead, BufReader, Read, Write},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = Client::new();
        client.endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
        let provider = std::thread::spawn(move || {
            for (method, session, status) in [
                ("initialize", "", 200),
                ("notifications/initialized", "old", 202),
                ("tools/list", "old", 200),
                ("tools/list", "old", 404),
                ("initialize", "", 200),
                ("notifications/initialized", "new", 202),
                ("tools/list", "new", 200),
                ("tools/call", "new", 404),
            ] {
                let (mut socket, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&socket);
                let mut size = 0;
                let mut received = String::new();
                for line in reader.by_ref().lines() {
                    let line = line.unwrap().to_ascii_lowercase();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(s) = line.strip_prefix("content-length: ") {
                        size = s.parse().unwrap();
                    }
                    if let Some(s) = line.strip_prefix("mcp-session-id: ") {
                        received = s.into();
                    }
                }
                assert_eq!(received, session);
                let mut bytes = vec![0; size];
                reader.read_exact(&mut bytes).unwrap();
                let rpc: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(rpc["method"], method);
                let id = rpc["id"].as_u64().unwrap_or_default();
                let (headers, result) = if method == "initialize" {
                    let assigned = if id == 1 { "old" } else { "new" };
                    (
                        format!("Mcp-Session-Id: {assigned}\r\n"),
                        json!({"protocolVersion":PROTOCOL}),
                    )
                } else {
                    (
                        String::new(),
                        json!({"tools":[{"name":"write","inputSchema":{"type":"object"}}]}),
                    )
                };
                let body = if status == 200 {
                    json!({"jsonrpc":"2.0","id":id,"result":result}).to_string()
                } else {
                    String::new()
                };
                write!(socket,"HTTP/1.1 {status} Test\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        client.list("test", || true).unwrap();
        let tools = client.list("test", || true).unwrap();
        assert_eq!(tools["tools"][0]["name"], "composio_write");
        assert!(
            client
                .call("test", "composio_write", json!({}), || true)
                .is_err()
        );
        assert!(client.session.is_none() && client.protocol.is_none() && client.names.is_empty());
        provider.join().unwrap();
    }

    #[test]
    fn pagination_and_calls_use_the_advertised_names_and_schemas() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let seen = calls.clone();
        MOCK.with_borrow_mut(|slot| *slot = Some(Box::new(move |body| {
            seen.borrow_mut().push(body.clone());
            match body["method"].as_str().unwrap() {
                "initialize" => json!({"result":{"protocolVersion":PROTOCOL}}),
                "notifications/initialized" => Value::Null,
                "tools/list" if body["params"].get("cursor").is_none() => json!({"result":{"tools":[{"name":"mail.send","description":"Send","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}],"nextCursor":"next"}}),
                "tools/list" => json!({"result":{"tools":[{"name":"other","inputSchema":{"type":"object"}}]}}),
                "tools/call" => json!({"result":{"content":[{"type":"text","text":"sent"}],"structuredContent":{"ok":true}}}),
                _ => panic!("unexpected method"),
            }
        })));
        let mut client = Client::new();
        let list = client.list("fixture", || true).unwrap();
        assert_eq!(list["tools"].as_array().unwrap().len(), 2);
        assert_eq!(
            list["tools"][0]["inputSchema"]["properties"]["text"]["type"],
            "string"
        );
        let public = list["tools"][0]["name"].as_str().unwrap();
        assert!(public.starts_with("composio_"));
        assert_eq!(list["tools"][1]["name"], "composio_other");
        assert!(
            client
                .call("fixture", "mail.send", json!({}), || true)
                .is_err()
        );
        let result = client
            .call("fixture", public, json!({"text":"hello"}), || true)
            .unwrap();
        assert_eq!(result["toolResult"]["structuredContent"]["ok"], true);
        assert_eq!(
            calls.borrow().last().unwrap()["params"],
            json!({"name":"mail.send","arguments":{"text":"hello"}})
        );
        assert!(client.call("fixture", public, json!({}), || false).is_err());
        MOCK.with_borrow_mut(|slot| *slot = None);
    }

    #[test]
    fn rotation_during_write_delivers_one_success() {
        use super::super::same_login;
        use crate::connector_credentials::Credentials;
        let login = |token: &str| Credentials {
            client_id: "one".into(),
            access_token: token.into(),
            refresh_token: token.into(),
            expires_at: 123,
        };
        let saved = login("old");
        let writes = Rc::new(std::cell::Cell::new(0));
        let count = writes.clone();
        MOCK.with_borrow_mut(|slot| {
            *slot = Some(Box::new(move |rpc| {
                assert_eq!(rpc["method"], "tools/call");
                count.set(count.get() + 1);
                json!({"result":{"content":[{"type":"text","text":"ok"}]}})
            }))
        });
        let mut client = Client::new();
        client.names.insert("composio_write".into(), "write".into());
        let reply = client
            .call("old", "composio_write", json!({}), || {
                let current = login(if writes.get() == 0 { "old" } else { "rotated" });
                same_login(Some(&current), &saved)
            })
            .unwrap();
        assert_eq!(writes.get(), 1);
        assert_eq!(reply["toolResult"]["content"][0]["text"], "ok");
        assert!(!same_login(None, &saved));
        assert!(!same_login(
            Some(&Credentials {
                client_id: "other".into(),
                ..login("new")
            }),
            &saved
        ));
        MOCK.with_borrow_mut(|slot| *slot = None);
    }

    #[test]
    fn rpc_and_tool_errors_are_forwarded_without_discarding_details() {
        let count = Rc::new(RefCell::new(0));
        let seen = count.clone();
        MOCK.with_borrow_mut(|slot| *slot = Some(Box::new(move |body| match body["method"].as_str().unwrap() {
            "initialize" => json!({"result":{"protocolVersion":PROTOCOL}}),
            "notifications/initialized" => Value::Null,
            "tools/list" => json!({"result":{"tools":[{"name":"x","inputSchema":{"type":"object"}}]}}),
            "tools/call" => {
                *seen.borrow_mut() += 1;
                if *seen.borrow() == 1 { json!({"error":{"code":-32603,"message":"failure","data":{"reason":"fixture"}}}) }
                else { json!({"result":{"isError":true,"content":[{"type":"text","text":"denied"}],"structuredContent":{"why":"fixture"}}}) }
            },
            _ => panic!("unexpected method"),
        })));
        let mut client = Client::new();
        let list = client.list("fixture", || true).unwrap();
        let name = list["tools"][0]["name"].as_str().unwrap();
        assert_eq!(
            client.call("fixture", name, json!({}), || true).unwrap()["rpcError"]["data"]["reason"],
            "fixture"
        );
        let error = client.call("fixture", name, json!({}), || true).unwrap();
        assert_eq!(error["toolResult"]["isError"], true);
        assert_eq!(error["toolResult"]["structuredContent"]["why"], "fixture");
        MOCK.with_borrow_mut(|slot| *slot = None);
    }

    #[test]
    fn repeated_cursors_are_rejected_without_publishing_partial_tools() {
        MOCK.with_borrow_mut(|slot| {
            *slot = Some(Box::new(|body| match body["method"].as_str().unwrap() {
                "initialize" => json!({"result":{"protocolVersion":PROTOCOL}}),
                "notifications/initialized" => Value::Null,
                _ => json!({"result":{"tools":[],"nextCursor":"same"}}),
            }))
        });
        let mut client = Client::new();
        assert!(client.list("fixture", || true).is_err());
        assert!(client.names.is_empty());
        MOCK.with_borrow_mut(|slot| *slot = None);
    }
}
