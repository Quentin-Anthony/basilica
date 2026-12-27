//! Waiting for a new deployment to become ready.
//!
//! Shared by `tplr deploy <source>` and the `vllm`, `sglang` and `tau`
//! templates. A deployment is ready only when
//! [`DeploymentResponse::is_ready`] says so: the `Active` state alone means
//! the API accepted the deployment, not that it is serving.

use crate::error::{CliError, DeployError};
use crate::output::print_info;
use crate::progress::{complete_spinner_and_clear, create_spinner};
use basilica_sdk::types::DeploymentResponse;
use basilica_sdk::TemplarClient;
use indicatif::ProgressBar;
use std::time::{Duration, Instant};

/// How the wait loop reports progress.
#[derive(Debug, Clone, Copy)]
pub enum WaitStyle<'a> {
    /// `tplr deploy <source>`: phase lines only with `--show-phases`.
    Generic { show_phases: bool },
    /// A template (`vllm`, `sglang`, `tau`): phase lines always.
    Template { service_name: &'a str },
}

/// Settings for [`wait_for_ready`].
#[derive(Debug, Clone)]
pub struct WaitConfig<'a> {
    /// Longest time to wait, in seconds (`--timeout`).
    pub timeout_secs: u32,
    /// Replicas the request asked for. Shown while the API still reports
    /// zero desired replicas, before the deployment's first status update.
    pub requested_replicas: u32,
    pub style: WaitStyle<'a>,
    /// Suppress progress lines on stdout (`--json`).
    pub quiet: bool,
    /// Fixed poll interval. `None` uses the phase-based default.
    pub poll_interval: Option<Duration>,
}

/// Result of waiting for a deployment.
#[derive(Debug)]
pub enum WaitResult {
    Ready(Box<DeploymentResponse>),
    Failed(String),
    /// Not ready within the timeout; carries the last status seen, if any.
    Timeout(Option<Box<DeploymentResponse>>),
}

