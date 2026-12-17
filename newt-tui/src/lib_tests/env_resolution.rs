use super::*;
use newt_core::agentic::venv_cmd_prefix;

/// Run `f` with `set` exported and `clear` removed, restoring every touched
/// variable afterwards. Takes the shared env *write* guard so the
/// env-reading tests elsewhere in this binary (caveat policy / confined
/// shell) never observe a half-mutated environment.
pub(crate) fn with_env_vars<R>(set: &[(&str, &str)], clear: &[&str], f: impl FnOnce() -> R) -> R {
    let _g = crate::test_env_guard::env_write_guard();
    let touched: Vec<String> = set
        .iter()
        .map(|(k, _)| k.to_string())
        .chain(clear.iter().map(|k| k.to_string()))
        .collect();
    let saved: Vec<(String, Option<String>)> = touched
        .iter()
        .map(|k| (k.clone(), std::env::var(k).ok()))
        .collect();
    for k in clear {
        std::env::remove_var(k);
    }
    for (k, v) in set {
        std::env::set_var(k, v);
    }
    let out = f();
    for (k, v) in saved {
        match v {
            Some(val) => std::env::set_var(&k, val),
            None => std::env::remove_var(&k),
        }
    }
    out
}

#[test]
fn cli_fs_grants_widen_read_and_write_scopes() {
    use newt_policy::caveats::Scope;
    // Join with the platform path-list separator (`;` on Windows, `:` on
    // Unix), matching how the CLI now writes these vars via join_paths.
    let read_paths = std::env::join_paths(["/home/u/.newt", "/home/u/.hotseat/config.yml"])
        .unwrap()
        .to_string_lossy()
        .into_owned();
    with_env_vars(
        &[
            ("NEWT_READ_PATHS", read_paths.as_str()),
            ("NEWT_WRITE_PATHS", "/home/u/scratch"),
        ],
        &[],
        || {
            // workspace_dev fences BOTH fs_read and fs_write to the workspace
            // (the operator's real case), so both --read and --write widen.
            let tui = newt_core::TuiConfig {
                permissions: newt_core::ToolPermissions {
                    preset: newt_core::PermissionPreset::WorkspaceDev,
                    ..Default::default()
                },
                ..Default::default()
            };
            let cav = policy_for(Some(tui), "/ws");
            let reads = match &cav.fs_read {
                Scope::Only(s) => s,
                Scope::All => panic!("expected scoped fs_read"),
            };
            let writes = match &cav.fs_write {
                Scope::Only(s) => s,
                Scope::All => panic!("expected scoped fs_write"),
            };
            // The workspace fence survives, and the --read grants joined fs_read.
            assert!(reads.contains("/ws"), "workspace still fenced in");
            assert!(reads.contains("/home/u/.newt"));
            assert!(reads.contains("/home/u/.hotseat/config.yml"));
            // --write joins fs_write AND fs_read (write implies read).
            assert!(writes.contains("/home/u/scratch"));
            assert!(reads.contains("/home/u/scratch"), "write implies read");
            // A --write-only path is NOT writable-only by accident: scratch is
            // the sole extra write root; the .newt read grant is not writable.
            assert!(
                !writes.contains("/home/u/.newt"),
                "read grant is not writable"
            );
            // The sandbox is exactly {ws + the 3 grants} — nothing else leaks in.
            assert_eq!(reads.len(), 4, "read sandbox is exactly ws + the grants");
        },
    );
}

#[test]
fn reads_are_locked_to_the_workspace_by_default() {
    use newt_policy::caveats::Scope;
    // No grants at all: a fenced preset's reads still flip from All → just the
    // workspace (the operator wants the agent locked to the CWD by default).
    with_env_vars(&[], &["NEWT_READ_PATHS", "NEWT_WRITE_PATHS"], || {
        let tui = newt_core::TuiConfig {
            permissions: newt_core::ToolPermissions {
                preset: newt_core::PermissionPreset::WorkspaceDev,
                ..Default::default()
            },
            ..Default::default()
        };
        match policy_for(Some(tui), "/ws").fs_read {
            Scope::Only(set) => {
                assert_eq!(set.len(), 1, "exactly the workspace");
                assert!(set.contains("/ws"));
            }
            Scope::All => panic!("reads should be locked to the workspace, not All"),
        }
    });
}

#[test]
fn full_access_opts_out_of_the_read_lock() {
    use newt_policy::caveats::Scope;
    with_env_vars(&[], &["NEWT_READ_PATHS", "NEWT_WRITE_PATHS"], || {
        let tui = newt_core::TuiConfig {
            permissions: newt_core::ToolPermissions {
                preset: newt_core::PermissionPreset::FullAccess,
                ..Default::default()
            },
            ..Default::default()
        };
        // full_access keeps unrestricted reads — the explicit "no fence" choice.
        assert!(matches!(policy_for(Some(tui), "/ws").fs_read, Scope::All));
    });
}

// #3639: a confined session gets a private temp dir outside every git work
// tree. The child's TMPDIR is published via NEWT_CHILD_TMPDIR from the SAME
// value the fence is built from, so the fence must grant it on both axes.
#[test]
fn child_tmpdir_is_granted_to_a_confined_session() {
    use newt_policy::caveats::permits_path;
    with_env_vars(
        &[("NEWT_CHILD_TMPDIR", "/tmp/newt-session-x")],
        &["NEWT_READ_PATHS", "NEWT_WRITE_PATHS"],
        || {
            let cav = policy_for_launch(
                None,
                "/ws",
                newt_core::launch_authority::LaunchAuthority::WORKSPACE_ACCESS,
            );
            assert!(
                permits_path(&cav.fs_write, "/tmp/newt-session-x/f"),
                "the child temp dir is writable"
            );
            assert!(
                permits_path(&cav.fs_read, "/tmp/newt-session-x/f"),
                "the child temp dir is readable"
            );
        },
    );
}

// #3639 guard: with no NEWT_CHILD_TMPDIR published, a confined session's fence
// stays exactly the workspace — nothing outside it is granted.
#[test]
fn a_confined_session_without_child_tmpdir_grants_nothing_outside_the_workspace() {
    use newt_policy::caveats::permits_path;
    with_env_vars(
        &[],
        &["NEWT_CHILD_TMPDIR", "NEWT_READ_PATHS", "NEWT_WRITE_PATHS"],
        || {
            let cav = policy_for_launch(
                None,
                "/ws",
                newt_core::launch_authority::LaunchAuthority::WORKSPACE_ACCESS,
            );
            assert!(
                !permits_path(&cav.fs_write, "/tmp/newt-session-x/f"),
                "no write grant outside the workspace without a child temp dir"
            );
            assert!(
                !permits_path(&cav.fs_read, "/tmp/newt-session-x/f"),
                "no read grant outside the workspace without a child temp dir"
            );
        },
    );
}

