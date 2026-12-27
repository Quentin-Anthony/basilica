use basilica_sdk::{BalanceDetails, StaffUsage, TemplarClient};
use color_eyre::{eyre::eyre, Help, Result as EyreResult};

use console::style;

use crate::{
    error::CliError,
    output::{format_credits, format_usd, json_output},
    progress::{complete_spinner_and_clear, complete_spinner_error, create_spinner},
};

/// Handle the balance check command
pub async fn handle_check_balance(client: &TemplarClient, json: bool) -> EyreResult<(), CliError> {
    let spinner = create_spinner("Fetching account balance...");

    let balance = client.get_balance_details().await.map_err(|e| {
        complete_spinner_error(spinner.clone(), "Failed to fetch balance");
        CliError::Internal(
            eyre!(e)
                .suggestion("Check your authentication and try again")
                .note("If this persists, the billing service may be temporarily unavailable"),
        )
    })?;

    complete_spinner_and_clear(spinner);

    if json {
        json_output(&balance)?;
    } else {
        display_balance(&balance);
    }

    Ok(())
}

fn display_balance(balance: &BalanceDetails) {
    println!("{}", style("Account Balance").bold());
    println!(
        "  {}: {} credits",
        style("Balance").cyan(),
        style(format_credits(&balance.prepaid.balance))
            .green()
            .bold()
    );
    if balance.company_covered == Some(true) {
        println!("  {}", style("Company covered").bold());
        println!("  {}", usage_summary(balance.staff_usage.as_ref()));
        println!(
            "  Coverage applies to new metered work. Existing prepaid work still uses credits."
        );
        println!("  Inference requires a configured at-cost rate.");
    }
}

fn usage_summary(usage: Option<&StaffUsage>) -> String {
    let Some(usage) = usage else {
        return "Usage at cost unavailable".into();
    };
    let cost = match usage.cost_usd.as_deref() {
        Some(amount) if !usage.incomplete => format_usd(amount),
        _ => format!("incomplete ({} known)", format_usd(&usage.known_cost_usd)),
    };
    format!("Usage at cost ({} UTC): {cost}", usage.month)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_pre_markup_amount_and_distinguishes_incomplete_usage() {
        let mut usage: StaffUsage = serde_json::from_value(serde_json::json!({
            "month":"2026-12", "cost_usd":"100.00", "known_cost_usd":"100.00", "incomplete":false
        }))
        .unwrap();
        assert_eq!(
            usage_summary(Some(&usage)),
            "Usage at cost (2026-12 UTC): $100.00"
        );
        usage.incomplete = true;
        usage.cost_usd = None;
        assert_eq!(
            usage_summary(Some(&usage)),
            "Usage at cost (2026-12 UTC): incomplete ($100.00 known)"
        );
        assert_eq!(usage_summary(None), "Usage at cost unavailable");
    }
}