/// Poll the deployment until it is ready, fails or the timeout passes.
pub async fn wait_for_ready(
    client: &TemplarClient,
    name: &str,
    config: &WaitConfig<'_>,
) -> Result<WaitResult, CliError> {
    let start = Instant::now();
    let timeout = Duration::from_secs(u64::from(config.timeout_secs));
    let service_name = match config.style {
        WaitStyle::Template { service_name } => Some(service_name),
        WaitStyle::Generic { .. } => None,
    };
    let print_lines = !config.quiet
        && match config.style {
            WaitStyle::Generic { show_phases } => show_phases,
            WaitStyle::Template { .. } => true,
        };

    let mut spinner = Some(create_spinner(&match service_name {
        Some(service) => format!("Waiting for {} summons...", service),
        None => "Waiting for summons...".to_string(),
    }));
    // `None` until the first poll; then the last phase seen ("" if none).
    let mut last_phase: Option<String> = None;
    let mut last_step: Option<String> = None;
    let mut last_pct: Option<i64> = None;
    let mut last_status: Option<Box<DeploymentResponse>> = None;

    let mut consecutive_errors = 0u32;
    let result = loop {
        let status = match client.get_deployment(name).await {
            Ok(status) => {
                consecutive_errors = 0;
                status
            }
            // A long wait should survive a brief API or network blip.
            Err(e) if is_transient(&e) && consecutive_errors < MAX_POLL_RETRIES => {
                consecutive_errors += 1;
                let elapsed = start.elapsed();
                if elapsed >= timeout {
                    break WaitResult::Timeout(last_status.take());
                }
                let backoff = config
                    .poll_interval
                    .unwrap_or(Duration::from_secs(2 * u64::from(consecutive_errors)));
                tokio::time::sleep(backoff.min(timeout - elapsed)).await;
                continue;
            }
            Err(e) => {
                clear(&mut spinner);
                return Err(CliError::Api(e));
            }
        };

        let phase = current_phase(&status).unwrap_or_default().to_string();
        let step = current_step(&status).map(str::to_string);
        let phase_changed = last_phase.as_deref() != Some(phase.as_str());
        let step_changed = step.is_some() && step != last_step;

        if print_lines && (phase_changed || step_changed) {
            clear(&mut spinner);
            if phase_changed {
                print_info(&phase_line(&phase, &status, service_name));
            }
            if let Some(step) = step.as_deref().filter(|_| step_changed) {
                print_info(&format!("  Step: {}", step));
            }
        }
        if print_lines && phase == "storage_sync" {
            if let Some(pct) = status.progress.as_ref().and_then(|p| p.percentage) {
                // One line per whole-percent change, not one per poll.
                let whole = pct.floor() as i64;
                if last_pct != Some(whole) {
                    clear(&mut spinner);
                    print_info(&format!("  Storage sync: {:.1}%", pct));
                    last_pct = Some(whole);
                }
            }
        }

        let message = spinner_message(&status, config.requested_replicas);
        match spinner.as_ref() {
            Some(bar) => bar.set_message(message),
            None => spinner = Some(create_spinner(&message)),
        }
        last_phase = Some(phase);
        if step.is_some() {
            last_step = step;
        }

        if status.is_ready() {
            break WaitResult::Ready(Box::new(status));
        }
        if status.state == "Failed" || status.phase.as_deref() == Some("failed") {
            let reason = status
                .message
                .clone()
                .unwrap_or_else(|| "Unknown error".to_string());
            break WaitResult::Failed(reason);
        }
        if status.state == "Terminating" || status.phase.as_deref() == Some("terminating") {
            break WaitResult::Failed(
                "Summons is being terminated - it may have been deleted externally".to_string(),
            );
        }
        if let Some(phase) = current_phase(&status).filter(|p| STOPPED_PHASES.contains(p)) {
            break WaitResult::Failed(format!(
                "Summons stopped in phase '{}' before it was ready",
                phase
            ));
        }

        let elapsed = start.elapsed();
        let interval = config
            .poll_interval
            .unwrap_or_else(|| default_poll_interval(status.phase.as_deref()));
        if elapsed >= timeout {
            break WaitResult::Timeout(Some(Box::new(status)));
        }
        last_status = Some(Box::new(status));
        tokio::time::sleep(interval.min(timeout - elapsed)).await;
    };

    clear(&mut spinner);
    Ok(result)
}

/// Retryable poll errors tolerated in a row before the wait gives up.
const MAX_POLL_RETRIES: u32 = 5;

/// Phases in which the deployment has finished without becoming ready, so
/// waiting would only run out the timeout. `suspended` is not here: a queued
/// deployment can be suspended and later admitted.
const STOPPED_PHASES: &[&str] = &["succeeded", "cancelled"];

/// Poll errors worth retrying: network errors and timeouts, rate limiting,
/// and server errors (the SDK reports a 5xx as `Internal`).
fn is_transient(error: &basilica_sdk::error::ApiError) -> bool {
    use basilica_sdk::error::ApiError;
    error.is_retryable()
        || matches!(
            error,
            ApiError::RateLimitExceeded | ApiError::Internal { .. }
        )
}

fn clear(spinner: &mut Option<ProgressBar>) {
    if let Some(bar) = spinner.take() {
        complete_spinner_and_clear(bar);
    }
}

fn default_poll_interval(phase: Option<&str>) -> Duration {
    match phase {
        Some("scheduling") | Some("pulling") => Duration::from_secs(10),
        Some("storage_sync") => Duration::from_secs(3),
        _ => Duration::from_secs(5),
    }
}

/// The reported phase, or `None` when the API has not reported one yet.
fn current_phase(status: &DeploymentResponse) -> Option<&str> {
    status
        .phase
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
}

/// The reported progress step, or `None` when there is none.
fn current_step(status: &DeploymentResponse) -> Option<&str> {
    status
        .progress
        .as_ref()
        .map(|p| p.current_step.trim())
        .filter(|s| !s.is_empty())
}

