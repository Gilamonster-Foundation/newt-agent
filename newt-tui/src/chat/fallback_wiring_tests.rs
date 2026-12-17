use super::*;
use newt_core::{config::BackendOverride, OperatorPreferencePin, ResolvedConfig};
use std::time::{Duration, UNIX_EPOCH};

fn config(request: Option<BackendOverride>) -> ResolvedConfig {
    config_with_standby(request, "endpoint = 'http://standby.invalid'")
}

fn config_with_standby(request: Option<BackendOverride>, standby: &str) -> ResolvedConfig {
    let cfg = toml::from_str(&format!(
        r#"
        [[backends]]
        name = "primary"
        endpoint = "http://primary.invalid"
        model = "one"
        fallback_policy = "fallback"
        fallback = ["standby", "reserve"]
        [[backends]]
        name = "standby"
        {standby}
        [[backends]]
        name = "reserve"
        endpoint = "http://reserve.invalid"
        model = "three"
    "#
    ))
    .unwrap();
    ResolvedConfig::assemble_for_test(cfg, &[], request).unwrap()
}

fn unavailable() -> anyhow::Error {
    newt_core::agentic::DispatchError::http_status(
        "inference endpoint 503: primary unavailable".into(),
    )
    .into()
}

#[test]
fn fallback_checks_explicit_and_live_pins_before_candidate_contact() {
    for pin in [
        "provider",
        "model",
        "preference backend",
        "preference model",
        "read error",
        "request",
        "smart",
        "file",
    ] {
        let cfg = config((pin == "request").then(|| BackendOverride {
            name: Some("primary".into()),
            model: Some("one".into()),
            ..Default::default()
        }));
        let primary = cfg.backends().next().unwrap();
        let current = configured_backend_choice(primary, None).unwrap();
        let mut turn = TurnFallback::new(Some(primary), &current.name, pin == "smart", || {
            route_pinned(
                (pin == "provider").then_some("primary"),
                (pin == "model").then_some("one"),
                || {
                    anyhow::ensure!(pin != "read error", "pin store unavailable");
                    Ok(Some(OperatorPreferencePin {
                        backend: (pin == "preference backend").then(|| "primary".into()),
                        model: (pin == "preference model").then(|| "one".into()),
                        ..Default::default()
                    }))
                },
            )
        });
        let error = turn
            .select(
                unavailable(),
                &current,
                || pin == "file",
                &[],
                |_| panic!("contacted a candidate with {pin} pin"),
                |_| panic!("printed a switch with {pin} pin"),
            )
            .unwrap_err();
        assert!(error.to_string().contains("pinned"), "{pin}: {error}");
        assert!(error.root_cause().to_string().contains("503"));
    }
}

#[test]
fn fallback_skips_a_candidate_and_only_announces_the_selected_route() {
    for bad in ["embedded", "no available model", "invalid configuration"] {
        let cfg = if bad == "embedded" {
            config_with_standby(None, "model_path = 'standby.gguf'")
        } else {
            config(None)
        };
        let primary = cfg.backends().next().unwrap();
        let current = configured_backend_choice(primary, None).unwrap();
        let mut notices = Vec::new();
        let mut contacted = Vec::new();
        let mut turn = TurnFallback::new(Some(primary), &current.name, false, || false);
        let next = turn
            .select(
                unavailable(),
                &current,
                || false,
                &[],
                |name| {
                    contacted.push(name.to_owned());
                    if name == "standby" && bad == "invalid configuration" {
                        anyhow::bail!("{bad}\nbackend");
                    }
                    fallback_choice(&cfg, name, |_| Ok(Vec::new()))
                },
                |line| notices.push(line),
            )
            .unwrap();
        assert_eq!(contacted, ["standby", "reserve"]);
        assert_eq!(next.name, "reserve");
        assert_eq!(notices.len(), 2);
        assert!(
            notices[0].contains("skipping")
                && notices[0].contains("standby")
                && notices[0].contains(bad),
            "{notices:?}"
        );
        assert!(!notices[0].contains(['→', '\n', '\r']));
        assert_eq!(
            notices[1],
            "primary → reserve: HTTP 503 after retries (model one → three)"
        );
    }
}