#[test]
fn read_only_reads_are_confined_to_the_workspace() {
    use newt_policy::caveats::{CaveatsExt, Scope};
    // Conscious decision (review of #502): `read_only` ships `fs_read = All`
    // but is the DEFAULT preset, so the CWD-lock confines its reads — an
    // unconfigured session must not read outside the workspace. Unlike
    // full_access (whose writes are also unbounded), it opts out of NOTHING.
    with_env_vars(&[], &["NEWT_READ_PATHS", "NEWT_WRITE_PATHS"], || {
        let tui = newt_core::TuiConfig {
            permissions: newt_core::ToolPermissions {
                preset: newt_core::PermissionPreset::ReadOnly,
                ..Default::default()
            },
            ..Default::default()
        };
        let caveats = policy_for(Some(tui), "/ws");
        assert!(
            matches!(caveats.fs_read, Scope::Only(_)),
            "read_only's broad reads are fenced to the workspace by the lock"
        );
        assert!(caveats.permits_fs_read("/ws"), "the workspace is readable");
        assert!(
            !caveats.permits_fs_read("/etc/passwd"),
            "reads outside the workspace are denied"
        );
    });
}

const DGX_VARS: &[&str] = &[
    "NEWT_DGX_OLLAMA_URL",
    "NEWT_DGX_HOST",
    "NEWT_DGX_SCHEME",
    "NEWT_DGX_OLLAMA_PORT",
    "NEWT_DGX_MODEL",
];

#[test]
fn resolve_backend_config_env_url_wins() {
    with_env_vars(
        &[
            ("NEWT_DGX_OLLAMA_URL", "http://envhost:1234"),
            ("NEWT_DGX_MODEL", "env-model:7b"),
        ],
        DGX_VARS,
        || {
            let choice = resolve_backend_choice(&newt_core::ResolvedConfig::unrequested(
                newt_core::Config::default(),
            ))
            .expect("resolves");
            assert_eq!(choice.url, "http://envhost:1234");
            assert_eq!(choice.active_model.as_deref(), Some("env-model:7b"));
            assert_eq!(choice.kind, newt_core::BackendKind::Ollama);
        },
    );
}

/// `wizard::tests::probe_candidates_includes_env_host` (another file —
/// off-limits to this module) sets/removes `NEWT_DGX_HOST` WITHOUT taking
/// our guard. If the variable no longer holds the value this test set by
/// the time the call returns, the run raced with that test and the result
/// is meaningless — skip the assertion instead of flaking.
fn host_still(expected: &str) -> bool {
    std::env::var("NEWT_DGX_HOST").as_deref() == Ok(expected)
}

#[test]
fn resolve_backend_config_synthesizes_from_host_scheme_port() {
    with_env_vars(
        &[
            ("NEWT_DGX_HOST", "dgx1.lab"),
            ("NEWT_DGX_SCHEME", "https"),
            ("NEWT_DGX_OLLAMA_PORT", "8443"),
        ],
        DGX_VARS,
        || {
            let choice = resolve_backend_choice(&newt_core::ResolvedConfig::unrequested(
                newt_core::Config::default(),
            ))
            .expect("resolves");
            if !host_still("dgx1.lab") {
                return; // raced with the wizard env test
            }
            assert_eq!(choice.url, "https://dgx1.lab:8443");
        },
    );
    // Host alone uses http + 11434 defaults.
    with_env_vars(&[("NEWT_DGX_HOST", "dgx2")], DGX_VARS, || {
        let choice = resolve_backend_choice(&newt_core::ResolvedConfig::unrequested(
            newt_core::Config::default(),
        ))
        .expect("resolves");
        if !host_still("dgx2") {
            return; // raced with the wizard env test
        }
        assert_eq!(choice.url, "http://dgx2:11434");
    });
}

#[test]
fn resolve_backend_config_falls_back_to_dgx_config_then_localhost() {
    let cfg = newt_core::Config {
        dgx: Some(newt_core::DgxConfig {
            active_model: Some("cfg-model:8b".into()),
            nodes: vec![newt_core::DgxNode {
                name: "n1".into(),
                ollama: Some("http://cfg-node:11434".into()),
                ..Default::default()
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    with_env_vars(&[], DGX_VARS, || {
        if std::env::var("NEWT_DGX_HOST").is_ok() {
            return; // raced with the wizard env test (see host_still)
        }
        // Legacy [dgx] shim (one release, #1126): a config whose ONLY
        // extra backend knowledge is the [dgx] block... but note the
        // default Config carries the localhost fallback backend, which as
        // a SOLE backend now outranks the [dgx] shim — the [dgx] path is
        // reached when several backends exist without a default. Pin the
        // shim directly: no backends at all.
        let bare = newt_core::Config {
            backends: vec![],
            ..cfg.clone()
        };
        let choice = resolve_backend_choice(&newt_core::ResolvedConfig::unrequested(bare))
            .expect("resolves");
        assert_eq!(choice.url, "http://cfg-node:11434");
        assert_eq!(choice.active_model.as_deref(), Some("cfg-model:8b"));
        // No env, no config → documented localhost defaults.
        let bare2 = newt_core::Config {
            backends: vec![],
            dgx: None,
            ..Default::default()
        };
        let choice = resolve_backend_choice(&newt_core::ResolvedConfig::unrequested(bare2))
            .expect("resolves");
        assert_eq!(choice.url, "http://localhost:11434");
        assert_eq!(choice.active_model.as_deref(), Some("llama3.1:8b"));
        assert_eq!(choice.kind, newt_core::BackendKind::Ollama);
        assert!(choice.api_key.is_none());
    });
}

/// Loadout provider/model axis (Slice 2). `NEWT_PROVIDER` selects a named
/// `[backends]` entry by name — regardless of wire protocol — over the
/// historical "prefer the first OpenAI backend" default.
fn backend(
    name: &str,
    endpoint: &str,
    model: &str,
    kind: newt_core::BackendKind,
) -> newt_core::BackendConfig {
    newt_core::BackendConfig {
        name: name.into(),
        endpoint: endpoint.into(),
        model: Some(model.into()),
        model_path: None,
        tiers: vec![],
        kind: Some(kind),
        api: Default::default(),
        api_key_file: None,
        api_key_env: None,
        ..Default::default()
    }
}

/// #384/#528: a declared `emits_leading_reasoning` reaches `BackendChoice`
/// through the REAL resolution path, and an alias alone never does.
///
/// This exercises `resolve_backend_choice` itself — the seam the TUI actually
/// uses — rather than assigning the field by hand. A test that constructs the
/// destination directly proves the struct has a field, not that anything
/// fills it, and the defect independent review found in headless `solve` was
/// precisely a field nobody filled.
/// #1786 slice: a named CARD binding reaches the choice through the real
/// `resolve_backend_choice` seam, decided per serving principal — Instance
/// holds the binding; a Multiplexer session override to a different model
/// drops the card layer with a visible notice while inline survives.
#[test]
fn backend_choice_resolves_a_named_card_and_decides_per_principal() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("pinned.toml");
    std::fs::write(&config, "# pinned\n").unwrap();
    std::fs::create_dir_all(dir.path().join("models")).unwrap();
    std::fs::write(
        dir.path().join("models/team-reasoner.toml"),
        "name = \"team-reasoner\"\nbackend = \"vllm\"\n\n[vllm]\nserved_name = \"team-reasoner\"\n\n[capability]\nemits_leading_reasoning = true\n",
    )
    .unwrap();

    let mut configured = backend(
        "carded",
        "http://local:8000",
        "bound-model",
        newt_core::BackendKind::Openai,
    );
    configured.card = Some("team-reasoner".to_string());
    configured.serving = Some(newt_core::Serving::Instance);
    let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
        backends: vec![configured.clone()],
        ..Default::default()
    });
    let config_str = config.display().to_string();

    // Instance: the binding holds, whatever the label.
    with_env_vars(
        &[("NEWT_CONFIG", config_str.as_str())],
        &["NEWT_PROVIDER", "NEWT_DGX_MODEL", "NEWT_BACKEND"],
        || {
            let choice = resolve_backend_choice(&cfg).expect("resolves");
            let d = choice.capability_decision();
            assert!(
                d.emits_leading_reasoning(),
                "an Instance holds the card binding through the real seam"
            );
            assert!(matches!(
                d.applicability(),
                newt_core::model_card::CardApplicability::Active { .. }
            ));
        },
    );

    // Multiplexer + session override to a DIFFERENT model: the card layer is
    // off, visibly, and switching back needs no state reset (pure decision).
    let mut mux = configured;
    mux.serving = Some(newt_core::Serving::Multiplexer);
    let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
        backends: vec![mux],
        ..Default::default()
    });
    with_env_vars(
        &[
            ("NEWT_CONFIG", config_str.as_str()),
            ("NEWT_DGX_MODEL", "warm-pick"),
        ],
        &["NEWT_PROVIDER", "NEWT_BACKEND"],
        || {
            let choice = resolve_backend_choice(&cfg).expect("resolves");
            let d = choice.capability_decision();
            assert!(
                !d.emits_leading_reasoning(),
                "a multiplexer serving a model the card was not bound to must \
                 not carry card behavior"
            );
            let newt_core::model_card::CardApplicability::InactiveModel {
                card, active_model, ..
            } = d.applicability()
            else {
                panic!(
                    "the retarget is typed InactiveModel: {:?}",
                    d.applicability()
                );
            };
            assert_eq!(card, "team-reasoner");
            assert_eq!(active_model, "warm-pick");
        },
    );
    with_env_vars(
        &[
            ("NEWT_CONFIG", config_str.as_str()),
            ("NEWT_DGX_MODEL", "bound-model"),
        ],
        &["NEWT_PROVIDER", "NEWT_BACKEND"],
        || {
            let choice = resolve_backend_choice(&cfg).expect("resolves");
            assert!(
                choice.capability_decision().emits_leading_reasoning(),
                "the exact bound model on a multiplexer re-applies the card — \
                 stateless decision, nothing to reset"
            );
        },
    );
}

