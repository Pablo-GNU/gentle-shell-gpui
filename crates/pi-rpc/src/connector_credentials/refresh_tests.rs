use super::*;
use keyring_core::api::CredentialStoreApi;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

fn mock_store() -> CredentialStore {
    let mock = keyring_core::mock::Store::new().unwrap();
    let inner = mock.build(SERVICE, "refresh-test", None).unwrap();
    CredentialStore {
        entry: keyring::Entry { inner },
    }
}

fn expired() -> Credentials {
    Credentials {
        client_id: "client +".into(),
        access_token: "old".into(),
        refresh_token: "secret +".into(),
        expires_at: 1,
    }
}

#[test]
fn fresh_login_needs_no_lock_directory() {
    let store = mock_store();
    let saved = Credentials {
        expires_at: 20,
        ..expired()
    };
    store.write(&saved).unwrap();
    let root = std::env::temp_dir().join(format!("missing-locks-{}", std::process::id()));
    assert!(!root.exists());
    let current = refresh_checked(&root, &store, 2, |_| panic!()).unwrap();
    assert!(current.as_ref() == Some(&saved));
    assert!(!root.exists());
}

#[test]
fn replacement_during_refresh_is_returned_and_kept() {
    let store = mock_store();
    store.write(&expired()).unwrap();
    let root = std::env::temp_dir().join(format!("new-login-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let replacement = Credentials {
        client_id: "new".into(),
        expires_at: 20,
        ..expired()
    };
    let current = refresh_checked(&root, &store, 2, |_| {
        with_store(&root, |_| store.write(&replacement)).unwrap();
        Some(Credentials {
            expires_at: 30,
            ..expired()
        })
    })
    .unwrap();
    assert!(current.as_ref() == Some(&replacement));
    assert!(store.read().unwrap().as_ref() == Some(&replacement));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn exhausted_generation_rejects_mutation_before_keyring_write() {
    let store = mock_store();
    store.write(&expired()).unwrap();
    let root = std::env::temp_dir().join(format!("full-revision-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join(".connectors-store.lock"), u64::MAX.to_string()).unwrap();
    let result = with_store(&root, |_| {
        store.write(&Credentials {
            expires_at: 20,
            ..expired()
        })
    });
    assert_eq!(result, Err(StorageError::Unavailable));
    assert!(store.read().unwrap().as_ref() == Some(&expired()));
    assert_eq!(revision(&root).unwrap(), u64::MAX);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn refresh_posts_form_and_saves_rotation() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/token", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut bytes = Vec::new();
        let mut buf = [0; 1024];
        loop {
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0);
            bytes.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&bytes);
            if let Some((headers, body)) = text.split_once("\r\n\r\n") {
                let length: usize = headers
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .and_then(|s| s.parse().ok())
                    })
                    .unwrap();
                if body.len() >= length {
                    break;
                }
            }
        }
        let request = String::from_utf8(bytes).unwrap();
        assert!(request.starts_with("POST /token HTTP/1.1\r\n"));
        let body = request.split_once("\r\n\r\n").unwrap().1;
        assert!(body.contains("grant_type=refresh_token"));
        assert!(body.contains("client_id=client+%2B"));
        assert!(body.contains("refresh_token=secret+%2B"));
        assert!(body.contains("resource="));
        let response = r#"{"access_token":"new","refresh_token":"rotated","expires_in":300,"token_type":"Bearer"}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response.len(),
            response
        )
        .unwrap();
    });
    let store = mock_store();
    store.write(&expired()).unwrap();
    let root = std::env::temp_dir().join(format!("connector-refresh-form-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let login = revision(&root).unwrap();
    let renewed = refresh_checked(&root, &store, 2, |saved| refresh_at(&url, saved))
        .unwrap()
        .unwrap();
    assert_eq!(renewed.access_token, "new");
    assert_eq!(renewed.refresh_token, "rotated");
    assert_eq!(store.read().unwrap().unwrap().refresh_token, "rotated");
    server.join().unwrap();
    let after = revision(&root).unwrap();
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(
        login, after,
        "token rotation must preserve the login identity"
    );
}

#[test]
fn failed_disconnect_during_refresh_preserves_rotation() {
    let store = mock_store();
    store.write(&expired()).unwrap();
    let root = std::env::temp_dir().join(format!("connector-failed-delete-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let renewed = refresh_checked(&root, &store, 2, |_| {
        let before = revision(&root).unwrap();
        let failure = with_store(&root, |_| Err::<(), _>(StorageError::Unavailable));
        assert_eq!(failure, Err(StorageError::Unavailable));
        assert_eq!(revision(&root).unwrap(), before);
        Some(Credentials {
            refresh_token: "rotated".into(),
            expires_at: u64::MAX,
            ..expired()
        })
    })
    .unwrap()
    .unwrap();
    assert_eq!(renewed.refresh_token, "rotated");
    assert_eq!(store.read().unwrap().unwrap().refresh_token, "rotated");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn disconnect_during_refresh_does_not_restore_credentials() {
    let store = mock_store();
    store.write(&expired()).unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (continue_tx, continue_rx) = mpsc::channel();
    let root = std::env::temp_dir().join(format!("connector-refresh-race-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::thread::scope(|scope| {
        let store_ref = &store;
        let root_ref = &root;
        let worker = scope.spawn(move || {
            refresh_checked(root_ref, store_ref, 2, |_| {
                started_tx.send(()).unwrap();
                continue_rx.recv().unwrap();
                Some(Credentials {
                    access_token: "new".into(),
                    expires_at: u64::MAX,
                    ..expired()
                })
            })
        });
        started_rx.recv().unwrap();
        {
            let _guard = lock(&root, ".connectors-store.lock").unwrap();
            store.delete().unwrap();
        }
        continue_tx.send(()).unwrap();
        assert!(worker.join().unwrap().unwrap().is_none());
    });
    assert!(store.read().unwrap().is_none());
    std::fs::remove_dir_all(root).unwrap();
}