/// Replica counts for display, using the requested count while the API
/// still reports zero desired replicas.
pub fn replica_counts(status: &DeploymentResponse, requested_replicas: u32) -> (u32, u32) {
    let desired = if status.replicas.desired == 0 {
        requested_replicas
    } else {
        status.replicas.desired
    };
    (status.replicas.ready, desired)
}

fn spinner_message(status: &DeploymentResponse, requested_replicas: u32) -> String {
    let (ready, desired) = replica_counts(status, requested_replicas);
    let phase = current_phase(status).unwrap_or("pending");
    let container_suffix = super::helpers::container_status_suffix(status)
        .or_else(|| super::helpers::failed_restart_suffix(phase, status.phase_progress))
        .unwrap_or_default();
    let step = current_step(status)
        .map(|s| format!(" - {}", s))
        .unwrap_or_default();
    format!(
        "Phase: {} ({}/{} ready){}{}",
        phase, ready, desired, step, container_suffix
    )
}

fn phase_line(phase: &str, status: &DeploymentResponse, service_name: Option<&str>) -> String {
    let (ready, desired) = (status.replicas.ready, status.replicas.desired);
    let service = service_name.unwrap_or("application");
    match phase {
        "" | "pending" => "Summons created, waiting for scheduler...".to_string(),
        "scheduling" => match service_name {
            Some(_) => "Finding suitable GPU node...".to_string(),
            None => "Finding suitable node for summons...".to_string(),
        },
        "pulling" => match service_name {
            Some(service) => format!("Pulling {} container image...", service),
            None => "Pulling container image...".to_string(),
        },
        "initializing" => "Running init containers...".to_string(),
        "storage_sync" => "Syncing storage volume...".to_string(),
        "starting" => match service_name {
            Some(service) => format!("Starting {} server (loading model)...", service),
            None => format!("Starting {} container...", service),
        },
        "health_check" => "Running health checks...".to_string(),
        "ready" => format!("Summons ready! {}/{} replicas running", ready, desired),
        "degraded" => format!("Summons degraded: {}/{} replicas ready", ready, desired),
        "failed" => "Summons failed".to_string(),
        "terminating" => "Summons is being terminated...".to_string(),
        other => format!("Phase: {}", other),
    }
}