#[test]
fn backend_choice_carries_declared_leading_reasoning() {
    let mut configured = backend(
        "declared",
        "http://local:8000",
        // An alias with NO lineage token: under the old substring test this
        // model got no filtering. The declaration must carry it anyway.
        "ornith-1.0-35b",
        newt_core::BackendKind::Openai,
    );
    configured.capability = Some(newt_core::model_card::Capability {
        emits_leading_reasoning: Some(true),
        ..Default::default()
    });
    let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
        backends: vec![configured],
        ..Default::default()
    });
    with_env_vars(
        &[],
        &["NEWT_PROVIDER", "NEWT_DGX_MODEL", "NEWT_BACKEND"],
        || {
            let choice = resolve_backend_choice(&cfg).expect("resolves");
            assert!(
                choice.capability_decision().emits_leading_reasoning(),
                "an inline declaration must reach BackendChoice through resolution"
            );
        },
    );
}

/// The other direction: an alias that WOULD have matched the deleted
/// substring list grants nothing without a declaration.
#[test]
fn backend_choice_ignores_a_lineage_alias_without_a_declaration() {
    for alias in ["qwen3:8b", "nemotron-3-nano:30b", "deepseek-r1:7b"] {
        let configured = backend(
            "undeclared",
            "http://local:8000",
            alias,
            newt_core::BackendKind::Openai,
        );
        let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
            backends: vec![configured],
            ..Default::default()
        });
        with_env_vars(
            &[],
            &["NEWT_PROVIDER", "NEWT_DGX_MODEL", "NEWT_BACKEND"],
            || {
                let choice = resolve_backend_choice(&cfg).expect("resolves");
                assert!(
                    !choice.capability_decision().emits_leading_reasoning(),
                    "`{alias}` is a label — with nothing declared, no policy applies"
                );
            },
        );
    }
}

#[test]
fn backend_choice_carries_chat_generation_capabilities() {
    let mut configured = backend(
        "nemotron",
        "http://local:8000",
        "nemotron-3-nano",
        newt_core::BackendKind::Openai,
    );
    configured.capability = Some(newt_core::model_card::Capability {
        reasoning_replay_scope: Some(newt_core::model_card::ReasoningReplayScope::CurrentUserTurn),
        chat_completions: Some(newt_core::model_card::ChatCompletionsCapability {
            cognition: Some(true),
            chat_template_kwargs: Some(true),
            parallel_tool_calls: Some(false),
            bounded_reasoning_continuation: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });
    let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
        backends: vec![configured],
        ..Default::default()
    });

    with_env_vars(
        &[],
        &["NEWT_PROVIDER", "NEWT_DGX_MODEL", "NEWT_BACKEND"],
        || {
            let choice = resolve_backend_choice(&cfg).expect("resolves");
            assert_eq!(
                choice.capability_decision().reasoning_replay_scope(),
                newt_core::model_card::ReasoningReplayScope::CurrentUserTurn
            );
            assert_eq!(
                choice.capability_decision().chat_completions().cognition,
                Some(true)
            );
            assert_eq!(
                choice
                    .capability_decision()
                    .chat_completions()
                    .parallel_tool_calls,
                Some(false)
            );
        },
    );
}

