//! Validation of the fixed Composio Connect OAuth discovery documents.

pub mod availability;

use serde::Deserialize;
use std::fmt;

pub const RESOURCE: &str = "https://connect.composio.dev/mcp";
const ISSUER: &str = "https://connect.composio.dev";
const AUTHORIZE: &str = "https://connect.composio.dev/oauth/authorize";
pub const TOKEN: &str = "https://login.composio.dev/oauth2/token";
const REGISTER: &str = "https://login.composio.dev/oauth2/register";

/// Endpoints pinned to the intended Connect service after metadata validation.
#[derive(Debug, PartialEq, Eq)]
pub struct ComposioEndpoints {
    pub resource: &'static str,
    pub authorization_endpoint: &'static str,
    pub token_endpoint: &'static str,
    pub registration_endpoint: &'static str,
}

/// Discovery failed validation. The error deliberately contains no response data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidComposioMetadata;

impl fmt::Display for InvalidComposioMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid Composio Connect metadata")
    }
}

impl std::error::Error for InvalidComposioMetadata {}

#[derive(Deserialize)]
struct ResourceMetadata {
    resource: String,
    authorization_servers: Vec<String>,
    bearer_methods_supported: Vec<String>,
}

#[derive(Deserialize)]
struct AuthorizationMetadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: String,
    code_challenge_methods_supported: Vec<String>,
    token_endpoint_auth_methods_supported: Vec<String>,
    grant_types_supported: Vec<String>,
}

/// Validate both discovery documents before using any endpoints.
pub fn validate_composio_metadata(
    resource_json: &str,
    authorization_json: &str,
) -> Result<ComposioEndpoints, InvalidComposioMetadata> {
    // Serde also accepts positional arrays for structs; discovery requires JSON objects.
    if !resource_json.trim_start().starts_with('{')
        || !authorization_json.trim_start().starts_with('{')
    {
        return Err(InvalidComposioMetadata);
    }
    let resource: ResourceMetadata =
        serde_json::from_str(resource_json).map_err(|_| InvalidComposioMetadata)?;
    let auth: AuthorizationMetadata =
        serde_json::from_str(authorization_json).map_err(|_| InvalidComposioMetadata)?;
    let contains = |values: &[String], value: &str| values.iter().any(|entry| entry == value);
    if resource.resource != RESOURCE
        || !contains(&resource.authorization_servers, ISSUER)
        || !contains(&resource.bearer_methods_supported, "header")
        || auth.issuer != ISSUER
        || auth.authorization_endpoint != AUTHORIZE
        || auth.token_endpoint != TOKEN
        || auth.registration_endpoint != REGISTER
        || !contains(&auth.code_challenge_methods_supported, "S256")
        || !contains(&auth.token_endpoint_auth_methods_supported, "none")
        || !contains(&auth.grant_types_supported, "authorization_code")
        || !contains(&auth.grant_types_supported, "refresh_token")
    {
        return Err(InvalidComposioMetadata);
    }
    Ok(ComposioEndpoints {
        resource: RESOURCE,
        authorization_endpoint: AUTHORIZE,
        token_endpoint: TOKEN,
        registration_endpoint: REGISTER,
    })
}

/// A response bound to the current desktop authorization attempt.
#[cfg_attr(test, derive(Debug, PartialEq))]
pub enum Callback {
    Code(String),
    Denied,
}

