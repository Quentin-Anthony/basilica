//! Card funding flow: create a Stripe-backed card purchase via
//! basilica-api, open it in the browser, and poll until it completes or
//! expires.

use std::time::Duration;

use chrono::{DateTime, Utc};

use basilica_sdk::error::ApiError;
use basilica_sdk::types::{
    CardPurchaseResponse, CardPurchaseStatus, CardPurchaseSummary, CreateCardPurchaseRequest,
};
use basilica_sdk::TemplarClient;
use color_eyre::{eyre::eyre, Result as EyreResult};
use console::style;
use dialoguer::{theme::ColorfulTheme, Input};
use tracing::warn;
use uuid::Uuid;

use crate::{
    error::CliError,
    output::{format_cents, json_output},
    progress::{complete_spinner_and_clear, complete_spinner_error, create_spinner},
};

/// `amount_cents` bounds the SDK accepts before even hitting the server.
/// Matches basilica-stripe's default config of $10–$5000.
const MIN_USD: u32 = 10;
const MAX_USD: u32 = 5000;

/// How often the poll loop checks purchase status: often while the user is
/// likely at the checkout page, then slower for the rest of its 24 hours.
const POLL_INTERVAL: Duration = Duration::from_secs(5);
const SLOW_POLL_INTERVAL: Duration = Duration::from_secs(30);
const FAST_POLL_PERIOD: chrono::Duration = chrono::Duration::minutes(30);
/// How long to keep polling after the checkout's own expiry, so the expiry
/// itself is observed rather than a timeout.
const EXPIRY_GRACE: chrono::Duration = chrono::Duration::minutes(2);
/// Polling ceiling while the expiry is not yet known (the server always sends
/// it; this only bounds a server that does not). Checkout sessions last 24
/// hours.
const FALLBACK_POLL_TIMEOUT: chrono::Duration = chrono::Duration::hours(24);

pub async fn handle_card_funding(
    client: &TemplarClient,
    amount_usd: Option<u32>,
    json: bool,
) -> EyreResult<(), CliError> {
    let amount_usd = match amount_usd {
        Some(n) => n,
        None => prompt_amount_usd()?,
    };
    let amount_cents = u64::from(amount_usd) * 100;

    let idempotency_key = Uuid::new_v4().to_string();
    let spinner = create_spinner("Creating card purchase...");
    let purchase = match client
        .create_card_purchase(
            &CreateCardPurchaseRequest { amount_cents },
            &idempotency_key,
        )
        .await
    {
        Ok(session) => {
            complete_spinner_and_clear(spinner);
            session
        }
        Err(err) => {
            complete_spinner_error(spinner, "Failed to create card purchase");
            return Err(map_create_error(err));
        }
    };

    if json {
        json_output(&purchase)?;
        return Ok(());
    }

    print_checkout_url(&purchase);
    open_in_browser(&purchase.checkout_url);

    match wait_for_terminal_state(client, &purchase.id).await {
        PollOutcome::Completed(summary) => {
            announce_success(&summary);
            Ok(())
        }
        PollOutcome::Expired(summary) => Err(CliError::Internal(eyre!(
            "{}",
            expired_message(&summary)
        ))),
        PollOutcome::Timeout => Err(CliError::Internal(eyre!(
            "Stopped waiting for payment. If you completed the checkout, run 'tplr balance' to see the new balance, or 'tplr fund list' for the purchase."
        ))),
        PollOutcome::Cancelled => Err(CliError::Internal(eyre!(
            "Cancelled. If you completed the payment, run 'tplr balance' to see the new balance."
        ))),
        PollOutcome::PollFailed(err) => Err(CliError::Internal(eyre!(
            "Stopped waiting for payment: {err}. The checkout page still works; a payment made there is still credited. Run 'tplr fund list' later to see the purchase."
        ))),
    }
}

fn prompt_amount_usd() -> Result<u32, CliError> {
    let theme = ColorfulTheme::default();
    let amount: u32 = Input::with_theme(&theme)
        .with_prompt(format!("Amount in USD (${}-${})", MIN_USD, MAX_USD))
        .validate_with(|input: &u32| {
            if (MIN_USD..=MAX_USD).contains(input) {
                Ok(())
            } else {
                Err(format!(
                    "Amount must be between ${} and ${}",
                    MIN_USD, MAX_USD
                ))
            }
        })
        .interact_text()
        .map_err(|e| CliError::Internal(e.into()))?;
    Ok(amount)
}

fn map_create_error(err: ApiError) -> CliError {
    match &err {
        ApiError::BadRequest { message } => CliError::Internal(eyre!(
            "Card purchase rejected: {message}. Amounts must be whole dollars between ${} and ${}.",
            MIN_USD,
            MAX_USD
        )),
        // The server's own text for the customer, for example the new-account
        // card limit with what is left and when it ends.
        ApiError::Authorization { message } if !message.is_empty() => {
            CliError::Internal(eyre!("{message}"))
        }
        ApiError::ServiceUnavailable => CliError::Internal(eyre!(
            "Card funding is not available right now. Try again in a few minutes."
        )),
        _ => CliError::Api(err),
    }
}