#[test]
fn accepted_and_refreshed_backend_choices_carry_the_configured_brake() {
    use newt_core::initiative::{InitiativeConfig, NoProgressRounds};

    let _settings = newt_core::test_guard::GlobalSettingsGuard::acquire();
    let config = |no_progress| {
        newt_core::ResolvedConfig::unrequested(newt_core::Config {
            initiative: Some(InitiativeConfig {
                no_progress,
                ..Default::default()
            }),
            ..Default::default()
        })
    };
    let initial = NoProgressRounds {
        steer_after: 2,
        stop_after: 5,
        evidence_only_stop_after: 9,
    };
    let updated = NoProgressRounds {
        steer_after: 0,
        stop_after: 3,
        evidence_only_stop_after: 7,
    };
    let _config_path = crate::disable_ocap_session_tests::EnvVar::unset("NEWT_CONFIG");
    newt_core::process_env::set_var("NEWT_PROVIDER", "ollama");
    let mut choice = accept_backend_choice(&config(initial)).expect("accepted backend");
    assert_eq!(choice.no_progress, initial);

    // Keep the live route so refreshing the brake requires no endpoint probe.
    let mut url = choice.url.clone();
    let mut model = choice.active_model.clone().unwrap_or_default();
    let mut kind = choice.kind;
    refresh_backend(
        &config(updated),
        &mut choice,
        &mut url,
        &mut model,
        &mut kind,
        &mut None,
        &mut None,
        false,
        false,
    );
    assert_eq!(choice.no_progress, updated);
}

#[test]
fn resolve_backend_choice_honors_named_provider() {
    let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
        backends: vec![
            // An OpenAI backend that the historical default would pick first…
            backend(
                "remote",
                "http://remote:8000",
                "qwen3:32b",
                newt_core::BackendKind::Openai,
            ),
            // …but NEWT_PROVIDER pins this Ollama one instead.
            backend(
                "local-box",
                "http://local-box:11434",
                "nemotron-3:33b",
                newt_core::BackendKind::Ollama,
            ),
        ],
        ..Default::default()
    });
    with_env_vars(
        &[("NEWT_PROVIDER", "local-box")],
        &["NEWT_DGX_MODEL", "NEWT_BACKEND"],
        || {
            let choice = resolve_backend_choice(&cfg).expect("resolves");
            assert_eq!(choice.url, "http://local-box:11434");
            assert_eq!(choice.active_model.as_deref(), Some("nemotron-3:33b"));
            assert_eq!(choice.kind, newt_core::BackendKind::Ollama);
        },
    );
}

#[test]
fn resolve_backend_choice_named_provider_model_override() {
    let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
        backends: vec![backend(
            "dgx-prod",
            "http://dgx:11434",
            "nemotron-3:33b",
            newt_core::BackendKind::Ollama,
        )],
        ..Default::default()
    });
    // The loadout's `model` (→ NEWT_DGX_MODEL) overrides the backend default.
    with_env_vars(
        &[
            ("NEWT_PROVIDER", "dgx-prod"),
            ("NEWT_DGX_MODEL", "nemotron-3:4b"),
        ],
        &["NEWT_BACKEND"],
        || {
            let choice = resolve_backend_choice(&cfg).expect("resolves");
            assert_eq!(choice.url, "http://dgx:11434");
            assert_eq!(
                choice.active_model.as_deref(),
                Some("nemotron-3:4b"),
                "loadout model overrides backend default"
            );
        },
    );
}

#[test]
fn model_override_applies_on_every_backend_path() {
    // Regression for the `/model <name>` bug: the session model override
    // (NEWT_DGX_MODEL) must win on the pinned-provider path AND the OpenAI
    // default path — previously only the pinned path honored it, so `/model`
    // silently did nothing when a named/OpenAI backend was active.
    let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
        backends: vec![
            backend(
                "dgx1",
                "http://dgx1:11434",
                "qwen3:30b",
                newt_core::BackendKind::Ollama,
            ),
            backend(
                "oai",
                "https://api.openai.com/v1",
                "gpt-4.1",
                newt_core::BackendKind::Openai,
            ),
        ],
        ..Default::default()
    });
    // Pinned named backend + override → override wins over the static model.
    with_env_vars(
        &[
            ("NEWT_PROVIDER", "dgx1"),
            ("NEWT_DGX_MODEL", "nemotron:30b"),
        ],
        &["NEWT_BACKEND"],
        || {
            assert_eq!(
                resolve_backend_choice(&cfg)
                    .expect("resolves")
                    .active_model
                    .as_deref(),
                Some("nemotron:30b")
            );
        },
    );
    // OpenAI default (no provider pin) + override → override wins too.
    with_env_vars(
        &[("NEWT_DGX_MODEL", "gpt-4.1-mini")],
        &["NEWT_PROVIDER", "NEWT_BACKEND"],
        || {
            let c = resolve_backend_choice(&cfg).expect("resolves");
            assert_eq!(c.kind, newt_core::BackendKind::Openai);
            assert_eq!(c.active_model.as_deref(), Some("gpt-4.1-mini"));
        },
    );
}

#[test]
fn resolve_backend_choice_unknown_provider_is_a_typed_refusal() {
    let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
        backends: vec![backend(
            "remote",
            "http://remote:8000",
            "qwen3:32b",
            newt_core::BackendKind::Openai,
        )],
        ..Default::default()
    });
    // A NEWT_PROVIDER that names no backend used to silently fall through to
    // prefer-openai — running a backend the operator did not select. It is
    // now the shared typed refusal: the caller surfaces it, nothing reroutes.
    with_env_vars(
        &[("NEWT_PROVIDER", "ghost")],
        &["NEWT_DGX_MODEL", "NEWT_BACKEND"],
        || {
            let refusal = resolve_backend_choice(&cfg).expect_err("no silent fallback to `remote`");
            assert!(refusal.contains("ghost"), "{refusal}");
        },
    );
}

#[test]
fn backends_list_items_render_label_and_flag_the_active_one() {
    let cfg = newt_core::Config {
        backends: vec![
            backend(
                "dgx1",
                "http://dgx:11434",
                "qwen3:30b",
                newt_core::BackendKind::Ollama,
            ),
            backend(
                "openai",
                "https://api.openai.com/v1",
                "gpt-4.1",
                newt_core::BackendKind::Openai,
            ),
        ],
        ..Default::default()
    };
    let items = backends_list_items(&cfg, Some("openai"));
    assert_eq!(items.len(), 2);
    // Label is the bare, default-colored text (no sigils baked in — the
    // renderer adds the ▸/◀ active styling).
    assert_eq!(items[0].0, "dgx1 · ollama · qwen3:30b @ http://dgx:11434");
    assert!(!items[0].1, "dgx1 is not active");
    assert_eq!(
        items[1].0,
        "openai · openai · gpt-4.1 @ https://api.openai.com/v1"
    );
    assert!(items[1].1, "openai is the active backend");
    // No active name → nothing flagged.
    assert!(backends_list_items(&cfg, None).iter().all(|(_, a)| !a));
}

