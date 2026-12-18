use super::*;
use std::io::Write;

// Backend declarations, capability fields, receipt serialization, and authentication.

/// Step 24.10 (#559): summarizer knobs live in `summarizer.toml` now.
/// Defaults (absent file) reuse the session backend; timeout 60 / retries 1.
#[test]
fn backend_kind_embedded_parses_and_labels() {
    // #639: the config accepts `kind = "embedded"` so the summarizer (and a
    // backend) can select the in-process backend.
    #[derive(serde::Deserialize)]
    struct K {
        kind: BackendKind,
    }
    let k: K = toml::from_str("kind = \"embedded\"").unwrap();
    assert_eq!(k.kind, BackendKind::Embedded);
    assert_eq!(k.kind.label(), "embedded");
}

#[test]
fn backend_api_axis_defaults_and_parses() {
    // Absent → unset (probe-at-connect for openai backends).
    let def: BackendConfig =
        toml::from_str("endpoint=\"http://h:1\"\nmodel=\"m\"\nkind=\"openai\"\n").unwrap();
    assert_eq!(def.api, None);
    // Explicit responses opt-in.
    let resp: BackendConfig = toml::from_str(
        "endpoint=\"http://h:1\"\nmodel=\"gpt-5-codex\"\nkind=\"openai\"\napi=\"responses\"\n",
    )
    .unwrap();
    assert_eq!(resp.api, Some(OpenAiApi::Responses));
    // `chat` is an accepted alias for chat_completions.
    let alias: BackendConfig =
        toml::from_str("endpoint=\"http://h:1\"\nmodel=\"m\"\napi=\"chat\"\n").unwrap();
    assert_eq!(alias.api, Some(OpenAiApi::ChatCompletions));
}

#[test]
fn backend_slots_default_to_one_and_require_a_positive_value() {
    let defaulted: BackendConfig =
        toml::from_str("endpoint=\"http://h:1\"\nmodel=\"m\"\n").unwrap();
    assert_eq!(defaulted.slots.get(), 1);
    assert!(
        !toml::to_string(&defaulted).unwrap().contains("slots"),
        "the default should not bloat existing generated drop-ins"
    );

    let parallel: BackendConfig =
        toml::from_str("endpoint=\"http://h:1\"\nmodel=\"m\"\nslots=3\n").unwrap();
    assert_eq!(parallel.slots.get(), 3);
    assert!(toml::to_string(&parallel).unwrap().contains("slots = 3"));

    assert!(
        toml::from_str::<BackendConfig>("endpoint=\"http://h:1\"\nmodel=\"m\"\nslots=0\n").is_err()
    );
}

#[test]
fn serving_axis_fields_round_trip_and_stay_minimal() {
    // #1129 (epic #1126): the serving axis + host/coexist/ram_gib/card/
    // capability/provenance are all OPTIONAL — a legacy file with none of
    // them parses (None everywhere), and a full file round-trips.
    let legacy: BackendConfig = toml::from_str("endpoint=\"http://h:1\"\nmodel=\"m\"\n").unwrap();
    assert_eq!(legacy.serving, None);
    assert_eq!(legacy.host, None);
    assert_eq!(legacy.coexist, None);
    assert_eq!(legacy.managed, None);

    let full: BackendConfig = toml::from_str(
        "endpoint=\"http://dgx:8000\"\nkind=\"openai\"\nserving=\"multiplexer\"\n\
             managed=\"shared\"\n\
             host=\"dgx1\"\ncoexist=true\nram_gib=480.0\ncard=\"ornith-1.0-35b\"\n\
             [capability]\nthinking_default=true\n\
             [provenance]\nsource=\"newt setup v0.7.3\"\nderived_serving=true\n",
    )
    .unwrap();
    assert_eq!(full.serving, Some(Serving::Multiplexer));
    assert_eq!(full.managed, Some(ManagedMode::Shared));
    assert_eq!(full.host.as_deref(), Some("dgx1"));
    assert_eq!(full.coexist, Some(true));
    assert_eq!(full.ram_gib, Some(480.0));
    assert_eq!(full.card.as_deref(), Some("ornith-1.0-35b"));
    assert_eq!(
        full.capability.as_ref().and_then(|c| c.thinking_default),
        Some(true)
    );
    assert_eq!(
        full.provenance.as_ref().and_then(|p| p.derived_serving),
        Some(true)
    );

    // Serialization stays minimal: unset optional fields are skipped, so a
    // generated backends/<name>.toml doesn't bloat with nulls.
    let out = toml::to_string(&legacy).unwrap();
    assert!(!out.contains("serving"), "unset fields are skipped: {out}");
    assert!(!out.contains("managed"), "unset managed is skipped: {out}");
    assert!(!out.contains("provenance"));
}

