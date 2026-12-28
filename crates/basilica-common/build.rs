//! Build script for basilica-common
//!
//! Generates the compile-time Auth0 constants: production, unless the build
//! environment or a `.env` file (current directory or a parent) names another
//! tenant. See `src/auth_build.rs`.

use std::env;
use std::fs;
use std::path::Path;

#[path = "src/auth_build.rs"]
mod auth_build;

fn main() {
    // Tell Cargo to rerun this build script if these environment variables
    // change, under either name (`TPLR_*` wins over `BASILICA_*`).
    for (name, _) in auth_build::PRODUCTION {
        println!("cargo:rerun-if-env-changed=TPLR_{name}");
        println!("cargo:rerun-if-env-changed=BASILICA_{name}");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/auth_build.rs");

    // Try to load .env file (searches current dir and parents).
    // If found, tell Cargo to rebuild when it changes.
    if let Ok(path) = dotenvy::dotenv() {
        println!("cargo:rerun-if-changed={}", path.display());
    }

    let values = match auth_build::resolve(|name| env::var(name).ok()) {
        Ok(values) => values,
        Err(message) => panic!("{message}"),
    };

    let out_dir = env::var_os("OUT_DIR").unwrap();
    let dest_path = Path::new(&out_dir).join("build_constants.rs");

    let mut content = String::from("// Generated compile-time constants\n\n");
    for (name, value) in values {
        content.push_str(&format!("pub const {name}: &str = {value:?};\n"));
    }

    fs::write(&dest_path, content).unwrap();
}