#[test]
fn active_backend_name_prefers_provider_pin_then_endpoint_match() {
    let cfg = newt_core::Config {
        backends: vec![
            backend(
                "dgx1",
                "http://dgx:11434",
                "qwen3:30b",
                newt_core::BackendKind::Ollama,
            ),
            backend(
                "gpu-runner",
                "http://gpu-runner:11434",
                "qwen2.5-coder:14b",
                newt_core::BackendKind::Ollama,
            ),
        ],
        ..Default::default()
    };
    let cfg = newt_core::ResolvedConfig::unrequested(cfg);
    // An explicit NEWT_PROVIDER pin wins.
    with_env_vars(
        &[("NEWT_PROVIDER", "gpu-runner")],
        &["NEWT_DGX_MODEL", "NEWT_BACKEND"],
        || assert_eq!(active_backend_name(&cfg).as_deref(), Some("gpu-runner")),
    );
    // No pin → match the resolved endpoint back to a configured backend.
    with_env_vars(
        &[("NEWT_PROVIDER", "dgx1")],
        &["NEWT_DGX_MODEL", "NEWT_BACKEND"],
        || assert_eq!(active_backend_name(&cfg).as_deref(), Some("dgx1")),
    );
}

#[test]
fn slash_backends_list_and_switch_keep_session_alive() {
    let cfg = newt_core::Config {
        backends: vec![backend(
            "dgx1",
            "http://dgx:11434",
            "qwen3:30b",
            newt_core::BackendKind::Ollama,
        )],
        ..Default::default()
    };
    let _ = cfg; // dispatch_slash re-resolves real config; this just documents intent.
                 // Listing returns true (session continues) regardless of configured set.
    with_env_vars(&[], &["NEWT_PROVIDER", "NEWT_DGX_MODEL"], || {
        assert!(dispatch_slash("/backends", "/ws", false, false, false).unwrap());
        // An unknown name reports the miss but still keeps the session alive.
        assert!(dispatch_slash("/backends nope-xyz", "/ws", false, false, false).unwrap());
    });
}

#[test]
fn help_lists_backends_command() {
    assert!(help_lines().iter().any(|l| l.contains("/backends")));
}

#[test]
fn slash_crew_usage_and_unknown_keep_session_alive() {
    // Bare `/crew` prints usage; an unknown subcommand reports the miss.
    // (`/crew edit` is exercised by crew_form's own tests — invoking it here
    // would read real stdin and write to ~/.newt, so it's deliberately not
    // dispatched in a unit test.)
    assert!(dispatch_slash("/crew", "/ws", false, false, false).unwrap());
    assert!(dispatch_slash("/crew bogus", "/ws", false, false, false).unwrap());
}

#[test]
fn help_lists_crew_edit_command() {
    assert!(help_lines().iter().any(|l| l.contains("/crew edit")));
}

#[test]
fn venv_cmd_prefix_builds_exports_or_none() {
    let venv_vars: &[&str] = &["NEWT_VENV", "VIRTUAL_ENV", "NEWT_EXEC_PATHS"];
    // Nothing set → no prefix at all.
    with_env_vars(&[], venv_vars, || {
        assert!(venv_cmd_prefix().is_none());
    });
    // NEWT_VENV → VIRTUAL_ENV export + venv/bin on PATH, single-quoted.
    with_env_vars(&[("NEWT_VENV", "/opt/my venv")], venv_vars, || {
        let p = venv_cmd_prefix().unwrap();
        assert!(p.contains("export VIRTUAL_ENV='/opt/my venv'"), "got: {p}");
        assert!(p.contains("'/opt/my venv/bin'"), "venv bin on PATH: {p}");
        assert!(p.contains(":\"$PATH\""), "PATH is prepended, not replaced");
    });
    // VIRTUAL_ENV is the fallback when NEWT_VENV is absent.
    with_env_vars(&[("VIRTUAL_ENV", "/opt/fallback")], venv_vars, || {
        let p = venv_cmd_prefix().unwrap();
        assert!(p.contains("export VIRTUAL_ENV='/opt/fallback'"), "got: {p}");
    });
    // Exec paths alone → PATH export only, no VIRTUAL_ENV.
    with_env_vars(&[("NEWT_EXEC_PATHS", "/a/bin:/b/bin")], venv_vars, || {
        let p = venv_cmd_prefix().unwrap();
        assert!(!p.contains("VIRTUAL_ENV"), "got: {p}");
        assert!(p.contains("'/a/bin':'/b/bin'"), "got: {p}");
    });
    // Embedded single quote is sh-escaped.
    with_env_vars(&[("NEWT_VENV", "/o'dir")], venv_vars, || {
        let p = venv_cmd_prefix().unwrap();
        assert!(p.contains(r"'/o'\''dir'"), "got: {p}");
    });
}