/// The error for a deployment that was not ready within `--timeout`.
///
/// Names the last phase and step, and says the deployment keeps running
/// (until its TTL, if it has one), because the CLI does not delete it.
pub fn timeout_error(
    display: &str,
    timeout_secs: u32,
    last: Option<&DeploymentResponse>,
    ttl_secs: Option<u32>,
) -> CliError {
    let phase = last.and_then(current_phase).unwrap_or("unknown");
    let mut detail = format!("last phase: {}", phase);
    if let Some(step) = last.and_then(current_step) {
        detail.push_str(&format!(", step: {}", step));
    }
    if let Some(status) = last {
        detail.push_str(&format!(
            ", replicas: {}/{} ready",
            status.replicas.ready, status.replicas.desired
        ));
    }
    let lifetime = match ttl_secs {
        Some(ttl) if ttl > 0 => format!(
            "It is still running and is deleted when its TTL of {}s expires.",
            ttl
        ),
        _ => "It is still running and has no TTL, so it keeps running until you delete it."
            .to_string(),
    };
    CliError::Deploy(DeployError::Timeout {
        name: display.to_string(),
        timeout_secs,
        detail: format!(
            "{}. {} Check it with 'tplr summon status {}' or delete it with 'tplr summon delete {}'.",
            detail, lifetime, display, display
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use basilica_sdk::types::{DeploymentProgress, ReplicaStatus};
    use basilica_sdk::ClientBuilder;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Respond, ResponseTemplate};

    fn status(state: &str, phase: Option<&str>, ready: u32, desired: u32) -> DeploymentResponse {
        DeploymentResponse {
            instance_name: "uuid-1".to_string(),
            friendly_name: "uat-vllm".to_string(),
            user_id: "user-1".to_string(),
            namespace: "u-user-1".to_string(),
            image: "vllm/vllm-openai:latest".to_string(),
            state: state.to_string(),
            url: "https://uuid-1.example.test".to_string(),
            replicas: ReplicaStatus { desired, ready },
            created_at: "2026-12-25T00:00:00Z".to_string(),
            public: true,
            updated_at: None,
            pods: None,
            phase: phase.map(str::to_string),
            message: None,
            progress: None,
            share_token: None,
            share_url: None,
            websocket: None,
            public_metadata: false,
            distributed: None,
            container_statuses: Vec::new(),
            phase_progress: 0,
        }
    }

    fn with_step(mut s: DeploymentResponse, step: &str) -> DeploymentResponse {
        s.progress = Some(DeploymentProgress {
            current_step: step.to_string(),
            percentage: None,
            elapsed_seconds: 0,
        });
        s
    }

    #[test]
    fn readiness_predicate() {
        // The reported bug: Active with no ready replica.
        assert!(!status("Active", Some("scheduling"), 0, 1).is_ready());
        // Before the first status update the API reports 0/0 and no phase.
        assert!(!status("Active", Some(""), 0, 0).is_ready());
        assert!(!status("Active", None, 0, 0).is_ready());
        assert!(!status("Active", Some("health_check"), 1, 1).is_ready());
        assert!(!status("Active", Some("starting"), 1, 1).is_ready());
        assert!(status("Active", Some("ready"), 1, 1).is_ready());
    }

    #[test]
    fn replica_counts_fall_back_to_requested() {
        assert_eq!(replica_counts(&status("Active", None, 0, 0), 1), (0, 1));
        assert_eq!(replica_counts(&status("Active", None, 0, 3), 1), (0, 3));
    }

    #[test]
    fn spinner_shows_phase_step_and_desired() {
        let s = with_step(
            status("Active", Some("scheduling"), 0, 1),
            "Waiting for node assignment",
        );
        assert_eq!(
            spinner_message(&s, 1),
            "Phase: scheduling (0/1 ready) - Waiting for node assignment"
        );
        assert_eq!(
            spinner_message(&status("Active", Some(""), 0, 0), 1),
            "Phase: pending (0/1 ready)"
        );
    }

    #[test]
    fn timeout_error_names_phase_step_and_ttl() {
        let s = with_step(
            status("Active", Some("scheduling"), 0, 1),
            "Waiting for node assignment",
        );
        let msg = timeout_error("uat-vllm", 900, Some(&s), Some(1800)).to_string();
        assert!(msg.contains("not ready after 900s"), "{msg}");
        assert!(msg.contains("last phase: scheduling"), "{msg}");
        assert!(msg.contains("step: Waiting for node assignment"), "{msg}");
        assert!(msg.contains("replicas: 0/1 ready"), "{msg}");
        assert!(msg.contains("still running"), "{msg}");
        assert!(msg.contains("TTL of 1800s"), "{msg}");

        let msg = timeout_error("uat-vllm", 900, None, None).to_string();
        assert!(msg.contains("last phase: unknown"), "{msg}");
        assert!(msg.contains("no TTL"), "{msg}");
    }

    /// Serves the given bodies in order, repeating the last one.
    struct Sequence {
        bodies: Vec<serde_json::Value>,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl Respond for Sequence {
        fn respond(&self, _: &wiremock::Request) -> ResponseTemplate {
            let i = self
                .calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                .min(self.bodies.len() - 1);
            ResponseTemplate::new(200).set_body_json(&self.bodies[i])
        }
    }

    async fn server_with(bodies: Vec<serde_json::Value>) -> (MockServer, TemplarClient) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/deployments/uuid-1"))
            .respond_with(Sequence {
                bodies,
                calls: Default::default(),
            })
            .mount(&server)
            .await;
        let client = ClientBuilder::default()
            .base_url(server.uri())
            .with_tokens("test-token", "refresh-token")
            .build()
            .unwrap();
        (server, client)
    }

    fn body(phase: &str, ready: u32, desired: u32, step: Option<&str>) -> serde_json::Value {
        let mut v = json!({
            "instanceName": "uuid-1",
            "friendlyName": "uat-vllm",
            "userId": "user-1",
            "namespace": "u-user-1",
            "state": "Active",
            "url": "https://uuid-1.example.test",
            "replicas": { "desired": desired, "ready": ready },
            "createdAt": "2026-12-25T00:00:00Z",
            "phase": phase,
        });
        if let Some(step) = step {
            v["progress"] = json!({ "currentStep": step, "elapsedSeconds": 1 });
        }
        v
    }

    fn config(timeout_secs: u32) -> WaitConfig<'static> {
        WaitConfig {
            timeout_secs,
            requested_replicas: 1,
            style: WaitStyle::Template {
                service_name: "vLLM",
            },
            quiet: true,
            poll_interval: Some(Duration::from_millis(10)),
        }
    }

    #[tokio::test]
    async fn waits_past_active_until_replicas_are_ready() {
        let (server, client) = server_with(vec![
            body("", 0, 0, None),
            body("scheduling", 0, 1, Some("Waiting for node assignment")),
            body("starting", 0, 1, None),
            body("health_check", 1, 1, None),
            body("ready", 1, 1, None),
        ])
        .await;

        let result = wait_for_ready(&client, "uuid-1", &config(30))
            .await
            .unwrap();
        match result {
            WaitResult::Ready(d) => {
                assert_eq!(d.replicas.ready, 1);
                assert_eq!(d.replicas.desired, 1);
                assert_eq!(d.phase.as_deref(), Some("ready"));
            }
            other => panic!("expected ready, got {other:?}"),
        }
        assert_eq!(server.received_requests().await.unwrap().len(), 5);
    }

    #[tokio::test]
    async fn times_out_with_last_status_when_never_ready() {
        let (_server, client) = server_with(vec![body(
            "scheduling",
            0,
            1,
            Some("Waiting for node assignment"),
        )])
        .await;

        let started = Instant::now();
        let result = wait_for_ready(&client, "uuid-1", &config(1)).await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        match result {
            WaitResult::Timeout(Some(last)) => {
                assert_eq!(last.phase.as_deref(), Some("scheduling"));
                assert_eq!(
                    last.progress.as_ref().map(|p| p.current_step.as_str()),
                    Some("Waiting for node assignment")
                );
            }
            other => panic!("expected timeout, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn zero_zero_active_is_never_ready() {
        let (_server, client) = server_with(vec![body("", 0, 0, None)]).await;
        let result = wait_for_ready(&client, "uuid-1", &config(1)).await.unwrap();
        assert!(matches!(result, WaitResult::Timeout(Some(_))), "{result:?}");
    }

    #[tokio::test]
    async fn survives_a_transient_poll_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/deployments/uuid-1"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/deployments/uuid-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body("ready", 1, 1, None)))
            .mount(&server)
            .await;
        let client = ClientBuilder::default()
            .base_url(server.uri())
            .with_tokens("test-token", "refresh-token")
            .build()
            .unwrap();

        let result = wait_for_ready(&client, "uuid-1", &config(30))
            .await
            .unwrap();
        assert!(matches!(result, WaitResult::Ready(_)), "{result:?}");
    }

    #[tokio::test]
    async fn terminating_and_finished_phases_stop_the_wait() {
        for phase in ["terminating", "succeeded", "cancelled"] {
            let (_server, client) = server_with(vec![body(phase, 0, 1, None)]).await;
            let result = wait_for_ready(&client, "uuid-1", &config(30))
                .await
                .unwrap();
            assert!(
                matches!(result, WaitResult::Failed(_)),
                "{phase}: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn failed_phase_stops_the_wait() {
        let mut failed = body("failed", 0, 1, None);
        failed["message"] = json!("image pull failed");
        let (_server, client) = server_with(vec![body("pulling", 0, 1, None), failed]).await;
        let result = wait_for_ready(&client, "uuid-1", &config(30))
            .await
            .unwrap();
        match result {
            WaitResult::Failed(reason) => assert_eq!(reason, "image pull failed"),
            other => panic!("expected failure, got {other:?}"),
        }
    }
}
