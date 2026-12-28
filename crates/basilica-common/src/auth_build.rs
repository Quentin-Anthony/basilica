//! Which Auth0 tenant a build signs in to. `build.rs` includes this file; the
//! library compiles it only for its tests.
//!
//! The default is production, because a build without any settings is what a
//! customer gets: a published wheel, a source distribution compiled by `pip`,
//! or the CLI built from source. Any other tenant is an explicit choice of all
//! four values. These are public identifiers, not secrets.

/// The settings, each with its production value.
pub const PRODUCTION: [(&str, &str); 4] = [
    ("AUTH0_DOMAIN", "auth.basilica.ai"),
    ("AUTH0_CLIENT_ID", "KXOhOXiQiLdD3JUfHWesdlNqBlXBDQ0E"),
    ("AUTH0_AUDIENCE", "https://api.basilica.ai/"),
    ("AUTH0_ISSUER", "https://auth.basilica.ai/"),
];

/// The values to compile in, in the order of [`PRODUCTION`].
///
/// `get` reads a build variable; `TPLR_*` wins over `BASILICA_*`, and a blank
/// value counts as not set (an undefined GitHub Actions variable expands to
/// one). Some values without the others is an error: a client ID is only known
/// to its own tenant, so a mix could never sign in.
pub fn resolve(
    get: impl Fn(&str) -> Option<String>,
) -> Result<[(&'static str, String); 4], String> {
    let given = PRODUCTION.map(|(name, _)| {
        ["TPLR", "BASILICA"].iter().find_map(|prefix| {
            get(&format!("{prefix}_{name}")).filter(|value| !value.trim().is_empty())
        })
    });
    let missing: Vec<String> = PRODUCTION
        .iter()
        .zip(&given)
        .filter(|(_, value)| value.is_none())
        .map(|((name, _), _)| format!("TPLR_{name}"))
        .collect();
    if !missing.is_empty() && missing.len() < PRODUCTION.len() {
        return Err(format!(
            "the Auth0 build settings are incomplete: {} not set. Set all four \
             TPLR_AUTH0_* (or BASILICA_AUTH0_*) values, or none for production",
            missing.join(", ")
        ));
    }
    let mut given = given.into_iter();
    Ok(PRODUCTION.map(|(name, production)| {
        let value = given.next().flatten();
        (name, value.unwrap_or_else(|| production.to_string()))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_with(set: &[(&str, &str)]) -> Result<Vec<String>, String> {
        resolve(|name| {
            set.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
        })
        .map(|values| values.into_iter().map(|(_, value)| value).collect())
    }

    #[test]
    fn a_build_without_settings_signs_in_to_production() {
        let production = PRODUCTION.map(|(_, value)| value);
        assert_eq!(production[0], "auth.basilica.ai");
        assert_eq!(production[3], "https://auth.basilica.ai/");
        assert_eq!(build_with(&[]).unwrap(), production);
        // What a workflow passes when its variables are not defined
        let blank = [
            ("BASILICA_AUTH0_DOMAIN", ""),
            ("BASILICA_AUTH0_CLIENT_ID", ""),
            ("BASILICA_AUTH0_AUDIENCE", " "),
            ("BASILICA_AUTH0_ISSUER", ""),
        ];
        assert_eq!(build_with(&blank).unwrap(), production);
    }

    #[test]
    fn another_tenant_needs_all_four_values() {
        let other = [
            ("TPLR_AUTH0_DOMAIN", "login.example"),
            ("BASILICA_AUTH0_DOMAIN", "ignored.example"),
            ("BASILICA_AUTH0_CLIENT_ID", "client"),
            ("BASILICA_AUTH0_AUDIENCE", "https://api.example/"),
            ("BASILICA_AUTH0_ISSUER", "https://login.example/"),
        ];
        assert_eq!(
            build_with(&other).unwrap(),
            [
                "login.example",
                "client",
                "https://api.example/",
                "https://login.example/"
            ]
        );
        let error = build_with(&other[..4]).unwrap_err();
        assert!(error.contains("TPLR_AUTH0_ISSUER not set"), "{error}");
    }
}