#[cfg(unix)]
#[serial_test::serial(real_fs)]
#[test]
fn exact_executable_grants_scan_cli_paths_without_basename_authority() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::TempDir::new().unwrap();
    let exe = dir.path().join("mytool");
    std::fs::write(&exe, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(dir.path().join("README"), "not executable").unwrap();
    let dir_str = dir.path().to_string_lossy().into_owned();
    let bin = dir.path().join("venv/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let interpreter = bin.join("python");
    std::os::unix::fs::symlink(&exe, &interpreter).unwrap();
    let venv = dir.path().join("venv").to_string_lossy().into_owned();

    with_env_vars(
        &[("NEWT_EXEC_PATHS", &dir_str), ("NEWT_VENV", &venv)],
        &["VIRTUAL_ENV"],
        || {
            let grants = scan_cli_exec_grants();
            assert_eq!(
                grants,
                vec![
                    interpreter.to_string_lossy().into_owned(),
                    exe.to_string_lossy().into_owned()
                ]
            );

            // And policy_for widens a Scope::Only exec set with the grants.
            let mut tui = newt_core::TuiConfig::default();
            tui.permissions.preset = newt_core::PermissionPreset::ReadOnly;
            let policy = policy_for(Some(tui), "/ws");
            use newt_policy::CaveatsExt;
            assert!(
                policy.permits_exec(&exe.to_string_lossy()),
                "CLI exec grant must widen the session exec scope"
            );
            assert!(!policy.permits_exec("mytool"));
            assert!(!policy.permits_exec("/another/bin/mytool"));
            assert!(policy.permits_exec(&interpreter.to_string_lossy()));
            assert!(!policy.permits_exec("python"));
            assert!(!policy.permits_exec("/another/bin/python"));
        },
    );
}

#[test]
fn real_context_discovery_resolves_model_over_tui_default_false() {
    // Default (no config): trust the declared window.
    assert!(!real_context_discovery(&newt_core::Config::default(), "m"));

    // [tui] opts into empirical discovery globally.
    let cfg = newt_core::Config {
        tui: Some(newt_core::TuiConfig {
            real_context_discovery: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(real_context_discovery(&cfg, "m"));

    // A per-model Some(false) overrides the global true.
    let cfg = newt_core::Config {
        tui: Some(newt_core::TuiConfig {
            real_context_discovery: Some(true),
            ..Default::default()
        }),
        model_tuning: vec![newt_core::config::ModelTuning {
            overflow_retry: Default::default(),
            model: "m".into(),
            num_ctx: None,
            context_window: None,
            real_context_discovery: Some(false),
            mid_loop_trim_threshold: None,
            mid_loop_trim_tokens: None,
            max_tool_rounds: None,
            workflow_grace_rounds: None,
            narration_nudge_cap: None,
            output_allowance: None,
            run_allowance: None,
        }],
        ..Default::default()
    };
    assert!(
        !real_context_discovery(&cfg, "m"),
        "per-model override wins"
    );
    assert!(
        real_context_discovery(&cfg, "other"),
        "a different model still inherits the [tui] default"
    );
}

#[test]
fn num_ctx_env_overrides_config_and_ignores_garbage() {
    let cfg = newt_core::Config {
        tui: Some(newt_core::TuiConfig {
            num_ctx: Some(8192),
            ..Default::default()
        }),
        ..Default::default()
    };
    with_env_vars(&[("NEWT_NUM_CTX", "4096")], &[], || {
        assert_eq!(num_ctx(&cfg), Some(4096), "env wins over config");
    });
    with_env_vars(&[("NEWT_NUM_CTX", "not-a-number")], &[], || {
        assert_eq!(num_ctx(&cfg), Some(8192), "garbage env falls back");
    });
    with_env_vars(&[], &["NEWT_NUM_CTX"], || {
        assert_eq!(num_ctx(&cfg), Some(8192));
        assert_eq!(num_ctx(&newt_core::Config::default()), None);
    });
}

#[test]
fn verbose_mode_reads_chat_style_env() {
    with_env_vars(&[("NEWT_CHAT_STYLE", "VERBOSE")], &[], || {
        assert!(verbose_mode());
    });
    with_env_vars(&[("NEWT_CHAT_STYLE", "compact")], &[], || {
        assert!(!verbose_mode());
    });
    with_env_vars(&[], &["NEWT_CHAT_STYLE"], || {
        assert!(!verbose_mode());
    });
}

#[test]
fn debug_mode_env_or_config() {
    let dbg_cfg = newt_core::Config {
        tui: Some(newt_core::TuiConfig {
            debug: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };
    with_env_vars(&[], &["NEWT_DEBUG"], || {
        assert!(debug_mode(&dbg_cfg), "config debug=true is enough");
        assert!(!debug_mode(&newt_core::Config::default()));
    });
    with_env_vars(&[("NEWT_DEBUG", "1")], &[], || {
        assert!(debug_mode(&newt_core::Config::default()), "env wins");
    });
}

#[test]
fn trace_mode_env_or_config_and_implies_debug() {
    let trace_cfg = newt_core::Config {
        tui: Some(newt_core::TuiConfig {
            trace: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };
    with_env_vars(&[], &["NEWT_TRACE", "NEWT_DEBUG"], || {
        assert!(trace_mode(&trace_cfg), "config trace=true is enough");
        assert!(debug_mode(&trace_cfg), "trace implies debug");
        assert!(!trace_mode(&newt_core::Config::default()));
    });
    with_env_vars(&[("NEWT_TRACE", "1")], &["NEWT_DEBUG"], || {
        assert!(trace_mode(&newt_core::Config::default()), "env wins");
        assert!(
            debug_mode(&newt_core::Config::default()),
            "env trace implies debug"
        );
    });
}

#[test]
fn runtime_context_block_exposes_model_harness_and_backend() {
    let id = newt_core::AgentIdentity::default();
    let block = runtime_context_block(
        "qwen3:30b",
        "http://REDACTED-HOST:11434",
        newt_core::BackendKind::Ollama,
        &id,
        newt_core::agentic::PromptDisposition::Act,
    );
    assert!(block.contains("Model: qwen3:30b"), "{block}");
    assert!(block.contains("newt-agent v"), "harness + version: {block}");
    assert!(
        block.contains("ollama @ http://REDACTED-HOST:11434"),
        "{block}"
    );
    assert!(block.contains("Current date/time:"), "{block}");
    // Steers against confabulated identities (the bug this fixes).
    assert!(block.contains("never invent"), "{block}");
    // OpenAI backend is labeled accordingly.
    let oa = runtime_context_block(
        "gpt-4.1",
        "https://api.openai.com",
        newt_core::BackendKind::Openai,
        &id,
        newt_core::agentic::PromptDisposition::Act,
    );
    assert!(
        oa.contains("openai-compatible @ https://api.openai.com"),
        "{oa}"
    );
}

#[test]
fn runtime_authority_note_tracks_both_authority_switches() {
    with_env_vars(&[], &["NEWT_DISABLE_OCAP", "NEWT_FULL_ACCESS"], || {
        assert!(runtime_authority_note(newt_core::agentic::PromptDisposition::Act).is_none());
    });

    with_env_vars(&[("NEWT_DISABLE_OCAP", "1")], &["NEWT_FULL_ACCESS"], || {
        let note =
            runtime_authority_note(newt_core::agentic::PromptDisposition::Act).expect("yolo note");
        assert!(note.contains("--disable-ocap/--yolo is active"), "{note}");
        assert!(
            note.contains("run_command uses the unconfined host shell"),
            "{note}"
        );
        assert!(
            note.contains("not the brush/agent-bridle confined shell"),
            "{note}"
        );
        assert!(note.contains("web_fetch remains net-leashed"), "{note}");
        assert!(!note.contains("web_fetch uses the unconfined"), "{note}");
    });

    with_env_vars(&[("NEWT_FULL_ACCESS", "1")], &["NEWT_DISABLE_OCAP"], || {
        let note = runtime_authority_note(newt_core::agentic::PromptDisposition::Act)
            .expect("full-access note");
        assert!(note.contains("--full-access is active"), "{note}");
        assert!(note.contains("unrestricted exec authority"), "{note}");
        assert!(note.contains("first calling run_command"), "{note}");
    });

    with_env_vars(
        &[("NEWT_DISABLE_OCAP", "1"), ("NEWT_FULL_ACCESS", "1")],
        &[],
        || {
            let note = runtime_authority_note(newt_core::agentic::PromptDisposition::Act)
                .expect("combined authority note");
            assert!(
                note.contains("--disable-ocap/--yolo AND --full-access are active"),
                "{note}"
            );
            assert!(
                note.contains("configured [tui.permissions] preset and its exec floor are lifted"),
                "{note}"
            );
            assert!(
                note.contains("may still attenuate that session baseline"),
                "{note}"
            );
            assert!(
                note.contains("grounding the claim in its returned tool result"),
                "{note}"
            );
        },
    );
}

/// #2332: the runtime authority note told a full-access model to call
/// `run_command` before claiming a capability wall, on requests whose dispatch
/// refuses `run_command`. The expectation is derived from the dispatch
/// predicate, not from a phrase: under every disposition and every authority
/// switch, each catalog tool the note names must be one `tool_allowed` admits.
/// The Act twin keeps the guidance where it is true.
#[test]
fn runtime_authority_note_names_only_tools_dispatch_admits() {
    use newt_core::agentic::{tool_allowed, tool_definitions, PromptDisposition as D};
    let catalog = tool_definitions();
    let names: Vec<&str> = catalog
        .as_array()
        .expect("catalog is an array")
        .iter()
        .filter_map(|def| def["function"]["name"].as_str())
        .collect();
    assert!(names.contains(&"run_command"), "catalog floor: {names:?}");
    let named = |note: &str| -> Vec<String> {
        note.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|word| names.contains(word))
            .map(str::to_string)
            .collect()
    };
    for set in [
        &[("NEWT_DISABLE_OCAP", "1")][..],
        &[("NEWT_FULL_ACCESS", "1")][..],
        &[("NEWT_DISABLE_OCAP", "1"), ("NEWT_FULL_ACCESS", "1")][..],
    ] {
        with_env_vars(set, &["NEWT_DISABLE_OCAP", "NEWT_FULL_ACCESS"], || {
            for disposition in [D::Ask, D::Act, D::Explain, D::Research, D::Plan] {
                let note = runtime_authority_note(disposition).expect("a switch is active");
                let tools = named(&note);
                for tool in &tools {
                    assert!(
                        tool_allowed(disposition, tool),
                        "{set:?}/{disposition:?}: the note names `{tool}`, which dispatch \
                         refuses: {note}"
                    );
                }
                if disposition == D::Act {
                    assert!(
                        tools.iter().any(|tool| tool == "run_command"),
                        "{set:?}: Act must keep the run_command guidance: {note}"
                    );
                }
            }
        });
    }
}

#[test]
fn runtime_context_block_includes_yolo_authority_note_only_when_active() {
    let id = newt_core::AgentIdentity::default();
    with_env_vars(&[], &["NEWT_DISABLE_OCAP", "NEWT_FULL_ACCESS"], || {
        let block = runtime_context_block(
            "qwen3:30b",
            "http://h",
            newt_core::BackendKind::Ollama,
            &id,
            newt_core::agentic::PromptDisposition::Act,
        );
        assert!(
            !block.contains("--disable-ocap/--yolo is active"),
            "{block}"
        );
    });

    with_env_vars(&[("NEWT_DISABLE_OCAP", "1")], &["NEWT_FULL_ACCESS"], || {
        let block = runtime_context_block(
            "qwen3:30b",
            "http://h",
            newt_core::BackendKind::Ollama,
            &id,
            newt_core::agentic::PromptDisposition::Act,
        );
        assert!(block.contains("# Runtime authority"), "{block}");
        assert!(
            block.contains("Do not claim run_command is unavailable due to brush in this mode"),
            "{block}"
        );
        assert!(
            block
                .contains("Native fs tools remain workspace-fenced; web_fetch remains net-leashed"),
            "{block}"
        );
    });

    with_env_vars(
        &[("NEWT_DISABLE_OCAP", "1"), ("NEWT_FULL_ACCESS", "1")],
        &[],
        || {
            let block = runtime_context_block(
                "qwen3:30b",
                "http://h",
                newt_core::BackendKind::Ollama,
                &id,
                newt_core::agentic::PromptDisposition::Act,
            );
            assert!(block.contains("# Runtime authority"), "{block}");
            assert!(block.contains("run_command is available"), "{block}");
            assert!(
                block.contains("configured [tui.permissions] preset and its exec floor are lifted"),
                "{block}"
            );
            assert!(block.contains("# Filesystem authority"), "{block}");
            assert!(
                !block.contains("You are confined to the workspace"),
                "full-access context must not contradict itself: {block}"
            );
        },
    );
}

#[test]
fn prompt_str_expands_newt_prompt_template() {
    // A user template (NEWT_PROMPT) is used verbatim — the user owns it, so
    // no auto `[i]` prefix; `\M` surfaces the edit mode for those who want
    // it, and the model/rich args don't interfere with an explicit template.
    with_env_vars(&[("NEWT_PROMPT", "\\w \\M \\v> ")], &[], || {
        let vi = prompt_str("/tmp/proj", true, "gpt-4.1", true);
        assert_eq!(vi, format!("proj vi {VERSION}> "));
        let em = prompt_str("/tmp/proj", false, "gpt-4.1", false);
        assert_eq!(em, format!("proj emacs {VERSION}> "));
    });
}

// =========================================================================
// Embedded (model_path) backends: typed chat refusal, no fallback
// =========================================================================

fn embedded_backend(name: &str) -> newt_core::BackendConfig {
    newt_core::BackendConfig {
        name: name.into(),
        model_path: Some("/models/x.gguf".into()),
        kind: Some(newt_core::BackendKind::Embedded),
        ..Default::default()
    }
}

/// The chat driver is HTTP-only: an embedded backend is a TYPED refusal on
/// every selection arm — sole, default-named, env-named, and the heuristic
/// first-pick — never a silent fallback to another backend, never an
/// empty-URL HTTP session.
#[test]
fn embedded_backends_are_typed_chat_refusals_on_every_arm() {
    // Sole.
    let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
        backends: vec![embedded_backend("emb")],
        ..Default::default()
    });
    with_env_vars(
        &[],
        &[
            "NEWT_PROVIDER",
            "NEWT_DGX_MODEL",
            "NEWT_BACKEND",
            "NEWT_DGX_OLLAMA_URL",
            "NEWT_DGX_HOST",
        ],
        || {
            let refusal = resolve_backend_choice(&cfg).expect_err("sole embedded refuses");
            assert!(
                refusal.contains("emb") && refusal.contains("HTTP"),
                "{refusal}"
            );
        },
    );
    // default_backend names it — with a perfectly good HTTP backend beside
    // it that must NOT be silently run instead.
    let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
        backends: vec![
            backend("http", "http://h:1", "m", newt_core::BackendKind::Openai),
            embedded_backend("emb"),
        ],
        default_backend: Some("emb".into()),
        ..Default::default()
    });
    with_env_vars(
        &[],
        &["NEWT_PROVIDER", "NEWT_DGX_MODEL", "NEWT_BACKEND"],
        || {
            let refusal = resolve_backend_choice(&cfg).expect_err("no fallback to `http`");
            assert!(refusal.contains("emb"), "{refusal}");
        },
    );
    // $NEWT_PROVIDER names it.
    with_env_vars(
        &[("NEWT_PROVIDER", "emb")],
        &["NEWT_DGX_MODEL", "NEWT_BACKEND"],
        || {
            let refusal = resolve_backend_choice(&cfg).expect_err("env-named embedded refuses");
            assert!(refusal.contains("emb"), "{refusal}");
        },
    );
    // Heuristic arm: embedded-only config, nothing explicit — the first
    // pick lands on it and refuses rather than entering HTTP.
    let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
        backends: vec![embedded_backend("only-emb")],
        default_backend: None,
        ..Default::default()
    });
    with_env_vars(
        &[],
        &[
            "NEWT_PROVIDER",
            "NEWT_DGX_MODEL",
            "NEWT_BACKEND",
            "NEWT_DGX_OLLAMA_URL",
            "NEWT_DGX_HOST",
        ],
        || {
            assert!(resolve_backend_choice(&cfg).is_err());
        },
    );
}

/// `/backends <name>` is TRANSACTIONAL: an embedded target is refused
/// BEFORE any env/settings mutation — the session selector and the saved
/// preference stay untouched, and the switch reports not-applied.
#[serial_test::serial(real_fs)]
#[test]
fn apply_backend_choice_refuses_embedded_before_any_mutation() {
    let _g = newt_core::test_guard::GlobalSettingsGuard::acquire();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        "[[backends]]\nname = \"http\"\nendpoint = \"http://h:1\"\nkind = \"openai\"\n\n\
         [[backends]]\nname = \"emb\"\nmodel_path = \"/models/x.gguf\"\nkind = \"embedded\"\n",
    )
    .unwrap();
    let prev_config = std::env::var_os("NEWT_CONFIG");
    let prev_dir = std::env::var_os(newt_core::config::NEWT_CONFIG_DIR_ENV);
    // SAFETY: guarded + serial lane; restored below.
    unsafe {
        std::env::remove_var("NEWT_CONFIG");
        std::env::set_var(newt_core::config::NEWT_CONFIG_DIR_ENV, dir.path());
        std::env::remove_var("NEWT_PROVIDER");
        std::env::remove_var("NEWT_DGX_MODEL");
    }
    let applied = crate::commands::model::apply_backend_choice("emb", false, false);
    let provider_after = std::env::var("NEWT_PROVIDER").ok();
    let settings_file = dir.path().join("settings.toml");
    let settings_after = std::fs::read_to_string(&settings_file).ok();
    // SAFETY: restore before asserting (panic-safety handled by the guard
    // for NEWT_PROVIDER; config vars restored manually here).
    unsafe {
        match prev_config {
            Some(v) => std::env::set_var("NEWT_CONFIG", v),
            None => std::env::remove_var("NEWT_CONFIG"),
        }
        match prev_dir {
            Some(v) => std::env::set_var(newt_core::config::NEWT_CONFIG_DIR_ENV, v),
            None => std::env::remove_var(newt_core::config::NEWT_CONFIG_DIR_ENV),
        }
    }
    assert!(!applied, "the switch reports not-applied");
    assert_eq!(
        provider_after, None,
        "session selector untouched on refusal"
    );
    assert!(
        settings_after.is_none_or(|s| !s.contains("emb")),
        "saved preference untouched on refusal"
    );
}