#[test]
fn backend_reasoning_replay_scope_is_explicit_and_defaults_never() {
    let default_backend: BackendConfig =
        toml::from_str("endpoint=\"http://h:1\"\nmodel=\"m\"\n").unwrap();
    assert_eq!(
        default_backend.reasoning_replay_scope(),
        crate::model_card::ReasoningReplayScope::Never
    );

    let replay_backend: BackendConfig = toml::from_str(
        "endpoint=\"http://h:1\"\nmodel=\"m\"\n\
             [capability]\nreasoning_replay_scope=\"current_user_turn\"\n",
    )
    .unwrap();
    assert_eq!(
        replay_backend.reasoning_replay_scope(),
        crate::model_card::ReasoningReplayScope::CurrentUserTurn
    );
}

#[test]
fn backend_chat_completions_generation_policy_is_explicit_capability_data() {
    let backend: BackendConfig = toml::from_str(
        "endpoint=\"http://h:1\"\nmodel=\"m\"\nkind=\"openai\"\n\
             [capability.chat_completions]\ncognition=true\n\
             chat_template_kwargs=true\nparallel_tool_calls=false\n\
             bounded_reasoning_continuation=true\n",
    )
    .expect("chat-completions policy is valid capability data");

    let capability = serde_json::to_value(backend.capability.expect("capability present"))
        .expect("capability serializes");
    assert_eq!(capability["chat_completions"]["cognition"], true);
    assert_eq!(capability["chat_completions"]["chat_template_kwargs"], true);
    assert_eq!(capability["chat_completions"]["parallel_tool_calls"], false);
    assert_eq!(
        capability["chat_completions"]["bounded_reasoning_continuation"],
        true
    );
}

#[test]
fn derive_serving_rules() {
    // Ollama is ALWAYS a multiplexer, even with one model pulled today.
    assert_eq!(derive_serving(BackendKind::Ollama, 1), Serving::Multiplexer);
    assert_eq!(derive_serving(BackendKind::Ollama, 7), Serving::Multiplexer);
    // A vLLM instance declares exactly one model on /v1/models.
    assert_eq!(derive_serving(BackendKind::Openai, 1), Serving::Instance);
    // An OpenAI-compatible gateway fronting a fleet lists many.
    assert_eq!(derive_serving(BackendKind::Openai, 3), Serving::Multiplexer);
    // The in-process engine runs one GGUF.
    assert_eq!(derive_serving(BackendKind::Embedded, 1), Serving::Instance);
}

#[test]
fn backend_model_is_optional_and_read_via_effective_model() {
    // #1128 (epic #1126): a model-less backend file PARSES — "the server
    // dictates"; Phase B's adopt() fills it at session start. Previously
    // `model` was required, so such a drop-in failed to parse and was
    // silently skipped.
    let serverless: BackendConfig =
        toml::from_str("endpoint=\"http://h:8000\"\nkind=\"openai\"\n").unwrap();
    assert_eq!(serverless.model, None);
    assert_eq!(serverless.effective_model(), None);

    // A declared model reads through effective_model unchanged.
    let pinned: BackendConfig =
        toml::from_str("endpoint=\"http://h:1\"\nmodel=\"qwen3:32b\"\n").unwrap();
    assert_eq!(pinned.effective_model(), Some("qwen3:32b"));

    // An EMPTY model string counts as unset — it must never be sent as a
    // model name in a request.
    let empty: BackendConfig = toml::from_str("endpoint=\"http://h:1\"\nmodel=\"\"\n").unwrap();
    assert_eq!(empty.effective_model(), None);
}

