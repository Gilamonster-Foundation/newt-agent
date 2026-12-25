//! One precise edit and the test that must detect it in the disposable copy.

pub struct Mutation {
    pub defect: &'static str,
    pub file: &'static str,
    pub from: &'static str,
    pub to: &'static str,
    pub expect_red: &'static str,
}

pub const MUTATIONS: &[Mutation] = &[
    Mutation {
        defect: "one extra call at the limit",
        file: "newt-policy/src/caveats.rs",
        from: "used_so_far < *n",
        to: "used_so_far <= *n",
        expect_red: "count_bound_permits_one_more",
    },
    Mutation {
        defect: "forget intermediate path components",
        file: "newt-policy/src/caveats.rs",
        from: "if has_ascent {",
        to: "if false && has_ascent {",
        expect_red: "filesystem_predicates_agree_with_the_interactive_gate",
    },
    Mutation {
        defect: "pass an unenforceable host list to a child",
        file: "newt-policy/src/caveats.rs",
        from: "Scope::Only(set) if !set.is_empty() => Scope::none(),",
        to: "Scope::Only(set) if !set.is_empty() => net.clone(),",
        expect_red: "spawn_net_scope_narrows_a_nonempty_host_list_to_none",
    },
    Mutation {
        defect: "allow empty host labels",
        file: "newt-policy/src/caveats.rs",
        from: "!label.is_empty() && label.chars().all",
        to: "label.chars().all",
        expect_red: "parse_net_host_accepts_bare_hosts_only",
    },
    Mutation {
        defect: "give a read-only session a workspace write",
        file: "newt-policy/src/caveats.rs",
        from: "set.iter().cloned().chain(write_grants.iter().cloned())",
        to: "set.iter().cloned().chain(std::iter::once(workspace.to_string())).chain(write_grants.iter().cloned())",
        expect_red: "lock_fs_to_workspace_preserves_a_readonly_write_fence",
    },
    Mutation {
        defect: "match commands by basename",
        file: "newt-policy/src/caveats.rs",
        from: "self.exec.permits(&cmd.to_string())",
        to: "self.exec.permits(&cmd.rsplit('/').next().unwrap_or(cmd).to_string())",
        expect_red: "permits_exec_stays_exact_never_basename_ace_guard",
    },
    Mutation {
        defect: "transpose read and write grants",
        file: "newt-core/src/ocap_store.rs",
        from: "if entry.write {",
        to: "if !entry.write {",
        expect_red: "approved_grants_lists_approve_entries_and_never_the_narrowing_verdicts",
    },
    Mutation {
        defect: "ignore the access mode of a stored approval",
        file: "newt-core/src/ocap_store.rs",
        from: "approve.fs.retain(|entry| entry.write);",
        to: "approve.fs.retain(|_| true);",
        expect_red: "signed_readonly_fs_approval_does_not_cover_a_write_request",
    },
    Mutation {
        defect: "emit a pipe as a column separator",
        file: "newt-core/src/markup/table.rs",
        from: "'|' => out.push_str(\"\\\\|\"),",
        to: "'|' => out.push('|'),",
        expect_red: "a_pipe_in_a_cell_cannot_break_the_row",
    },
    Mutation {
        defect: "preserve an embedded row break",
        file: "newt-core/src/markup/table.rs",
        from: "'\\n' | '\\r' => out.push(' '),",
        to: "'\\n' | '\\r' => out.push(c),",
        expect_red: "a_newline_in_a_cell_cannot_break_the_table",
    },
];

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:48 EST | Date: 2026-12-25