/// L: chat's configured fallback delegates to the SHARED selection
/// contract — a destination-less first/OpenAI entry is skipped for a later
/// ROUTABLE one (never picked-and-refused, never a hollow session), and a
/// provider-only config is a typed provider refusal, never a silent
/// localhost fallback.
#[test]
fn configured_fallback_delegates_to_the_shared_contract() {
    // Destination-less OpenAI first + routable Ollama later: the routable
    // one is selected.
    let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
        backends: vec![
            newt_core::BackendConfig {
                name: "hollow-openai".into(),
                kind: Some(newt_core::BackendKind::Openai),
                ..Default::default()
            },
            backend(
                "routable",
                "http://r:1",
                "m",
                newt_core::BackendKind::Ollama,
            ),
        ],
        ..Default::default()
    });
    with_env_vars(
        &[],
        &[
            "NEWT_PROVIDER",
            "NEWT_DGX_MODEL",
            "NEWT_BACKEND",
            "NEWT_DGX_OLLAMA_URL",
            "NEWT_DGX_HOST",
        ],
        || {
            let choice = resolve_backend_choice(&cfg).expect("the routable entry serves");
            assert_eq!(choice.name, "routable");
        },
    );
    // Provider-only: a typed refusal naming the provider — not localhost.
    let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
        backends: vec![],
        providers: vec![newt_core::config::ProviderConfig {
            name: "acme".into(),
            command: "newt-provider-openai".into(),
            model: None,
            env_pass: vec![],
            tiers: vec![],
        }],
        ..Default::default()
    });
    with_env_vars(
        &[],
        &[
            "NEWT_PROVIDER",
            "NEWT_DGX_MODEL",
            "NEWT_BACKEND",
            "NEWT_DGX_OLLAMA_URL",
            "NEWT_DGX_HOST",
        ],
        || {
            let refusal = resolve_backend_choice(&cfg).expect_err("providers are typed refusals");
            assert!(refusal.contains("acme"), "{refusal}");
        },
    );
}

