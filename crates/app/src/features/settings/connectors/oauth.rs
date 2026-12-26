//! Public desktop client. Never pass browser, provider or keyring errors to the UI.
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use gentle_core::connectors::{Callback, parse_callback, validate_composio_metadata};
use pi_rpc::connector_credentials::Credentials;
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use smol::{
    Timer, future,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use url::Url;

pub(super) struct Login {
    agent: ureq::Agent,
    client: String,
    redirect: String,
    verifier: String,
    state: String,
    token_endpoint: &'static str,
    resource: &'static str,
}

fn nonce() -> Option<String> {
    let mut bytes = [0; 32];
    SystemRandom::new().fill(&mut bytes).ok()?;
    Some(URL_SAFE_NO_PAD.encode(bytes))
}

fn body(mut response: ureq::http::Response<ureq::Body>) -> Option<String> {
    if !response.status().is_success() {
        return None;
    }
    response
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_string()
        .ok()
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into()
}

pub(super) fn begin(redirect: String) -> Option<(Login, String)> {
    let agent = agent();
    let resource = body(
        agent
            .get("https://connect.composio.dev/.well-known/oauth-protected-resource/mcp")
            .call()
            .ok()?,
    )?;
    let metadata = body(
        agent
            .get("https://connect.composio.dev/.well-known/oauth-authorization-server")
            .call()
            .ok()?,
    )?;
    let endpoints = validate_composio_metadata(&resource, &metadata).ok()?;
    let registration = json!({
        "client_name": "Gentle Shell GPUI",
        "redirect_uris": [&redirect], "token_endpoint_auth_method": "none",
        "grant_types": ["authorization_code", "refresh_token"], "response_types": ["code"]
    });
    let response = body(
        agent
            .post(endpoints.registration_endpoint)
            .content_type("application/json")
            .send(registration.to_string())
            .ok()?,
    )?;
    #[derive(Deserialize)]
    struct Registration {
        client_id: String,
    }
    let client = serde_json::from_str::<Registration>(&response)
        .ok()?
        .client_id;
    if client.trim().is_empty() {
        return None;
    }
    let verifier = nonce()?;
    let state = nonce()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut url = Url::parse(endpoints.authorization_endpoint).ok()?;
    url.query_pairs_mut().extend_pairs([
        ("response_type", "code"),
        ("client_id", &client),
        ("redirect_uri", &redirect),
        ("scope", "openid offline_access"),
        ("resource", endpoints.resource),
        ("state", &state),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ]);
    Some((
        Login {
            agent,
            client,
            redirect,
            verifier,
            state,
            token_endpoint: endpoints.token_endpoint,
            resource: endpoints.resource,
        },
        url.into(),
    ))
}

#[cfg(test)]
#[test]
fn validate_token_rotation_and_initial_grant() {
    let reply = json!({"access_token":"new","token_type":"Bearer","expires_in":300});
    let parse = |v: &serde_json::Value, previous| {
        parse_token(&v.to_string(), "client".into(), previous, 100)
    };
    assert!(parse(&reply, None).is_none());
    let saved = parse(&reply, Some("original")).unwrap();
    assert_eq!(saved.refresh_token, "original");
    assert_eq!(saved.access_token, "new");
    assert_eq!(saved.expires_at, 400);
    assert_eq!(saved.client_id, "client");
    let mut rotated = reply.clone();
    rotated["refresh_token"] = json!("next");
    for previous in [None, Some("original")] {
        assert_eq!(parse(&rotated, previous).unwrap().refresh_token, "next");
    }
    for (field, invalid) in [
        ("access_token", json!(" ")),
        ("refresh_token", json!("")),
        ("refresh_token", json!(null)),
        ("token_type", json!("Basic")),
        ("expires_in", json!(0)),
        ("expires_in", json!(u64::MAX)),
    ] {
        let mut bad = rotated.clone();
        bad[field] = invalid;
        assert!(parse(&bad, Some("original")).is_none());
    }
}

#[cfg(test)]
#[test]
fn idle_browser_connection_does_not_block_callback() {
    smol::block_on(async {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let _idle = smol::net::TcpStream::connect(addr).await.unwrap();
        let mut valid = smol::net::TcpStream::connect(addr).await.unwrap();
        valid
            .write_all(b"GET /callback?code=ok&state=test HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let result = future::race(wait_for_code(listener, "test"), async {
            Timer::after(Duration::from_secs(5)).await;
            None
        })
        .await;
        assert_eq!(result.as_deref(), Some("ok"));
    });
}

