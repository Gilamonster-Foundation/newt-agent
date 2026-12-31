//! The unit tests never see the developer's environment (#3578).
//!
//! A set `OPENAI_API_KEY` hung 16 tests on a terminal question, and a broken
//! `~/.newt/config.toml` failed another. Guarding each test leaves the next
//! one exposed, so the variables go before any test thread starts.

/// Set once the environment is clean. A child a test starts inherits it and
/// keeps the variables that test gave it. Not named `NEWT_`: a test that
/// strips those from its child would strip this too, and that child would lose
/// its own flag here and start another child, without end.
const CLEAN: &str = "TUI_TEST_ENV_CLEAN";

/// What a developer or a CI lane passes to these tests on purpose.
const KEPT: &[&str] = &[
    // `system_prompt_golden.rs` rewrites its golden files when this is `1`.
    "NEWT_GOLDEN_UPDATE",
    // The executable grant of the macOS lane in `newt-tui-pty.yml`.
    "NEWT_EXEC_PATHS",
];

fn is_ambient(key: &str) -> bool {
    !KEPT.contains(&key)
        && (key == "OLLAMA_HOST"
            || ["NEWT_", "OPENAI_", "HERDR_"]
                .iter()
                .any(|prefix| key.starts_with(prefix)))
}

/// Runs before `main`, so no other thread reads the environment yet.
#[ctor::ctor(unsafe)]
fn clean_environment() {
    if std::env::var_os(CLEAN).is_some() {
        return;
    }
    let ambient = std::env::vars_os().filter(|(key, _)| key.to_str().is_some_and(is_ambient));
    for (key, _) in ambient.collect::<Vec<_>>() {
        std::env::remove_var(key);
    }
    // Not created here: a missing config directory is an empty one.
    let config = std::env::temp_dir().join(format!("newt-tui-unit-{}", std::process::id()));
    std::env::set_var(newt_core::config::NEWT_CONFIG_DIR_ENV, config);
    std::env::set_var(CLEAN, "1");
}

#[test]
fn the_developer_environment_is_gone_before_a_test_runs() {
    let _env = crate::test_env_guard::env_read_guard();
    assert!(std::env::var_os(CLEAN).is_some());
    assert!(std::env::var_os("OPENAI_API_KEY").is_none());
    assert_ne!(
        newt_core::Config::user_config_dir(),
        std::env::home_dir().map(|home| home.join(".newt")),
        "a test may not read or write the real config"
    );
    for (key, ambient) in [
        ("NEWT_PROVIDER", true),
        ("OPENAI_BASE_URL", true),
        ("HERDR_ENV", true),
        ("NEWT_EXEC_PATHS", false),
        ("NEWT_GOLDEN_UPDATE", false),
        ("PATH", false),
        (CLEAN, false),
    ] {
        assert_eq!(is_ambient(key), ambient, "{key}");
    }
}
