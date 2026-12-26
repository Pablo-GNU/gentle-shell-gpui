use super::Credentials;
use serde::Deserialize;

pub fn parse_token(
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

#[cfg(test)]
#[test]
fn validate_token_rotation_and_initial_grant() {
    use serde_json::json;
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