/// #3370: the one rule for "an HTTP driver can talk to this backend". Chat,
/// `newt headless` (so every shepherd member) and the seat picker all ask it.
#[test]
fn a_member_runs_only_an_http_backend() {
    let at = |endpoint: &str, kind| BackendConfig {
        endpoint: endpoint.to_string(),
        kind,
        ..BackendConfig::default()
    };
    for kind in [
        None,
        Some(BackendKind::Ollama),
        Some(BackendKind::Openai),
        Some(BackendKind::Anthropic),
    ] {
        assert!(at("http://h:1", kind).is_http(), "{kind:?}");
        assert!(!at("", kind).is_http(), "{kind:?} with no endpoint");
    }
    assert!(!at("http://h:1", Some(BackendKind::Embedded)).is_http());
}

/// Serde compatibility: a `Config` never serializes receipt state, and
/// an OLD drop-in body carrying `record = "operator_v1"` (plus keys newt
/// does not model) still loads as a `BackendConfig`.
#[test]
fn serde_receipts_never_serialize_and_old_records_still_load() {
    let cfg = Config::default();
    let body = toml::to_string_pretty(&cfg).unwrap();
    assert!(!body.contains("record"), "no record key: {body}");
    assert!(!body.contains("receipt"), "no receipt state: {body}");
    // The public type tolerates the (now file-private) tag key and
    // unknown siblings — forward/backward compatible.
    let b: BackendConfig =
        toml::from_str("endpoint = \"http://h:1\"\nrecord = \"operator_v1\"\nfuture_key = 1\n")
            .unwrap();
    assert_eq!(b.endpoint, "http://h:1");
}

#[test]
fn provider_model_is_optional_for_legacy_configs() {
    let cfg: Config = toml::from_str(
        r#"
[[providers]]
name = "legacy-cloud"
command = "newt-cloud-shim"
env_pass = ["CLOUD_TOKEN"]
tiers = ["COMPLEX"]
"#,
    )
    .unwrap();

    assert_eq!(cfg.providers.len(), 1);
    assert_eq!(cfg.providers[0].model, None);
}

fn openai_backend(api_key_file: Option<String>, api_key_env: Option<String>) -> BackendConfig {
    BackendConfig {
        name: "remote".into(),
        endpoint: "https://example.test".into(),
        model: Some("some-model".into()),
        model_path: None,
        tiers: vec![Tier::Fast],
        kind: Some(BackendKind::Openai),
        api: Default::default(),
        api_key_file,
        api_key_env,
        ..Default::default()
    }
}

#[test]
fn backend_kind_absent_means_probe_at_connect() {
    let toml = r#"
            [[backends]]
            name = "local"
            endpoint = "http://localhost:8000"
            model = "m"
            tiers = ["FAST"]
        "#;
    let cfg: Config = toml::from_str(toml).unwrap();
    assert_eq!(cfg.backends[0].kind, None);
    assert!(cfg.backends[0].needs_kind_probe());
    assert_eq!(cfg.backends[0].kind_label(), "auto");
    assert!(cfg.backends[0].api_key_file.is_none());
    assert!(cfg.backends[0].api_key_env.is_none());
}

#[test]
fn backend_kind_parses_openai_and_aliases() {
    for kind_str in ["openai", "vllm", "openai-compatible"] {
        let toml = format!(
                "[[backends]]\nname=\"x\"\nendpoint=\"http://e\"\nmodel=\"m\"\ntiers=[\"FAST\"]\nkind=\"{kind_str}\"\n"
            );
        let cfg: Config = toml::from_str(&toml).unwrap();
        assert_eq!(
            cfg.backends[0].kind,
            Some(BackendKind::Openai),
            "kind={kind_str}"
        );
    }
}

#[test]
fn backend_kind_label_is_protocol_name() {
    assert_eq!(BackendKind::Ollama.label(), "ollama");
    assert_eq!(BackendKind::Openai.label(), "openai");
}

