//! Installed-command contract with a loopback API and isolated login.
use assert_cmd::Command;
use serde_json::{json, Value};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ID: &str = "sb-0123456789abcdef";
const WHEN: &str = "2026-11-06T10:00:00Z";

async fn create(server: &MockServer, success: bool) -> Value {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("data/tplr");
    std::fs::create_dir_all(&data).unwrap();
    let tokens = json!({"access_token":"token","refresh_token":"refresh"});
    for name in ["auth.json", "auth.dev.json"] {
        std::fs::write(data.join(name), tokens.to_string()).unwrap();
    }
    let mut command = Command::cargo_bin("tplr").unwrap();
    command
        .env_clear()
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("XDG_DATA_HOME", home.path().join("data"))
        .env("TPLR_NO_UPDATE_CHECK", "1")
        .env("TPLR_NON_INTERACTIVE", "1")
        .env("TPLR_API_URL", server.uri())
        .env("TPLR_EXPERIMENTAL_SANDBOX", "1")
        .args([
            "--json",
            "sandbox",
            "create",
            "--job-id",
            "unique",
            "--ttl",
            "600",
            "--network",
            "none",
            "--idempotency-key",
            "unique",
            "--wait",
        ]);
    let output = tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap();
    let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
    assert!(!text.contains("demo-token"));
    assert_eq!(output.status.success(), success, "{text}");
    serde_json::from_str(&text).unwrap_or_else(|_| panic!("expected JSON, got {text}"))
}

#[tokio::test]
async fn grant_denial_and_missing_policy_never_retry_create() {
    for (code, reason) in [(403, "forbidden"), (503, "sandbox_cluster_unavailable")] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/sandboxes"))
            .respond_with(ResponseTemplate::new(code).set_body_json(json!({
                "error": {"code":reason, "message":"access unavailable"}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let result = create(&server, false).await;
        assert!(result.get("error").is_some());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn startup_preserves_original_identity_and_redacts_the_token() {
    for replacement in [false, true] {
        let server = MockServer::start().await;
        let mut sb = json!({
            "id": ID, "profile": "agent", "phase": "pending", "image": "example",
            "cpu": "1", "memory": "2Gi", "ephemeral_storage": "10Gi", "network": "none",
            "ttl_seconds": 600, "host": format!("{ID}.example.com"), "job_id": "unique",
            "created_at": WHEN, "expires_at": "2026-11-06T10:10:00Z",
            "token": "demo-token", "token_expires_at": "2026-11-06T10:03:00Z"
        });
        Mock::given(method("POST"))
            .and(path("/v1/sandboxes"))
            .respond_with(ResponseTemplate::new(201).set_body_json(&sb))
            .expect(1)
            .mount(&server)
            .await;
        sb["phase"] = json!("running");
        if replacement {
            sb["created_at"] = json!("2026-11-06T10:00:01Z");
        }
        Mock::given(method("GET"))
            .and(path(format!("/v1/sandboxes/{ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(sb))
            .expect(1)
            .mount(&server)
            .await;
        let result = create(&server, !replacement).await;
        if replacement {
            assert_eq!(result["error"], "sandbox_not_ready");
            assert_eq!(result["sandbox_id"], ID);
        } else {
            assert_eq!(result["id"], ID);
        }
        assert_eq!(result["job_id"], "unique");
        assert_eq!(result["created_at"], WHEN);
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }
}
