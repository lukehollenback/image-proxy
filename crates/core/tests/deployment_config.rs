//! The committed `wrangler.toml` carries no deployment-specific values (spec §2.3, D12).

use std::path::Path;

// AC-C3: keep_vars and workers_dev are set, and there are no vars or routes.
#[test]
fn committed_wrangler_config_has_no_deployment_values_ac_c3() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wrangler.toml");
    let text = std::fs::read_to_string(&path).expect("wrangler.toml is at the repository root");
    let config: toml::Table = text.parse().expect("wrangler.toml is valid TOML");

    assert_eq!(config.get("keep_vars").and_then(toml::Value::as_bool), Some(true));
    assert_eq!(config.get("workers_dev").and_then(toml::Value::as_bool), Some(false));
    for key in ["vars", "route", "routes"] {
        assert!(!config.contains_key(key), "wrangler.toml must not set `{key}`");
    }
}
