//! Exercise the real CLI and its serialized requests without provider access.
use assert_cmd::Command;
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "private-rental-key";
const START: &str = "/v2/secure-cloud/rentals/start";
const CANCEL: &str = "/v2/secure-cloud/rentals/cancel-start";

async fn run(server: &MockServer, args: &[&str]) -> (bool, String) {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("data/basilica");
    std::fs::create_dir_all(&data).unwrap();
    let tokens = json!({"access_token":"token","refresh_token":"refresh"});
    for name in ["auth.json", "auth.dev.json"] {
        std::fs::write(data.join(name), tokens.to_string()).unwrap();
    }
    let config = home.path().join("config.toml");
    std::fs::write(&config, format!("[api]\nbase_url = \"{}\"\n", server.uri())).unwrap();
    let mut command = Command::cargo_bin("tplr").unwrap();
    command
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("XDG_DATA_HOME", home.path().join("data"))
        .env("TPLR_NON_INTERACTIVE", "1")
        .env_remove("TPLR_API_TOKEN")
        .env_remove("BASILICA_API_TOKEN")
        .env_remove("RUST_LOG")
        .arg("--config")
        .arg(&config)
        .args(args);
    let output = tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&[output.stdout, output.stderr].concat()).into_owned();
    assert!(!text.contains(KEY), "start key appeared in CLI output");
    (output.status.success(), text)
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_response_replay_sends_identical_start_without_catalog_or_ssh_lookup() {
    let server = MockServer::start().await;
    let id = format!("sc1-{}", "a".repeat(64));
    let args = [
        "up",
        "--offering-id",
        &id,
        "--name",
        "gpu",
        "--ssh-public-key-id",
        "ssh1",
        "--idempotency-key",
        KEY,
        "--detach",
    ];
    let body = json!({"offering_id": id, "name":"gpu", "ssh_public_key_id":"ssh1"});
    // The first start was accepted but the client didn't receive its JSON.
    for response in [
        ResponseTemplate::new(201),
        ResponseTemplate::new(200).set_body_json(json!({
            "name":"gpu", "rental_id":"r1", "deployment_id":"d1", "provider":"cyan",
            "status":"starting", "hourly_cost":1.0
        })),
    ] {
        Mock::given(method("POST"))
            .and(path(START))
            .and(header("Idempotency-Key", KEY))
            .and(body_json(body.clone()))
            .respond_with(response)
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
    }
    assert!(!run(&server, &args).await.0);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    let (ok, text) = run(&server, &args).await;
    assert!(ok, "{text}");
    let sent = server.received_requests().await.unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].body, sent[1].body);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_distinguishes_racing_lookup_pending_and_settled() {
    let server = MockServer::start().await;
    for (code, state) in [(404, None), (202, Some("pending")), (204, Some("settled"))] {
        Mock::given(method("POST"))
            .and(path(CANCEL))
            .and(header("Idempotency-Key", KEY))
            .respond_with(ResponseTemplate::new(code))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        let (ok, text) = run(
            &server,
            &["--json", "cancel-start", "--idempotency-key", KEY],
        )
        .await;
        assert_eq!(ok, state.is_some(), "{text}");
        if let Some(state) = state {
            let response = serde_json::from_str::<serde_json::Value>(&text).unwrap();
            assert_eq!(response, json!({"status":state}));
        }
    }
    let sent = server.received_requests().await.unwrap();
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|r| r.body.is_empty()));
}

#[tokio::test(flavor = "multi_thread")]
async fn noninteractive_starts_fail_closed_on_missing_or_inapplicable_key() {
    let server = MockServer::start().await;
    let id = format!("sc1-{}", "a".repeat(64));
    let args = ["up", "--offering-id", &id, "--name", "gpu"];
    let (ok, text) = run(&server, &args).await;
    assert!(!ok && text.contains("--idempotency-key"), "{text}");
    let args = [
        "up",
        "--offering-id",
        "other",
        "--name",
        "gpu",
        "--idempotency-key",
        KEY,
    ];
    let (ok, text) = run(&server, &args).await;
    assert!(!ok && text.contains("sc1-"), "{text}");
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn keyed_purchase_rejects_conflicting_target_compute_and_bourse_flags() {
    let server = MockServer::start().await;
    let id = format!("sc1-{}", "a".repeat(64));
    for extra in [
        &["--compute", "bourse"][..],
        &["h200"],
        &["--image", "example"],
    ] {
        let mut args = vec![
            "up",
            "--offering-id",
            &id,
            "--name",
            "gpu",
            "--ssh-public-key-id",
            "ssh1",
            "--idempotency-key",
            KEY,
            "--detach",
        ];
        args.extend_from_slice(extra);
        let (ok, text) = run(&server, &args).await;
        assert!(
            !ok && text.contains("cannot be used with"),
            "{extra:?}: {text}"
        );
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}