#[test]
fn backend_config_roundtrips_auth_fields() {
    let cfg = openai_backend(Some("~/.newt/token".into()), Some("MY_TOKEN".into()));
    let toml = toml::to_string(&cfg).unwrap();
    assert!(toml.contains("kind = \"openai\""));
    assert!(toml.contains("api_key_file"));
    assert!(toml.contains("api_key_env"));
    let back: BackendConfig = toml::from_str(&toml).unwrap();
    assert_eq!(back.kind, Some(BackendKind::Openai));
    assert_eq!(back.api_key_file.as_deref(), Some("~/.newt/token"));
    assert_eq!(back.api_key_env.as_deref(), Some("MY_TOKEN"));
}

#[test]
fn resolve_api_key_reads_first_nonempty_line_of_file() {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    // Leading blank line + surrounding whitespace must be skipped/trimmed.
    write!(f, "\n  secret-token-123  \nignored-second-line\n").unwrap();
    let cfg = openai_backend(Some(f.path().to_string_lossy().into_owned()), None);
    assert_eq!(cfg.resolve_api_key().as_deref(), Some("secret-token-123"));
}

#[test]
fn resolve_api_key_env_takes_precedence_over_file() {
    let var = "NEWT_TEST_API_KEY_PRECEDENCE";
    std::env::set_var(var, "  from-env  ");
    let mut f = tempfile::NamedTempFile::new().unwrap();
    writeln!(f, "from-file").unwrap();
    let cfg = openai_backend(
        Some(f.path().to_string_lossy().into_owned()),
        Some(var.into()),
    );
    assert_eq!(cfg.resolve_api_key().as_deref(), Some("from-env"));
    std::env::remove_var(var);
}

#[test]
fn resolve_api_key_none_when_unconfigured() {
    assert_eq!(openai_backend(None, None).resolve_api_key(), None);
}

#[test]
fn resolve_api_key_none_for_missing_file() {
    let cfg = openai_backend(Some("/no/such/newt/token/file".into()), None);
    assert_eq!(cfg.resolve_api_key(), None);
}

#[test]
fn backend_meter_parses_both_requests_and_budget() {
    // #2909 step 1: a `[meter]` block declares a daily request cap AND a
    // spend-budget source. Both halves parse together.
    let b: BackendConfig = toml::from_str(
        "endpoint=\"https://openrouter.ai/api\"\nmodel=\"m\"\n\
             [meter.requests]\ncap=1000\nper=\"day\"\nreset_utc=\"00:00\"\n\
             [meter.budget]\nsource=\"openrouter-key\"\n",
    )
    .unwrap();
    let meter = b.meter.expect("meter declared");
    let req = meter.requests.expect("requests declared");
    assert_eq!(req.cap, 1000);
    assert_eq!(req.per, "day");
    assert_eq!(req.reset_utc.as_deref(), Some("00:00"));
    let budget = meter.budget.expect("budget declared");
    assert_eq!(budget.source, "openrouter-key");
}

#[test]
fn backend_meter_each_half_parses_alone() {
    // A backend may cap requests without a spend source, and vice versa.
    let req_only: BackendConfig = toml::from_str(
        "endpoint=\"http://h:1\"\nmodel=\"m\"\n\
             [meter.requests]\ncap=50\n",
    )
    .unwrap();
    let m = req_only.meter.expect("meter declared");
    assert_eq!(m.requests.as_ref().map(|r| r.cap), Some(50));
    assert_eq!(m.requests.as_ref().map(|r| r.per.as_str()), Some("day"));
    assert_eq!(m.requests.as_ref().and_then(|r| r.reset_utc.as_ref()), None);
    assert!(m.budget.is_none(), "no budget declared");

    let budget_only: BackendConfig = toml::from_str(
        "endpoint=\"http://h:1\"\nmodel=\"m\"\n\
             [meter.budget]\nsource=\"openrouter-key\"\n",
    )
    .unwrap();
    let m = budget_only.meter.expect("meter declared");
    assert!(m.requests.is_none(), "no requests declared");
    assert_eq!(
        m.budget.as_ref().map(|b| b.source.as_str()),
        Some("openrouter-key")
    );
}

#[test]
fn backend_meter_is_none_without_a_block() {
    // Default off: no [meter] block means no meter.
    let b: BackendConfig = toml::from_str("endpoint=\"http://h:1\"\nmodel=\"m\"\n").unwrap();
    assert!(b.meter.is_none());
}