fn print_checkout_url(purchase: &CardPurchaseResponse) {
    println!("{}", style("Funding method: Card").bold());
    println!();
    println!("Complete your purchase at:");
    println!("  {}", style(&purchase.checkout_url).cyan().underlined());
    println!();
    println!(
        "  {}: {}",
        style("Amount").dim(),
        style(format_cents(purchase.requested_amount_cents)).bold()
    );
    println!();
}

fn open_in_browser(url: &str) {
    if let Err(err) = webbrowser::open(url) {
        warn!(%err, "failed to open browser; user can paste the URL manually");
    }
}

enum PollOutcome {
    Completed(Box<CardPurchaseSummary>),
    Expired(Box<CardPurchaseSummary>),
    Timeout,
    Cancelled,
    /// Polling hit an error that retrying will not fix (signed out, no
    /// access, purchase not found).
    PollFailed(ApiError),
}

/// The cardholder-facing text for a failure reason from the purchase API.
fn failure_text(reason: Option<&str>) -> &'static str {
    match reason {
        Some("insufficient_funds") => "the card has insufficient funds",
        Some("expired_card") => "the card has expired",
        Some("incorrect_cvc") => "the security code (CVC) is incorrect",
        Some("incorrect_number") => "the card number is incorrect",
        Some("card_not_supported") => "the card does not support this purchase",
        Some("currency_not_supported") => "the card does not support payments in USD",
        Some("processing_error") => "an error occurred while processing the card",
        Some("authentication_failed") => "the card's verification (3D Secure) was not completed",
        _ => "the card was declined",
    }
}

fn expired_message(s: &CardPurchaseSummary) -> String {
    match s.failed_payment_attempts {
        0 => "Card purchase expired before payment completed. Run 'tplr fund' again to start a new purchase.".to_string(),
        _ => format!(
            "Card purchase expired after {} failed payment attempt(s); the last failed because {}. \
             No money was taken and no credits were added. Run 'tplr fund' again to start a new purchase, \
             or use another card.",
            s.failed_payment_attempts,
            failure_text(s.last_payment_failure.as_deref())
        ),
    }
}

fn poll_interval(elapsed: chrono::Duration) -> Duration {
    if elapsed < FAST_POLL_PERIOD {
        POLL_INTERVAL
    } else {
        SLOW_POLL_INTERVAL
    }
}

/// When to stop polling: shortly after the checkout's own expiry.
fn poll_deadline(started: DateTime<Utc>, expires_at: Option<DateTime<Utc>>) -> DateTime<Utc> {
    match expires_at {
        Some(expires_at) => expires_at + EXPIRY_GRACE,
        None => started + FALLBACK_POLL_TIMEOUT,
    }
}

async fn wait_for_terminal_state(client: &TemplarClient, purchase_id: &str) -> PollOutcome {
    let spinner = create_spinner(
        "Waiting for payment... (Ctrl-C stops waiting; a payment made later is still credited)",
    );
    let outcome = tokio::select! {
        _ = tokio::signal::ctrl_c() => PollOutcome::Cancelled,
        outcome = poll_loop(client, purchase_id, &spinner) => outcome,
    };
    match &outcome {
        PollOutcome::Completed(_) => complete_spinner_and_clear(spinner),
        PollOutcome::Expired(_) => complete_spinner_error(spinner, "Card purchase expired"),
        PollOutcome::Timeout => complete_spinner_error(spinner, "Timed out waiting for payment"),
        PollOutcome::Cancelled => complete_spinner_error(spinner, "Cancelled"),
        PollOutcome::PollFailed(_) => complete_spinner_error(spinner, "Stopped waiting"),
    }
    outcome
}

