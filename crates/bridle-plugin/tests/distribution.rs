use bridle_plugin::resolve_surfaces;

#[test]
fn omitted_preference_survives_manifest_round_trip() {
    for section in ["app", "project"] {
        let manifest: bridle_plugin::ProjectManifest =
            toml::from_str(&format!("[{section}]\nname='songs'\n")).unwrap();
        assert!(
            !toml::to_string(&manifest)
                .unwrap()
                .contains("default_surface")
        );
        assert_eq!(manifest.default_surface(), "cli");
    }
}

#[test]
fn standard_bundle_needs_no_project_or_provider() {
    assert_eq!(
        resolve_surfaces(None, None, None, &[], false).unwrap(),
        ["tui-chat"]
    );
    assert_eq!(
        resolve_surfaces(None, None, None, &[], true).unwrap(),
        ["tui-chat", "web"]
    );
}
#[test]
fn each_override_replaces_the_entire_lower_priority_selection() {
    let project = Some("cli");
    let personal = Some("tui-chat");
    assert_eq!(
        resolve_surfaces(None, None, project, &[], true).unwrap(),
        ["cli"]
    );
    assert_eq!(
        resolve_surfaces(None, personal, project, &[], true).unwrap(),
        ["tui-chat"]
    );
    assert_eq!(
        resolve_surfaces(Some("web"), personal, project, &[], false).unwrap(),
        ["web"]
    );
    assert!(
        resolve_surfaces(Some("unknown"), personal, project, &[], true)
            .unwrap_err()
            .contains("unknown")
    );
}

#[test]
fn existing_project_names_resolve_without_rewriting_the_manifest() {
    for (name, id) in [
        ("tui", "tui-chat"),
        ("gui", "web"),
        ("cli", "cli"),
        ("web", "web"),
    ] {
        let manifest: bridle_plugin::ProjectManifest =
            toml::from_str(&format!("[project]\nname='old'\ndefault_surface='{name}'")).unwrap();
        assert_eq!(
            resolve_surfaces(None, None, Some(manifest.default_surface()), &[], true).unwrap(),
            [id]
        );
        assert_eq!(manifest.default_surface(), name);
    }
}
#[test]
fn host_policy_blocks_explicit_requests_and_skips_disabled_defaults() {
    let disabled = ["tui".into()];
    assert!(
        resolve_surfaces(Some("tui-chat"), None, None, &disabled, true)
            .unwrap_err()
            .contains("disabled")
    );
    assert_eq!(
        resolve_surfaces(None, Some("tui"), Some("cli"), &disabled, true).unwrap(),
        ["cli"]
    );
    assert_eq!(
        resolve_surfaces(None, None, Some("tui"), &disabled, true).unwrap(),
        ["web"]
    );
    assert_eq!(
        resolve_surfaces(None, None, None, &disabled, false).unwrap(),
        ["cli"]
    );
    assert_eq!(
        resolve_surfaces(None, None, None, &["web".into()], true).unwrap(),
        ["tui-chat"]
    );
    assert!(
        resolve_surfaces(
            None,
            None,
            None,
            &["web".into(), "tui-chat".into(), "cli".into()],
            true
        )
        .is_err()
    );
}
#[test]
fn distribution_checks_host_compatibility_roles_and_exact_local_pins() {
    use bridle_plugin::distribution::{ClientRole, STANDARD};
    assert_eq!(STANDARD.version, env!("CARGO_PKG_VERSION"));
    STANDARD.validate().unwrap();
    let mut invalid = STANDARD;
    invalid.version = "latest";
    assert!(invalid.validate().is_err());
    let mut bundle = STANDARD;
    bundle.surface_api += 1;
    assert!(bundle.validate().is_err());
    let mut bundle = STANDARD;
    bundle.clients[0].version = "latest";
    assert!(bundle.validate().is_err());
    let mut bundle = STANDARD;
    bundle.clients[0].role = ClientRole::Snapshot;
    assert!(bundle.validate().is_err());
    let mut bundle = STANDARD;
    bundle.clients[1] = bundle.clients[0];
    assert!(bundle.validate().is_err());
    let mut bundle = STANDARD;
    bundle.clients[0].id = "uninstalled";
    assert!(bundle.validate().is_err());
}