#[test]
fn backend_meter_is_skipped_in_a_minimal_dropin() {
    // A minimal drop-in round-trips WITHOUT a `meter` key — skip_serializing_if
    // keeps an unset meter from bloating generated backends/<name>.toml.
    let legacy: BackendConfig = toml::from_str("endpoint=\"http://h:1\"\nmodel=\"m\"\n").unwrap();
    let out = toml::to_string(&legacy).unwrap();
    assert!(!out.contains("meter"), "unset meter is skipped: {out}");
}

#[test]
fn backend_meter_unknown_budget_source_is_kept_as_data() {
    // An unknown budget source is NOT a parse error: the source name is data,
    // so a config written against a newer newt (with a source an older newt
    // has no adapter for) still loads — the adapter just reports "unknown".
    let b: BackendConfig = toml::from_str(
        "endpoint=\"http://h:1\"\nmodel=\"m\"\n\
             [meter.budget]\nsource=\"some-future-provider-key\"\n",
    )
    .unwrap();
    let budget = b
        .meter
        .expect("meter declared")
        .budget
        .expect("budget declared");
    assert_eq!(budget.source, "some-future-provider-key");
}

#[test]
fn configured_fallback_chain_survives_loading() {
    let backend: BackendConfig =
        toml::from_str("name='primary'\nfallback=['secondary']\nfallback_policy='fallback'")
            .unwrap();
    let record = toml::Value::try_from(backend).unwrap();
    assert_eq!(
        record
            .get("fallback")
            .and_then(toml::Value::as_array)
            .map(Vec::len),
        Some(1)
    );
}

#[test]
fn fallback_validation_names_the_invalid_backend() {
    fn assemble(
        primary: &[&str],
        second: &[&str],
    ) -> std::result::Result<crate::ResolvedConfig, String> {
        let mut config = crate::Config::default();
        for (name, chain) in [
            ("first", primary),
            ("second", second),
            ("third", &[][..]),
            ("fourth", &[][..]),
        ] {
            let mut entry: BackendConfig =
                toml::from_str("endpoint='https://example.invalid'").unwrap();
            entry.name = name.into();
            entry.fallback = chain.iter().map(|s| s.to_string()).collect();
            config.backends.push(entry);
        }
        crate::ResolvedConfig::assemble_for_test(config, &[], None)
    }
    for (links, second, expected) in [
        (&["first"][..], &[][..], "itself"),
        (&["missing"], &[], "unknown"),
        (&["second"], &["first"], "cycle"),
        (&["second", "third", "fourth", "missing"], &[], "at most 3"),
    ] {
        let error = assemble(links, second).expect_err("invalid graph");
        assert!(
            error.contains("first") && error.contains(expected),
            "{error}"
        );
    }
    assert!(assemble(&["second", "third", "fourth"], &["third"]).is_ok());
}

/// Grounds fallback graph validation against the same base-file and drop-in reads used by commands.
#[test]
fn fallback_target_supplied_by_an_operator_dropin() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let dropins = dir.path().join("backends");
    std::fs::create_dir(&dropins).unwrap();
    std::fs::write(
        &path,
        "[[backends]]\nname='primary'\nendpoint='http://primary.invalid'\nfallback=['standby']",
    )
    .unwrap();
    std::fs::write(
        dropins.join("standby.toml"),
        "endpoint='http://standby.invalid'",
    )
    .unwrap();

    let load = || Config::load(&path, &mut |_| {}).unwrap();
    let resolved = ResolvedConfig::assemble_for_test(load(), &[&dropins], None).unwrap();
    assert!(resolved.backends().any(|b| b.backend.name == "standby"));
    let error = ResolvedConfig::assemble_for_test(load(), &[], None).unwrap_err();
    assert!(
        error.contains("backend `primary` names unknown fallback `standby`"),
        "{error}"
    );
}

#[test]
fn fallback_pinned_policy_names_the_issue_and_supported_values() {
    let error = toml::from_str::<BackendConfig>("fallback_policy='pinned'")
        .unwrap_err()
        .to_string();
    for required in ["pinned", "#2927", "wait", "fallback"] {
        assert!(error.contains(required), "{error}");
    }
}
