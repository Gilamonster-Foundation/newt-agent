use super::*;
use crate::backend_probe::footprint::{read_footprints, FootprintReport, FootprintView, LoadPlan};

const REPORT: &[u8] = include_bytes!("footprint.json");

fn plan(residents: &[(&str, f64)], target: f64, slots: usize) -> LoadPlan {
    let mut fixture: serde_json::Value = serde_json::from_slice(REPORT).unwrap();
    let budget = 100.0;
    let used: f64 = residents.iter().map(|(_, size)| size).sum();
    let loaded: Vec<_> = residents.iter().map(|(id, _)| *id).collect();
    let rows: Vec<_> = residents
        .iter()
        .copied()
        .chain([("chosen", target)])
        .map(|(id, size)| {
            let mut row = fixture["models"][0].clone();
            row["id"] = id.into();
            row["status"] = (if id == "chosen" { "unloaded" } else { "loaded" }).into();
            row["resident_gib"] = size.into();
            row["fits_now"] =
                (id != "chosen" || (loaded.len() < slots && size <= budget - used)).into();
            row["fits_alone"] = (size <= budget).into();
            row
        })
        .collect();
    fixture["models"] = rows.into();
    fixture["loaded"] = loaded.into();
    fixture["models_max"] = slots.into();
    fixture["budget_gib"] = budget.into();
    fixture["mem_available_gib"] = (budget - used + 8.0).into();
    serde_json::from_value::<FootprintReport>(fixture)
        .unwrap()
        .plan("chosen")
}

#[test]
fn footprint_plan_fits_at_budget() {
    assert_eq!(plan(&[("warm", 40.0)], 60.0, 2), LoadPlan::Fits);
}

#[test]
fn footprint_plan_evict_one_for_slot_with_most_headroom() {
    assert_eq!(
        plan(&[("small", 10.0), ("big", 30.0)], 20.0, 2),
        LoadPlan::Evict(vec!["big".into()])
    );
}

#[test]
fn footprint_plan_evict_two_for_memory() {
    assert_eq!(
        plan(&[("a", 30.0), ("b", 35.0), ("small", 5.0)], 70.0, 3),
        LoadPlan::Evict(vec!["b".into(), "a".into()])
    );
}

#[test]
fn footprint_plan_alone_only_names_every_eviction() {
    assert_eq!(
        plan(&[("a", 30.0), ("b", 35.0)], 95.0, 2),
        LoadPlan::AloneOnly(vec!["b".into(), "a".into()])
    );
}

#[test]
fn footprint_plan_refuses_too_big_even_on_empty_router() {
    assert_eq!(plan(&[], 101.0, 2), LoadPlan::TooBig);
}

#[test]
fn footprint_provider_survives_backend_drop_in_round_trip() {
    let command = "ssh gpu-host llm-mem --json";
    let backend: BackendConfig = toml::from_str(&format!("footprint = {command:?}")).unwrap();
    assert_eq!(serde_json::to_value(backend).unwrap()["footprint"], command);
}

#[test]
fn footprint_provider_is_bound_to_the_declared_destination() {
    for (url, retained) in [("http://gpu-host", true), ("http://other-host", false)] {
        let mut cfg = crate::Config {
            backends: vec![BackendConfig {
                name: "router".into(),
                endpoint: "http://gpu-host".into(),
                footprint: Some("fixture-provider".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        crate::config::BackendOverride {
            name: Some("router".into()),
            endpoint: Some(url.into()),
            ..Default::default()
        }
        .apply(&mut cfg);
        assert_eq!(cfg.backends[0].endpoint, url);
        assert_eq!(cfg.backends[0].footprint.is_some(), retained);
    }
}

#[test]
fn footprint_plan_refuses_inconsistent_residency_and_respects_provider_veto() {
    let mut report: FootprintReport = serde_json::from_slice(REPORT).unwrap();
    report.loaded.push("missing".into());
    assert_eq!(report.plan("chosen"), LoadPlan::Unavailable);
    report.loaded.pop();
    report.models[0].fits_alone = false;
    assert_eq!(report.plan("chosen"), LoadPlan::TooBig);
}

#[tokio::test]
async fn footprint_drop_in_cannot_grant_its_command_execution() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data":[]})))
        .expect(2)
        .mount(&server)
        .await;
    for (command, reason) in [
        ("fixture-provider --json", "exec grant"),
        ("first && second", "single provider command"),
    ] {
        let view = crate::backend_probe::footprint::probe(
            &reqwest::Client::new(),
            &server.uri(),
            None,
            BackendKind::Openai,
            Some(command),
            std::path::Path::new("."),
            &crate::Caveats {
                exec: crate::Scope::none(),
                ..crate::Caveats::top()
            },
        )
        .await
        .unwrap();
        let FootprintView::Rough {
            warning: Some(warning),
            ..
        } = view
        else {
            panic!("expected refusal")
        };
        assert!(warning.contains(reason), "{warning}");
    }
}

#[tokio::test]
async fn footprint_report_keeps_provider_fields_and_exact_json() {
    let server = MockServer::start().await;
    let view = read_footprints(
        &reqwest::Client::new(),
        &server.uri(),
        None,
        BackendKind::Openai,
        Some(Ok(REPORT.to_vec())),
    )
    .await
    .unwrap();
    let FootprintView::Provider { report, json } = view else {
        panic!("expected provider report")
    };
    assert_eq!(json, REPORT);
    assert_eq!(report.models_max, 2);
    assert_eq!(report.models[0].kv_gib, 1.5);
    assert_eq!(report.models[0].ctx, 65536);
    assert_eq!(report.groups[0].headroom_gib, 10.8);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn footprint_missing_failed_and_invalid_provider_use_router_evidence() {
    use wiremock::matchers::header;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .and(header("authorization", "Bearer fixture"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"data":[
                {"id":"warm","status":{"value":"loaded"}, "meta":{"size":2147483648u64}},
                {"id":"cold","state":"unloaded","size":1073741824u64},
                {"id":"unknown","state":"unloaded","meta":{"size":4294967296u64}}
            ]})),
        )
        .expect(3)
        .mount(&server)
        .await;
    for provider in [
        None,
        Some(Err(anyhow::anyhow!("execution denied"))),
        Some(Ok(b"{}".to_vec())),
    ] {
        let failed = provider.is_some();
        let view = read_footprints(
            &reqwest::Client::new(),
            &server.uri(),
            Some("fixture"),
            BackendKind::Openai,
            provider,
        )
        .await
        .unwrap();
        let FootprintView::Rough { models, warning } = view else {
            panic!("expected rough view")
        };
        assert_eq!(warning.is_some(), failed);
        assert_eq!(models[0].state, "loaded");
        assert_eq!(models[0].rough_gib(), Some(2.0));
        assert_eq!(models[1].rough_gib(), Some(1.0));
        assert_eq!(models[2].rough_gib(), None);
    }
}