async fn wait_for_code(listener: TcpListener, state: &str) -> Option<String> {
    loop {
        let (mut stream, _) = listener.accept().await.ok()?;
        let mut line = String::new();
        // Browsers can open a speculative connection without sending a request.
        let read = async {
            BufReader::new((&mut stream).take(8192))
                .read_line(&mut line)
                .await
                .is_ok()
        };
        if !future::race(read, async {
            Timer::after(Duration::from_secs(1)).await;
            false
        })
        .await
        {
            continue;
        }
        let response = line
            .strip_prefix("GET ")
            .and_then(|s| s.strip_suffix(" HTTP/1.1\r\n"))
            .and_then(|path| parse_callback(path, state));
        let status = if response.is_some() {
            "200 OK"
        } else {
            "400 Bad Request"
        };
        let _ = stream.write_all(format!("HTTP/1.1 {status}\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").as_bytes()).await;
        match response {
            Some(Callback::Code(code)) => return Some(code),
            Some(Callback::Denied) => return None,
            None => continue,
        }
    }
}

impl Login {
    pub(super) async fn finish(self, listener: TcpListener) -> Option<Credentials> {
        let code = future::race(wait_for_code(listener, &self.state), async {
            Timer::after(Duration::from_secs(180)).await;
            None
        })
        .await?;
        smol::unblock(move || self.exchange(&code)).await
    }

    fn exchange(self, code: &str) -> Option<Credentials> {
        let response = body(
            self.agent
                .post(self.token_endpoint)
                .send_form([
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("client_id", self.client.as_str()),
                    ("redirect_uri", &self.redirect),
                    ("code_verifier", &self.verifier),
                    ("resource", self.resource),
                ])
                .ok()?,
        )?;
        parse_token(&response, self.client, None, now()?)
    }
}

pub(super) fn now() -> Option<u64> {
    Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs())
}

pub(super) fn refresh(saved: &Credentials) -> Option<Credentials> {
    use gentle_core::connectors::{RESOURCE, TOKEN};

    let response = body(
        agent()
            .post(TOKEN)
            .send_form([
                ("grant_type", "refresh_token"),
                ("client_id", saved.client_id.as_str()),
                ("refresh_token", saved.refresh_token.as_str()),
                ("resource", RESOURCE),
            ])
            .ok()?,
    )?;
    parse_token(
        &response,
        saved.client_id.clone(),
        Some(&saved.refresh_token),
        now()?,
    )
}

fn parse_token(
    response: &str,
    client_id: String,
    previous: Option<&str>,
    now: u64,
) -> Option<Credentials> {
    #[derive(Deserialize)]
    struct Token {
        access_token: String,
        // A refresh response may omit this field, but must not supply null.
        #[serde(default, deserialize_with = "present_token")]
        refresh_token: Option<String>,
        expires_in: u64,
        token_type: String,
    }

    fn present_token<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
        String::deserialize(d).map(Some)
    }

    let token: Token = serde_json::from_str(response).ok()?;
    let refresh_token = token
        .refresh_token
        .or_else(|| previous.map(str::to_owned))?;
    if !token.token_type.eq_ignore_ascii_case("bearer")
        || token.access_token.trim().is_empty()
        || refresh_token.trim().is_empty()
        || token.expires_in == 0
    {
        return None;
    }
    Some(Credentials {
        client_id,
        access_token: token.access_token,
        refresh_token,
        expires_at: now.checked_add(token.expires_in)?,
    })
}
