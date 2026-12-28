//! Auth0 configuration constants for Basilica authentication
//!
//! These constants can be overridden at compile-time via environment variables
//! or at runtime via environment variables. The priority order is:
//! 1. Runtime environment variable (highest; `TPLR_AUTH0_*`, then `BASILICA_AUTH0_*`)
//! 2. Compile-time environment variable
//! 3. Production (lowest; see `auth_build.rs`)
//!
//! The development tenant is never a default: a developer names it, at build or
//! at run time (`scripts/localnet/auth0-dev.env` in the backend repository).

use once_cell::sync::Lazy;

// Include the generated compile-time constants
include!(concat!(env!("OUT_DIR"), "/build_constants.rs"));

/// Get Auth0 domain, checking runtime env var first, then falling back to compile-time constant
pub fn auth0_domain() -> &'static str {
    static RUNTIME_VALUE: Lazy<Option<String>> =
        Lazy::new(|| crate::tplr_env::var("BASILICA_AUTH0_DOMAIN").ok());

    RUNTIME_VALUE.as_deref().unwrap_or(AUTH0_DOMAIN)
}

/// Get Auth0 client ID, checking runtime env var first, then falling back to compile-time constant
pub fn auth0_client_id() -> &'static str {
    static RUNTIME_VALUE: Lazy<Option<String>> =
        Lazy::new(|| crate::tplr_env::var("BASILICA_AUTH0_CLIENT_ID").ok());

    RUNTIME_VALUE.as_deref().unwrap_or(AUTH0_CLIENT_ID)
}

/// Get Auth0 audience, checking runtime env var first, then falling back to compile-time constant
pub fn auth0_audience() -> &'static str {
    static RUNTIME_VALUE: Lazy<Option<String>> =
        Lazy::new(|| crate::tplr_env::var("BASILICA_AUTH0_AUDIENCE").ok());

    RUNTIME_VALUE.as_deref().unwrap_or(AUTH0_AUDIENCE)
}

/// Get Auth0 issuer URL, checking runtime env var first, then falling back to compile-time constant
pub fn auth0_issuer() -> &'static str {
    static RUNTIME_VALUE: Lazy<Option<String>> =
        Lazy::new(|| crate::tplr_env::var("BASILICA_AUTH0_ISSUER").ok());

    RUNTIME_VALUE.as_deref().unwrap_or(AUTH0_ISSUER)
}

/// Default callback ports for OAuth flow
/// These are non-standard ports that should be registered in Auth0's Allowed Callback URLs
/// Using less common ports to avoid conflicts with typical development services
pub const AUTH_CALLBACK_PORTS: &[u16] = &[34521, 45632, 23457, 51234, 38901];

/// Get Auth0 callback ports
pub fn auth0_callback_ports() -> &'static [u16] {
    AUTH_CALLBACK_PORTS
}

const DEV_AUTH0_DOMAIN: &str = "dev-ndynjuhl74mrh162.us.auth0.com";

/// Check if running in development environment
///
/// Returns `true` when the Auth0 domain is the shared development tenant, which has to be
/// chosen with the `TPLR_AUTH0_*` (or legacy `BASILICA_AUTH0_*`) settings. Returns `false`
/// for production, the default, and for any other tenant.
///
/// # Examples
///
/// ```
/// use basilica_common::is_development_environment;
///
/// if is_development_environment() {
///     println!("Running in development mode");
/// } else {
///     println!("Signing in to production, staging or a custom tenant");
/// }
/// ```
pub fn is_development_environment() -> bool {
    auth0_domain() == DEV_AUTH0_DOMAIN
}
