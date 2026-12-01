use super::*;

fn config(endpoint: &str) -> String {
    format!(
        r#"
[profiles.small]
endpoint = "{endpoint}"
model = "example/base-model"

[profiles.mac]
endpoint = "{endpoint}"
model = "macos-v1"

[roles]
worker = "small"
macos = "mac"
planner = "small"
"#
    )
}

#[test]
fn resolves_only_advertised_roles_and_keeps_adapter_selection_per_role() {
    let catalog = Catalog::parse(&config("https://example.invalid/proxy/v1/")).unwrap();
    assert_eq!(
        catalog.roles().collect::<Vec<_>>(),
        ["macos", "planner", "worker"]
    );
    assert!(catalog.resolve("small").is_none());
    let mac = catalog.resolve("macos").unwrap();
    let base = catalog.resolve("worker").unwrap();
    assert_eq!(
        mac.endpoint.as_str(),
        "https://example.invalid/proxy/v1/chat/completions"
    );
    assert_eq!(mac.endpoint, base.endpoint);
    assert_eq!(mac.model, "macos-v1");
    assert_eq!(base.model, "example/base-model");
}

#[test]
fn also_appends_to_an_api_base_without_a_trailing_slash() {
    let catalog = Catalog::parse(&config("http://localhost/v1")).unwrap();
    assert_eq!(
        catalog.resolve("planner").unwrap().endpoint.as_str(),
        "http://localhost/v1/chat/completions"
    );
}

#[test]
fn rejects_invalid_catalogs_at_startup() {
    let good = config("https://example.invalid/v1");
    for bad in [
        good.replace("worker = \"small\"", "worker = \"missing\""),
        good.replace("worker = \"small\"", "worker = \"\""),
        good.replace("model = \"macos-v1\"", "model = \" \""),
        good.replace("worker =", "\"\" ="),
        good.replace("profiles.mac", "profiles.\"\""),
        good.replace("model = \"macos-v1\"", "model_name = \"macos-v1\""),
        good.replace("[roles]", "[role]"),
        "[profiles]\n[roles]".into(),
    ] {
        assert!(Catalog::parse(&bad).is_err());
    }
}

#[test]
fn rejects_unsafe_or_ambiguous_urls_without_echoing_them() {
    for endpoint in [
        "relative/v1",
        "ftp://example.invalid/v1",
        "http:example.invalid/v1",
        "https://name:private-value@example.invalid/v1",
        "https://example.invalid/v1?token=private-value",
        "https://example.invalid/v1#private-value",
    ] {
        let error = Catalog::parse(&config(endpoint))
            .err()
            .expect("invalid endpoint");
        assert!(!error.to_string().contains("private-value"));
    }
}

#[test]
fn plans_aliases_and_adapter_profiles_on_a_shared_worker_once() {
    let input = format!("budget_mib = 18\n{}", config("http://localhost/v1"))
        .replace(
            "model = \"example/base-model\"",
            "model = \"example/base-model\"\nworker_peak_mib = 18",
        )
        .replace(
            "[profiles.mac]\nendpoint = \"http://localhost/v1\"",
            "[profiles.mac]\nendpoint = \"http://localhost:80/v1/\"",
        );
    let catalog = Catalog::parse(&input).unwrap();
    let plan = catalog
        .plan(&[
            "worker".into(),
            "macos".into(),
            "planner".into(),
            "worker".into(),
        ])
        .unwrap();
    assert_eq!(plan.required_mib, 18);
    assert_eq!(plan.budget_mib, 18);
    assert!(plan.fits);
}

#[test]
fn counts_distinct_workers_and_reports_shortfall() {
    let input = format!("budget_mib = 35\n{}", config("http://localhost/v1"))
        .replace(
            "[profiles.mac]\nendpoint = \"http://localhost/v1\"",
            "[profiles.mac]\nworker_peak_mib = 17\nendpoint = \"http://localhost:10001/v1\"",
        )
        .replace("[profiles.small]", "[profiles.small]\nworker_peak_mib = 20");
    let catalog = Catalog::parse(&input).unwrap();
    let plan = catalog.plan(&["worker".into(), "macos".into()]).unwrap();
    assert_eq!(plan.required_mib, 37);
    assert_eq!(plan.shortfall_mib, 2);
    assert!(!plan.fits);
}

#[test]
fn preview_requires_a_budget_qualified_workers_and_resolvable_roles() {
    let input = config("http://localhost/v1");
    assert!(Catalog::parse(&input)
        .unwrap()
        .plan(&["worker".into()])
        .is_err());
    let catalog = Catalog::parse(&format!("budget_mib = 42\n{input}")).unwrap();
    assert!(catalog.plan(&[]).is_err());
    assert!(catalog.plan(&["unlisted".into()]).is_err());
    assert!(catalog.plan(&["worker".into()]).is_err());
}

#[test]
fn rejects_conflicting_or_zero_measurements() {
    let input = config("https://example.invalid/v1")
        .replace("[profiles.small]", "[profiles.small]\nworker_peak_mib = 8")
        .replace("[profiles.mac]", "[profiles.mac]\nworker_peak_mib = 19");
    assert!(Catalog::parse(&input).is_err());
    assert!(Catalog::parse(&input.replace("= 19", "= 0")).is_err());
    assert!(Catalog::parse(&format!(
        "budget_mib = 0\n{}",
        config("http://localhost/v1")
    ))
    .is_err());
}

#[test]
fn a_sum_too_large_to_represent_cannot_report_a_fit() {
    let mut input = "budget_mib = 99\n[roles]\na = 'a'\nb = 'b'\nc = 'c'\n".to_owned();
    for name in ["a", "b", "c"] {
        input.push_str(&format!("[profiles.{name}]\nmodel = 'model'\nendpoint = 'http://localhost/{name}/v1'\nworker_peak_mib = 9223372036854775807\n"));
    }
    let catalog = Catalog::parse(&input).unwrap();
    assert!(catalog.plan(&["a".into(), "b".into(), "c".into()]).is_err());
}

#[test]
fn any_number_of_distinct_workers_can_fit_the_same_budget() {
    let mut input = String::from("budget_mib = 96\n");
    let mut roles = Vec::new();
    let profiles = [("large", 36), ("medium", 28), ("small", 20), ("tiny", 8)];
    for (name, peak) in profiles {
        input.push_str(&format!(
            "[profiles.{name}]\nendpoint = 'https://example.invalid/{name}/v1'\nmodel = '{name}'\nworker_peak_mib = {peak}\n"
        ));
    }
    input.push_str("[roles]\n");
    for (name, _) in profiles {
        input.push_str(&format!("{name} = '{name}'\n"));
    }
    let catalog = Catalog::parse(&input).unwrap();
    for ((name, _), expected) in profiles.into_iter().zip([36, 64, 84, 92]) {
        roles.push(name.to_owned());
        let plan = catalog.plan(&roles).unwrap();
        assert_eq!(plan.required_mib, expected);
        assert!(plan.fits);
    }
}
