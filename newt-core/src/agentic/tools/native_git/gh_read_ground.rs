// Included inside the existing PR-create broker's isolated resource fixture.

#[test]
#[ignore = "isolated trusted gh and real subprocesses"]
fn push_preview_checks_history_only_with_existing_grants() {
    let env = BrokerEnv::new();
    let repo = repo_on_feature_branch();
    let record = env.home.path().join("pr-history");
    let oid = git(repo.path(), &["rev-parse", "HEAD"]);
    std::fs::write(env.gh(), format!(r#"#!/bin/sh
printf '%s\n' "$*" >> '{}'
if [ "$1 $2" = 'pr list' ]; then
    echo '[{{"number":42,"state":"MERGED","headRefName":"task","isCrossRepository":false,"headRefOid":"{oid}"}}]'
    exit 0
fi
exit 1
"#,record.display())).unwrap();
    let mut caveats = read_only(&[repo.path()]);
    let plan = plan_push_test("git push origin task", repo.path(), &caveats, &mut None).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let lookup = |caps: &Caveats| rt.block_on(gh_read::push_context(&plan, caps));
    assert!(lookup(&caveats).contains("not checked"));
    assert!(!record.exists());
    caveats.net = Scope::only(["github.com".into(), "api.github.com".into()]);
    let mut no_gh = caveats.clone();
    no_gh.exec = Scope::none();
    assert!(lookup(&no_gh).contains("not checked"));
    assert!(!record.exists());
    let note = lookup(&caveats);
    assert!(
        note.contains("#42") && note.contains("merged") && note.contains("same commit"),
        "{note}"
    );
    let logged = std::fs::read_to_string(record).unwrap();
    assert!(
        logged.contains("pr list --head task --state all")
            && logged.contains("--repo github.com/o/r"),
        "{logged}"
    );
}

/// A Keychain-backed login has an active account in hosts.yml and no inline
/// token. Only the fixed credential lookup gets the operator's config. The
/// read keeps its isolated HOME, config and approved socket.
#[test]
#[ignore = "isolated trusted gh and real subprocesses"]
fn gh_read_keyring_uses_only_the_selected_host_after_approval() {
    let env = BrokerEnv::new();
    let repo = repo_on_feature_branch();
    let config = env.home.path().join(".config/gh");
    std::fs::create_dir_all(&config).unwrap();
    let hosts = config.join("hosts.yml");
    std::fs::write(
        &hosts,
        "github.com:\n  user: fixture\notherhost:\n  oauth_token: wrong-token\n",
    )
    .unwrap();
    let record = env.home.path().join("lookups");
    std::fs::write(
        env.gh(),
        format!(
            r#"#!/bin/sh
if [ "$*" = "auth token --hostname=github.com" ]; then
    [ "$GH_CONFIG_DIR" -ef '{config}' ] || exit 31
    echo lookup >> '{record}'
    echo '{CANARY}' >&2
    echo 'fixture-keyring-token'
    if [ -f '{record}.broken' ]; then echo '{CANARY}'; fi
    exit 0
fi
echo read >> '{record}'
[ "$*" = "pr list --head feat/publish --state all --repo github.com/o/r" ] || exit 32
[ "$HOME" -ef "$PWD" ] && [ "$GH_CONFIG_DIR" -ef "$PWD" ] || exit 33
[ -S "$GH_CONFIG_DIR/http.sock" ] || exit 34
[ "$GH_TOKEN" = fixture-keyring-token ] || exit 35
echo '7 MERGED'
"#,
            config = config.display(),
            record = record.display()
        ),
    )
    .unwrap();
    let mut gate = Gate {
        allow: false,
        requests: vec![],
    };
    let command = "gh pr list --head feat/publish --state all";
    for approved in [false, true] {
        let net = if approved {
            Scope::only(["github.com".into(), "api.github.com".into()])
        } else {
            Scope::none()
        };
        let caveats = with_net(&[repo.path()], net);
        let (out, terminal) =
            dispatch_run_command_with_gate(repo.path(), command, &caveats, Some(&mut gate));
        assert_eq!(out.contains("7 MERGED"), approved, "{out}");
        assert_eq!(record.exists(), approved);
        for secret in [CANARY, "fixture-keyring-token", "wrong-token"] {
            assert!(!out.contains(secret) && !terminal.contains(secret));
        }
    }
    assert_eq!(std::fs::read_to_string(&record).unwrap(), "lookup\nread\n");
    // Never run the read with malformed or ambiguous credential output.
    std::fs::write(record.with_extension("broken"), "").unwrap();
    let caveats = with_net(
        &[repo.path()],
        Scope::only(["github.com".into(), "api.github.com".into()]),
    );
    let (out, terminal) =
        dispatch_run_command_with_gate(repo.path(), command, &caveats, Some(&mut gate));
    assert!(out.contains("credential read failed"), "{out}");
    assert_eq!(
        std::fs::read_to_string(&record).unwrap(),
        "lookup\nread\nlookup\n"
    );
    for secret in [CANARY, "fixture-keyring-token"] {
        assert!(!out.contains(secret) && !terminal.contains(secret));
    }
}

/// Grounds the in-memory dispatch, host pinning, argv, denial, and output
/// tests with authenticated executable resolution and a real child. The child
/// is a stand-in gh: no live forge is contacted. Serial weekly/release tier.
#[test]
#[ignore = "real filesystem and stand-in gh subprocess; weekly/release lane"]
fn gh_read_real_dispatch_pins_host_and_isolates_config() {
    let env = BrokerEnv::new();
    let repo = repo_on_feature_branch();
    let config = env.home.path().join(".config/gh");
    std::fs::create_dir_all(&config).unwrap();
    for dir in [&config, config.parent().unwrap()] {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::write(
        config.join("hosts.yml"),
        "github.com:\n  oauth_token: fixture-token\notherhost:\n  oauth_token: wrong-token\n",
    )
    .unwrap();
    std::fs::write(
        config.join("config.yml"),
        "aliases:\n  issue: '!touch forbidden'\nhttp_unix_socket: /never/use\n",
    )
    .unwrap();
    std::fs::set_permissions(
        config.join("hosts.yml"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let record = env.home.path().join("read-argv");
    std::fs::write(
        env.gh(),
        format!(
            r#"#!/bin/sh
[ "$GH_HOST" = github.com ] || exit 21
[ "$GH_TOKEN" = fixture-token ] || exit 22
[ -z "$GH_ENTERPRISE_TOKEN" ] || exit 23
# macOS /tmp aliases can spell the same directory differently.
[ "$HOME" -ef "$PWD" ] || exit 24
[ "$GH_CONFIG_DIR" -ef "$PWD" ] || exit 25
[ -S "$GH_CONFIG_DIR/http.sock" ] || exit 26
# The authenticated PATH need not include /bin, where macOS installs cat.
[ "$(/bin/cat "$GH_CONFIG_DIR/config.yml")" = "http_unix_socket: $GH_CONFIG_DIR/http.sock" ] || exit 28
[ -z "$GH_REPO" ] || exit 27
printf '%s\n' "$@" > '{}'
echo 'issue 1'
echo '{}' >&2
"#,
            record.display(),
            CANARY
        ),
    )
    .unwrap();
    let mut gate = Gate {
        allow: false,
        requests: vec![],
    };
    let caveats = Caveats {
        net: Scope::only(["github.com".into(), "api.github.com".into()]),
        ..read_only(&[repo.path(), config.as_path()])
    };
    let (out, terminal) =
        dispatch_run_command_with_gate(repo.path(), "gh issue view 1", &caveats, Some(&mut gate));
    assert!(out.contains("issue 1"), "{out}");
    assert!(gate.requests.is_empty());
    assert!(!out.contains(CANARY) && !terminal.contains(CANARY));
    assert_eq!(
        std::fs::read_to_string(&record).unwrap(),
        "issue\nview\n1\n--repo\ngithub.com/o/r\n"
    );
    let (out, _) = dispatch_run_command_with_gate(
        repo.path(),
        "gh pr list --head feat/publish --state all",
        &caveats,
        Some(&mut gate),
    );
    assert!(out.contains("issue 1"), "{out}");
    assert_eq!(
        std::fs::read_to_string(&record).unwrap(),
        "pr\nlist\n--head\nfeat/publish\n--state\nall\n--repo\ngithub.com/o/r\n"
    );
    // #3857: ground the dispatch probe's argv boundaries on a real child.
    for (query, expected) in [
        (
            "gh issue list -m 'Release 4' --search 'bug in:title'",
            "issue\nlist\n--milestone\nRelease 4\n--search\nbug in:title\n--repo\ngithub.com/o/r\n",
        ),
        (
            "gh search issues 'table border' --repo o/r --state open",
            "search\nissues\ntable border\n--state\nopen\n--repo\no/r\n",
        ),
    ] {
        let (result, _) =
            dispatch_run_command_with_gate(repo.path(), query, &caveats, Some(&mut gate));
        assert!(result.contains("issue 1"), "{result}");
        assert_eq!(std::fs::read_to_string(&record).unwrap(), expected);
    }
    std::fs::remove_file(&record).unwrap();
    let (out, _) = dispatch_run_command_with_gate(
        repo.path(),
        "gh issue view 1 -R otherhost/o/r",
        &caveats,
        Some(&mut gate),
    );
    assert!(out.contains("refused"), "{out}");
    assert_eq!(gate.requests.len(), 1);
    assert_eq!(gate.requests[0].target, "otherhost");
    assert!(!record.exists(), "denied destination must not spawn gh");
    std::fs::write(
        env.gh(),
        format!(
            "#!/bin/sh\nprintf executed > '{}'\necho '{CANARY}' >&2\nexit 7\n",
            record.display()
        ),
    )
    .unwrap();
    let (out, terminal) = dispatch_run_command_with_gate(
        repo.path(),
        "gh issue view 1 -R o/r",
        &caveats,
        Some(&mut gate),
    );
    assert!(out.contains("refused"), "{out}");
    assert!(!out.contains(CANARY) && !terminal.contains(CANARY));
    assert_eq!(std::fs::read_to_string(&record).unwrap(), "executed");
    std::fs::remove_file(&record).unwrap();
    for code in [1, 8] {
        std::fs::write(
            env.gh(),
            format!(
            "#!/bin/sh\nprintf 'build pending\\nlint failed\\n'\necho '{CANARY}' >&2\nexit {code}\n"
        ),
        )
        .unwrap();
        for (wrapper, expected) in [
            ("", "build pending\nlint failed".to_string()),
            ("; echo status=$?", format!("status={code}")),
            (
                " | head -1; echo status=$?",
                "build pending\nstatus=0".into(),
            ),
        ] {
            let (out, terminal) = dispatch_run_command_with_gate(
                repo.path(),
                &format!("gh pr checks 1 -R o/r{wrapper}"),
                &caveats,
                Some(&mut gate),
            );
            assert!(out.contains(&expected), "{out}");
            assert!(out.contains(&format!("(exit {code})")), "{out}");
            assert!(!out.contains(CANARY) && !terminal.contains(CANARY));
            assert!(!out.contains("credentials"), "{out}");
        }
    }
    // Restore a marker-writing child before the writable-executable refusal.
    std::fs::write(
        env.gh(),
        format!("#!/bin/sh\nprintf executed > '{}'\n", record.display()),
    )
    .unwrap();
    // Resolver sees a real executable in a model-writable directory and refuses.
    let caveats = Caveats {
        fs_write: Scope::only([env.bin.path().to_string_lossy().into_owned()]),
        ..caveats
    };
    let (out, _) = dispatch_run_command_with_gate(
        repo.path(),
        "gh issue view 1 -R o/r",
        &caveats,
        Some(&mut gate),
    );
    assert!(out.contains("refused"), "{out}");
    assert!(!record.exists(), "writable gh must not execute");
}