/// B/G: serving-route provenance — an explicit `--backend-serving` request
/// outranks a cached probe observation, live adoption outranks both, and a
/// fresh resolution's cache survives a same-intent refresh from a session
/// that adopted nothing (offline) — while live-adopted evidence beats an
/// older cache.
#[test]
fn serving_route_provenance_is_ordered_and_cache_survives_refresh() {
    use newt_core::config::BackendOverride;
    use newt_core::Serving;
    let base = newt_core::Config {
        backends: vec![backend(
            "dgx1",
            "http://dgx:8000",
            "m",
            newt_core::BackendKind::Openai,
        )],
        ..Default::default()
    };
    // A cached probe observation says Instance…
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("dgx1.toml"),
        "record = \"probe_v1\"\nendpoint = \"http://dgx:8000\"\nserving = \"instance\"\n",
    )
    .unwrap();
    let _unused: Option<BackendOverride> = None;
    // Without a request: the cache seeds the route.
    let rc = newt_core::ResolvedConfig::assemble_for_test(base.clone(), &[dir.path()], None)
        .expect("assembles");
    with_env_vars(
        &[],
        &["NEWT_PROVIDER", "NEWT_DGX_MODEL", "NEWT_BACKEND"],
        || {
            let choice = resolve_backend_choice(&rc).expect("resolves");
            assert_eq!(
                choice.observed_serving,
                Some(Serving::Instance),
                "cache slot"
            );
            assert_eq!(choice.adopted_serving, None, "no LIVE evidence yet");
            assert_eq!(choice.route_serving(), Some(Serving::Instance));
            // An explicit serving REQUEST outranks the cache…
            let mut requested = choice;
            requested.requested_serving = Some(Serving::Multiplexer);
            assert_eq!(requested.route_serving(), Some(Serving::Multiplexer));
            // …and LIVE adoption outranks both.
            requested.adopted_serving = Some(Serving::Instance);
            assert_eq!(requested.route_serving(), Some(Serving::Instance));
            // A same-intent refresh from an OFFLINE prior session (nothing
            // live-adopted) must NOT erase the fresh cache: only the live
            // axis carries.
            let mut fresh = resolve_backend_choice(&rc).expect("resolves");
            let offline_prev = resolve_backend_choice(&rc).expect("resolves");
            let changed = crate::merge_refresh(&offline_prev, &mut fresh);
            assert!(!changed, "same intent");
            assert_eq!(
                fresh.observed_serving,
                Some(Serving::Instance),
                "the freshly resolved cache stands"
            );
            assert_eq!(fresh.adopted_serving, None, "no live evidence to carry");
        },
    );
}