#[test]
fn fallback_exhaustion_preserves_the_original_error_and_lists_skips() {
    let cfg = config(None);
    let primary = cfg.backends().next().unwrap();
    let current = configured_backend_choice(primary, None).unwrap();
    let mut notices = Vec::new();
    let mut turn = TurnFallback::new(Some(primary), &current.name, false, || false);
    let error = turn
        .select(
            unavailable(),
            &current,
            || false,
            &[],
            |name| anyhow::bail!("invalid configuration for {name}"),
            |line| notices.push(line),
        )
        .unwrap_err();
    assert_eq!(error.root_cause().to_string(), unavailable().to_string());
    assert!(error
        .downcast_ref::<newt_core::agentic::DispatchError>()
        .is_some());
    for text in ["503", "standby", "reserve"] {
        assert!(error.to_string().contains(text), "{error}");
    }
    assert_eq!(notices.len(), 2);
    assert!(notices
        .iter()
        .all(|line| line.contains("skipping") && !line.contains('→')));
}

#[test]
fn fallback_dispatches_across_two_backends_and_releases_the_lease_at_reset() {
    let cfg = config(None);
    let primary = cfg.backends().next().unwrap();
    let selected = || configured_backend_choice(primary, None);
    let mut current = selected().unwrap();
    let mut turn = TurnFallback::new(Some(primary), &current.name, false, || {
        route_pinned(None, None, || Ok(None))
    });
    let mut notices = Vec::new();
    let mut lease = None;
    let reset = UNIX_EPOCH + Duration::from_secs(30);
    // The core header tests ground this injected 429 deadline.
    turn.chain.reset_at = Some(reset);
    let mut dispatched = Vec::new();
    loop {
        dispatched.push(current.name.clone());
        let error = match current.name.as_str() {
            "primary" => anyhow::anyhow!("inference endpoint 429: rate limit"),
            "standby" => anyhow::anyhow!("inference endpoint 503: still down"),
            "reserve" => break,
            _ => unreachable!(),
        };
        let next = turn
            .select(
                error,
                &current,
                || false,
                &[],
                |name| {
                    fallback_choice(&cfg, name, |b| {
                        b.active_model.get_or_insert_with(|| "two".into());
                        Ok(Vec::new())
                    })
                },
                |line| notices.push(line),
            )
            .unwrap();
        FallbackSession::switch(&mut lease, "chat", &mut current, next, turn.chain.reset_at);
    }
    assert_eq!(dispatched, ["primary", "standby", "reserve"]);
    assert_eq!(
        notices,
        [
            "primary → standby: HTTP 429 after retries (model one → two)",
            "standby → reserve: HTTP 503 after retries (model two → three)"
        ]
    );
    let mut parked = std::collections::HashMap::new();
    assert!(FallbackSession::enter_conversation(
        &mut lease,
        &mut parked,
        "other",
        &current
    ));
    assert!(lease.is_none());
    current = selected().unwrap();
    assert!(!FallbackSession::enter_conversation(
        &mut lease,
        &mut parked,
        "chat",
        &current
    ));
    assert!(parked.is_empty());
    for (now, expected) in [
        (reset - Duration::from_secs(1), "reserve"),
        (reset, "primary"),
    ] {
        current = selected().unwrap();
        lease = lease
            .take()
            .unwrap()
            .resume(&mut current, selected(), &cfg, now, false, |line| {
                notices.push(line);
            })
            .unwrap();
        assert_eq!(current.name, expected);
    }
    assert!(lease.is_none());
    assert_eq!(notices.len(), 3);
    assert_eq!(
        notices[2],
        "reserve → primary: returning to the primary (model three → one)"
    );
}

#[test]
fn fallback_rechecks_the_route_pin_between_candidate_probes() {
    let cfg = config(None);
    let primary = cfg.backends().next().unwrap();
    let current = configured_backend_choice(primary, None).unwrap();
    let mut turn = TurnFallback::new(Some(primary), &current.name, false, || false);
    let file_pinned = std::cell::Cell::new(false);
    let mut notices = Vec::new();
    let error = turn
        .select(
            unavailable(),
            &current,
            || file_pinned.get(),
            &[],
            |name| {
                assert_eq!(name, "standby");
                file_pinned.set(true);
                anyhow::bail!("no available model")
            },
            |line| notices.push(line),
        )
        .unwrap_err();
    assert!(error.to_string().contains("pinned"));
    assert_eq!(notices, ["skipping fallback `standby`: no available model"]);
}