async fn poll_loop(
    client: &TemplarClient,
    purchase_id: &str,
    spinner: &indicatif::ProgressBar,
) -> PollOutcome {
    let started = Utc::now();
    let mut deadline = poll_deadline(started, None);
    let mut expiry_announced = false;
    let mut failures_seen = 0u64;
    let mut last_summary: Option<CardPurchaseSummary> = None;
    loop {
        tokio::time::sleep(poll_interval(Utc::now() - started)).await;
        if Utc::now() >= deadline {
            // Past the checkout's own expiry but the expiry was not reported
            // yet (late webhook or a fast local clock): the page is closed, so
            // say it expired, with the failed attempts.
            return match last_summary {
                Some(s) if s.expires_at.is_some_and(|e| e <= Utc::now()) => {
                    PollOutcome::Expired(Box::new(s))
                }
                _ => PollOutcome::Timeout,
            };
        }
        match client.get_card_purchase(purchase_id).await {
            Ok(summary) => {
                if !expiry_announced {
                    if let Some(expires_at) = summary.expires_at {
                        deadline = poll_deadline(started, Some(expires_at));
                        expiry_announced = true;
                        spinner.suspend(|| {
                            println!(
                                "The checkout page stays open until {}.",
                                expires_at
                                    .with_timezone(&chrono::Local)
                                    .format("%Y-%m-%d %H:%M %Z")
                            );
                        });
                    }
                }
                if summary.failed_payment_attempts > failures_seen {
                    failures_seen = summary.failed_payment_attempts;
                    spinner.suspend(|| {
                        println!(
                            "{} Payment attempt failed: {}. No money was taken. You can try again, \
                             or with another card, on the same checkout page.",
                            style("✗").red().bold(),
                            failure_text(summary.last_payment_failure.as_deref())
                        );
                    });
                }
                match summary.status {
                    CardPurchaseStatus::Completed => {
                        return PollOutcome::Completed(Box::new(summary))
                    }
                    CardPurchaseStatus::Expired => return PollOutcome::Expired(Box::new(summary)),
                    CardPurchaseStatus::Pending | CardPurchaseStatus::Unspecified => {
                        last_summary = Some(summary);
                        continue;
                    }
                }
            }
            Err(err) if is_permanent(&err) => return PollOutcome::PollFailed(err),
            Err(err) => {
                // Transient failures (network blip, server hiccup) should not
                // abort the loop — Stripe will still move the session forward
                // and the next tick will observe the final state.
                warn!(%err, "poll: transient failure fetching session, will retry");
                continue;
            }
        }
    }
}

/// Errors that polling again will not fix. Waiting up to a day on them would
/// leave the user watching a spinner for nothing.
fn is_permanent(err: &ApiError) -> bool {
    matches!(
        err,
        ApiError::MissingAuthentication { .. }
            | ApiError::Authentication { .. }
            | ApiError::Authorization { .. }
            | ApiError::NotFound { .. }
            | ApiError::BadRequest { .. }
            | ApiError::InvalidRequest { .. }
    )
}

fn announce_success(summary: &CardPurchaseSummary) {
    let paid = summary
        .paid_amount_cents
        .unwrap_or(summary.requested_amount_cents);
    println!(
        "{} {} added — run {} to see your credit balance.",
        style("✓").green().bold(),
        style(format_cents(paid)).bold(),
        style("'tplr balance'").yellow()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(failed: u64, reason: Option<&str>) -> CardPurchaseSummary {
        CardPurchaseSummary {
            id: "cs_test".into(),
            status: CardPurchaseStatus::Expired,
            requested_amount_cents: 1000,
            paid_amount_cents: None,
            checkout_url: "https://checkout.stripe.test/cs_test".into(),
            created_at: None,
            completed_at: None,
            expires_at: None,
            receipt_url: None,
            invoice_id: None,
            invoice_number: None,
            hosted_invoice_url: None,
            invoice_pdf: None,
            failed_payment_attempts: failed,
            last_payment_failure: reason.map(String::from),
            last_payment_failed_at: None,
        }
    }

    #[test]
    fn a_refusal_is_shown_in_the_servers_own_words() {
        let message = "You can still buy up to $50 now.";
        let err = map_create_error(ApiError::Authorization {
            message: message.into(),
        });
        assert_eq!(err.to_string(), message);
    }

    #[test]
    fn errors_that_retrying_cannot_fix_stop_the_wait() {
        assert!(is_permanent(&ApiError::NotFound {
            resource: "purchase".into()
        }));
        assert!(is_permanent(&ApiError::Authentication {
            message: "expired".into()
        }));
        assert!(!is_permanent(&ApiError::ServiceUnavailable));
        assert!(!is_permanent(&ApiError::Timeout));
        assert!(!is_permanent(&ApiError::Internal {
            message: "x".into()
        }));
    }

    #[test]
    fn polling_slows_down_after_the_first_half_hour() {
        assert_eq!(poll_interval(chrono::Duration::minutes(1)), POLL_INTERVAL);
        assert_eq!(
            poll_interval(chrono::Duration::hours(2)),
            SLOW_POLL_INTERVAL
        );
    }

    #[test]
    fn polling_follows_the_checkout_expiry_not_thirty_minutes() {
        let started = Utc::now();
        let expires = started + chrono::Duration::hours(24);
        assert_eq!(
            poll_deadline(started, Some(expires)),
            expires + EXPIRY_GRACE
        );
        assert_eq!(
            poll_deadline(started, None),
            started + FALLBACK_POLL_TIMEOUT
        );
    }

    #[test]
    fn expiry_message_names_the_failed_attempts() {
        let msg = expired_message(&summary(2, Some("insufficient_funds")));
        assert!(msg.contains("2 failed payment attempt"), "{msg}");
        assert!(msg.contains("insufficient funds"), "{msg}");
        let msg = expired_message(&summary(0, None));
        assert!(
            msg.starts_with("Card purchase expired before payment"),
            "{msg}"
        );
    }

    #[test]
    fn unknown_reasons_read_as_a_plain_decline() {
        assert_eq!(failure_text(Some("something_new")), "the card was declined");
        assert_eq!(failure_text(None), "the card was declined");
        assert_eq!(failure_text(Some("card_declined")), "the card was declined");
    }
}
