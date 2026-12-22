/// The `telemetry` feature sends usage data to the upstream Goose project. An
/// upstream merge can put it back into a default feature list without a conflict.
#[test]
fn telemetry_is_not_in_a_feature_list() {
    let manifests = [
        ("goose", include_str!("../../goose/Cargo.toml")),
        ("goose-cli", include_str!("../Cargo.toml")),
    ];

    for (name, manifest) in manifests {
        let enabled = manifest
            .lines()
            .any(|line| line.trim().trim_end_matches(',') == "\"telemetry\"");
        assert!(!enabled, "{name}: a feature list enables telemetry");
    }
}