/// Unrelated or ambiguous requests do not end the active login.
pub fn parse_callback(target: &str, expected_state: &str) -> Option<Callback> {
    let query = target.strip_prefix("/callback?")?;
    let (mut code, mut state, mut issuer, mut error) = (None, None, None, None);
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let field = match name.as_ref() {
            "code" => &mut code,
            "state" => &mut state,
            "iss" => &mut issuer,
            "error" => &mut error,
            _ => continue,
        };
        if field.replace(value).is_some() {
            return None;
        }
    }
    if expected_state.is_empty()
        || state.as_deref() != Some(expected_state)
        || issuer.is_some_and(|iss| iss != ISSUER)
    {
        return None;
    }
    match (code, error) {
        (Some(code), None) if !code.is_empty() => Some(Callback::Code(code.into_owned())),
        (None, Some(error)) if !error.is_empty() => Some(Callback::Denied),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::availability::{Origin, eligible};
    use super::validate_composio_metadata;
    use crate::backend::Backend;
    use crate::remote_machines::THIS_MACHINE;
    use serde_json::{Value, json};

    #[test]
    fn connector_eligibility_uses_actual_session_origin() {
        let local = Backend::Local;
        let wsl = Backend::Wsl {
            distro: "Ubuntu".into(),
        };
        let command = Backend::Command {
            prefix: vec!["ssh".into(), "host".into()],
        };
        for os in ["windows", "linux", "macos"] {
            for origin in [Origin::DirectProcess, Origin::Server(THIS_MACHINE)] {
                assert!(eligible(Some(&local), Some(origin), os));
                assert_eq!(eligible(Some(&wsl), Some(origin), os), os == "windows");
                assert!(!eligible(Some(&command), Some(origin), os));
                assert!(!eligible(None, Some(origin), os));
            }
            for backend in [Some(&local), Some(&wsl), Some(&command), None] {
                for origin in [
                    None,
                    Some(Origin::Server("ssh://other")),
                    Some(Origin::Server("")),
                ] {
                    assert!(!eligible(backend, origin, os));
                }
            }
        }
        assert!(!eligible(
            Some(&local),
            Some(Origin::Server(THIS_MACHINE)),
            "unknown"
        ));
        // A folder override supplies the actual backend, not the saved Local choice.
        let actual = Backend::for_folder(r"\\wsl.localhost\Ubuntu\home\ana").unwrap();
        assert!(eligible(
            Some(&actual),
            Some(Origin::DirectProcess),
            "windows"
        ));
        assert!(!eligible(
            Some(&actual),
            Some(Origin::DirectProcess),
            "linux"
        ));
    }

    #[test]
    fn callback_requires_a_single_code_and_the_original_state() {
        let parse = |path| super::parse_callback(path, "nonce");
        assert_eq!(
            parse("/callback?code=a%2Bb&state=nonce"),
            Some(super::Callback::Code("a+b".into()))
        );
        for path in [
            "/other?code=a&state=nonce",
            "/callback?code=a",
            "/callback?code=a&state=other",
            "/callback?code=a&state=nonce&state=nonce",
            "/callback?code=a&state=nonce&code=b",
            "/callback?code=&state=nonce",
            "/callback?code=a&state=nonce&error=denied",
            "/callback?code=a&state=nonce&iss=https://other.example",
        ] {
            assert!(parse(path).is_none());
        }
    }

    #[test]
    fn only_a_matching_denial_ends_authorization() {
        use super::{Callback, parse_callback};
        assert_eq!(
            parse_callback("/callback?error=access_denied&state=nonce", "nonce"),
            Some(Callback::Denied)
        );
        for path in [
            "/callback?error=access_denied&state=wrong",
            "/callback?state=nonce&state=wrong&error=access_denied",
            "/callback?error=access_denied&error=other&state=nonce",
        ] {
            assert_eq!(parse_callback(path, "nonce"), None);
        }
    }

    fn resource() -> Value {
        json!({"resource": "https://connect.composio.dev/mcp", "authorization_servers": ["https://connect.composio.dev"], "bearer_methods_supported": ["header"], "extra": true})
    }

    fn authorization() -> Value {
        json!({"issuer": "https://connect.composio.dev", "authorization_endpoint": "https://connect.composio.dev/oauth/authorize", "token_endpoint": "https://login.composio.dev/oauth2/token", "registration_endpoint": "https://login.composio.dev/oauth2/register", "code_challenge_methods_supported": ["S256"], "token_endpoint_auth_methods_supported": ["none"], "grant_types_supported": ["authorization_code", "refresh_token"], "extra": true})
    }

    #[test]
    fn accepts_actual_metadata_and_returns_endpoints() {
        let endpoints =
            validate_composio_metadata(&resource().to_string(), &authorization().to_string())
                .unwrap();
        assert_eq!(endpoints.resource, "https://connect.composio.dev/mcp");
        assert_eq!(
            endpoints.authorization_endpoint,
            "https://connect.composio.dev/oauth/authorize"
        );
        assert_eq!(
            endpoints.token_endpoint,
            "https://login.composio.dev/oauth2/token"
        );
        assert_eq!(
            endpoints.registration_endpoint,
            "https://login.composio.dev/oauth2/register"
        );
    }

    #[test]
    fn rejects_malformed_and_unsafe_metadata_without_echoing_input() {
        for input in ["not-json secret", "null", "[]", "{}"] {
            let error =
                validate_composio_metadata(input, &authorization().to_string()).unwrap_err();
            assert!(!error.to_string().contains("secret"));
            assert!(validate_composio_metadata(&resource().to_string(), input).is_err());
        }
        for (resource_field, field, value) in [
            (
                true,
                "resource",
                json!("https://connect.composio.dev.evil/mcp"),
            ),
            (
                true,
                "authorization_servers",
                json!(["https://evil.example"]),
            ),
            (false, "issuer", json!("https://evil.example")),
            (
                false,
                "authorization_endpoint",
                json!("http://connect.composio.dev/oauth/authorize"),
            ),
            (
                false,
                "token_endpoint",
                json!("https://login.composio.dev@evil.example/oauth2/token"),
            ),
            (
                false,
                "registration_endpoint",
                json!("https://evil.example/register"),
            ),
        ] {
            let (mut r, mut a) = (resource(), authorization());
            if resource_field {
                r[field] = value;
            } else {
                a[field] = value;
            }
            assert!(
                validate_composio_metadata(&r.to_string(), &a.to_string()).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn discovery_requires_objects_not_positional_arrays() {
        let r = resource();
        let a = authorization();
        let positional_resource = json!([
            r["resource"],
            r["authorization_servers"],
            r["bearer_methods_supported"]
        ]);
        let positional_auth = json!([
            a["issuer"],
            a["authorization_endpoint"],
            a["token_endpoint"],
            a["registration_endpoint"],
            a["code_challenge_methods_supported"],
            a["token_endpoint_auth_methods_supported"],
            a["grant_types_supported"]
        ]);
        for (resource, auth) in [(positional_resource, a), (r, positional_auth)] {
            assert!(validate_composio_metadata(&resource.to_string(), &auth.to_string()).is_err());
        }
    }

    #[test]
    fn rejects_missing_or_wrong_capabilities_and_endpoints() {
        for (resource_field, field) in [
            (true, "resource"),
            (true, "authorization_servers"),
            (true, "bearer_methods_supported"),
            (false, "issuer"),
            (false, "authorization_endpoint"),
            (false, "token_endpoint"),
            (false, "registration_endpoint"),
            (false, "code_challenge_methods_supported"),
            (false, "token_endpoint_auth_methods_supported"),
            (false, "grant_types_supported"),
        ] {
            for replacement in [None, Some(json!([])), Some(json!(["wrong"]))] {
                let (mut r, mut a) = (resource(), authorization());
                let target = if resource_field { &mut r } else { &mut a };
                match replacement {
                    Some(value) => {
                        target[field] = value;
                    }
                    None => {
                        target.as_object_mut().unwrap().remove(field);
                    }
                }
                assert!(
                    validate_composio_metadata(&r.to_string(), &a.to_string()).is_err(),
                    "{field}"
                );
            }
        }
        let mut a = authorization();
        a["grant_types_supported"] = json!(["authorization_code"]);
        assert!(validate_composio_metadata(&resource().to_string(), &a.to_string()).is_err());
        a["grant_types_supported"] = json!(["refresh_token"]);
        assert!(validate_composio_metadata(&resource().to_string(), &a.to_string()).is_err());
    }
}
