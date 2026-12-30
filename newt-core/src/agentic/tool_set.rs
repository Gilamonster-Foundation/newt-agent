//! #2959: the one derivation of the tool set a request carries, shared by the
//! four wire loops and the TUI `/context request` preview so they cannot
//! disagree. Pure over borrowed inputs: no store, sink or client in scope.

use super::tools::{
    effective_disposition, filter_advertised_tools, filter_tools_for_disposition,
    merged_tool_definitions, select_exposed, select_openai_compatible_tools, ExposureSettings,
    HiddenTools,
};
use super::{smart_harness, McpTools, PromptDisposition};
use serde_json::Value;

/// Which optional tools the session offers. The loops derive each flag from
/// the presence of the collaborator behind it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Advertise<'a> {
    pub save_note: bool,
    pub recall: bool,
    pub memory_fetch: bool,
    /// `Some` advertises the embedded `git` tool, scoped to this read scope.
    pub git_read_scope: Option<&'a newt_policy::caveats::Scope<String>>,
    pub scratchpad: bool,
    pub code_search: bool,
    pub experiential: bool,
    pub scheduled: bool,
    pub devops: bool,
    pub herdr: bool,
    pub herding: bool,
    pub operating_mode: bool,
    pub plan_mode: bool,
    pub plan_mode_active: bool,
}

pub struct ToolSetInputs<'a> {
    pub mcp: &'a dyn McpTools,
    pub advertise: Advertise<'a>,
    pub command_budget: crate::RunCommandBudget,
    pub shell_dialect: &'a str,
    pub persona_tools: Option<&'a [String]>,
    pub smart_harness: Option<&'a smart_harness::SmartHarness>,
    pub disposition: PromptDisposition,
    pub exposure: &'a ExposureSettings,
    pub exposure_budget_tokens: Option<usize>,
    pub estimation: crate::tokens::TokenEstimation,
    /// The OpenAI-compatible function envelope applies (Chat Completions and
    /// Responses wires, not Ollama or Anthropic).
    pub openai_compatible: bool,
}

/// The exposed catalog plus the schemas held back for promotion.
pub(crate) fn derive_tool_set(i: &ToolSetInputs<'_>) -> (Value, HiddenTools) {
    derive_catalog(i, None)
}

fn derive_catalog(
    i: &ToolSetInputs<'_>,
    admitted: Option<&smart_harness::AdjudicationSettings>,
) -> (Value, HiddenTools) {
    let smart = i
        .smart_harness
        .map(smart_harness::SmartHarness::settings)
        .or(admitted);
    let a = &i.advertise;
    let mut tools = merged_tool_definitions(
        i.mcp,
        a.save_note,
        a.recall,
        a.memory_fetch,
        a.git_read_scope,
        a.scratchpad,
        a.code_search,
        a.experiential,
        a.scheduled,
        super::operating_mode::ModeTools {
            auto: a.operating_mode,
            devops: a.devops,
            herdr: a.herdr,
            herding: a.herding,
        },
        a.plan_mode,
        a.plan_mode_active,
        i.command_budget,
        i.shell_dialect,
    );
    i.exposure.add_user_tools(&mut tools);
    // Persona preferences rank tools; dispatch still authorizes separately.
    let tools = filter_advertised_tools(tools, i.persona_tools);
    // The dispatcher judges calls under the same disposition (#3384).
    let tools = filter_tools_for_disposition(
        smart_harness::advertise(tools, smart),
        effective_disposition(i.disposition, a.plan_mode_active),
    );
    // #TEC Pass 1: clip to the operator's filters and the live budget.
    let (tools, hidden) = select_exposed(
        tools,
        i.exposure,
        i.exposure_budget_tokens,
        &std::collections::BTreeSet::new(),
        i.estimation,
    );
    if i.openai_compatible {
        let tools = select_openai_compatible_tools(tools, &hidden);
        (tools, hidden)
    } else {
        (tools, hidden)
    }
}

/// What the next request would advertise, for previews.
pub fn exposed_tool_set(i: &ToolSetInputs<'_>) -> Value {
    derive_tool_set(i).0
}

/// Preview the admitted settings without opening a SmartHarness conversation.
pub fn preview_tool_set(
    i: &ToolSetInputs<'_>,
    admitted: Option<&smart_harness::AdjudicationSettings>,
) -> Value {
    derive_catalog(i, admitted).0
}

#[cfg(test)]
mod member_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agentic::tools::{tool_allowed, SHOWN_THOUGH_REFUSED_IN_PLAN};
    use crate::agentic::{estimate_value_tokens, NoMcp};

    /// Every optional tool on, so the catalog is the richest one a session
    /// can be handed.
    fn advertise(plan_mode_active: bool) -> Advertise<'static> {
        Advertise {
            save_note: true,
            recall: true,
            memory_fetch: true,
            git_read_scope: None,
            scratchpad: true,
            code_search: true,
            experiential: true,
            scheduled: true,
            devops: true,
            herdr: true,
            herding: true,
            operating_mode: true,
            plan_mode: true,
            plan_mode_active,
        }
    }

    fn derive(disposition: PromptDisposition, plan_mode_active: bool) -> Value {
        let exposure = ExposureSettings::default();
        derive_tool_set(&ToolSetInputs {
            mcp: &NoMcp,
            advertise: advertise(plan_mode_active),
            command_budget: Default::default(),
            shell_dialect: "",
            persona_tools: None,
            smart_harness: None,
            disposition,
            exposure: &exposure,
            exposure_budget_tokens: None,
            estimation: Default::default(),
            openai_compatible: false,
        })
        .0
    }

    fn names(tools: &Value) -> Vec<String> {
        tools
            .as_array()
            .expect("a catalog is an array")
            .iter()
            .filter_map(|def| def["function"]["name"].as_str().map(str::to_owned))
            .collect()
    }

    /// #3384: while the model-entered plan phase is active the dispatcher
    /// refuses with the Plan predicate, so the catalog must be cut by the same
    /// predicate. It was cut by the turn's own disposition (Act), which left
    /// `edit_file` and `run_command` on the wire to be refused one by one.
    #[test]
    fn plan_phase_catalog_holds_only_what_the_plan_predicate_allows() {
        for turn in [
            PromptDisposition::Act,
            PromptDisposition::Explain,
            PromptDisposition::Research,
            PromptDisposition::Plan,
        ] {
            let catalog = names(&derive(turn, true));
            assert!(!catalog.is_empty(), "{turn:?}: empty plan catalog");
            let everything = names(&derive(PromptDisposition::Act, false));
            for name in &everything {
                assert_eq!(
                    catalog.contains(name),
                    tool_allowed(PromptDisposition::Plan, name)
                        || SHOWN_THOUGH_REFUSED_IN_PLAN.contains(&name.as_str()),
                    "{turn:?}: `{name}` in the plan-phase catalog must match the predicate"
                );
            }
            for name in &catalog {
                assert!(
                    tool_allowed(PromptDisposition::Plan, name)
                        || SHOWN_THOUGH_REFUSED_IN_PLAN.contains(&name.as_str()),
                    "{name}"
                );
            }
            assert!(catalog.iter().any(|n| n == "update_plan"));
        }
    }

    /// #3384: the planner's first instinct is the shell. Shown, its call is
    /// refused with a readable sentence that steers it; hidden, a 35B planner
    /// looped 55 rounds. So `run_command` is on the plan catalog, and it is
    /// the only tool the Plan predicate refuses that is.
    #[test]
    fn plan_catalog_shows_the_shell_and_no_other_refused_tool() {
        let catalog = names(&derive(PromptDisposition::Act, true));
        assert!(catalog.iter().any(|n| n == "run_command"), "{catalog:?}");
        let everything = names(&derive(PromptDisposition::Act, false));
        let shown_though_refused: Vec<&String> = everything
            .iter()
            .filter(|n| catalog.contains(n) && !tool_allowed(PromptDisposition::Plan, n))
            .collect();
        assert_eq!(shown_though_refused, ["run_command"]);
    }

    /// The one shown-though-refused entry is data, and it cannot grow by
    /// accident: adding a second tool means editing this assertion and giving
    /// the reason.
    #[test]
    fn the_shown_though_refused_list_is_exactly_the_shell() {
        // `run_command`: the model's first instinct for inspecting a repo.
        // Hidden, it never saw a refusal and looped to the round cap.
        assert_eq!(SHOWN_THOUGH_REFUSED_IN_PLAN, ["run_command"]);
    }

    /// An Ask turn stays Ask under an active plan phase: the dispatcher's own
    /// rule, so the catalog mirrors it instead of widening to the Plan set.
    #[test]
    fn an_ask_turn_stays_ask_under_an_active_plan_phase() {
        assert!(names(&derive(PromptDisposition::Ask, true)).is_empty());
    }

    /// #3440: the head of a turn says "record durable facts with state_set",
    /// and a Plan turn's catalog carried `state_get` alone. A 35B planner then
    /// called the reader 40 times on invented keys. Every turn that reaches
    /// the model carries each tool its head names, and any turn carries the
    /// state reader exactly when it carries the two writers.
    #[test]
    fn a_turn_carries_the_tools_its_head_names_and_the_state_tools_together() {
        let store = crate::agentic::scratchpad::SessionScratchpadStore::default();
        let head = crate::agentic::working_memory_head(Some(&store), true).expect("both hints");
        let everything = names(&derive(PromptDisposition::Act, false));
        let named: Vec<&str> = head
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|word| everything.iter().any(|n| n == word))
            .collect();
        assert!(named.contains(&"state_set"), "{named:?}");
        for turn in [
            PromptDisposition::Act,
            PromptDisposition::Explain,
            PromptDisposition::Research,
            PromptDisposition::Plan,
            PromptDisposition::Ask,
        ] {
            for plan_phase in [false, true] {
                let catalog = names(&derive(turn, plan_phase));
                let carries = |tool: &str| catalog.iter().any(|n| n == tool);
                let at = format!("{turn:?}, plan phase {plan_phase}");
                for writer in ["state_set", "state_clear"] {
                    assert_eq!(carries(writer), carries("state_get"), "{at}: `{writer}`");
                }
                // An Ask turn ends before any model request: it has no head.
                for tool in named.iter().filter(|_| turn != PromptDisposition::Ask) {
                    assert!(carries(tool), "{at}: the head names `{tool}`");
                }
            }
        }
    }

    /// Outside a plan phase an Act catalog is unchanged by this rule.
    #[test]
    fn act_catalog_is_not_narrowed_without_a_plan_phase() {
        let act = names(&derive(PromptDisposition::Act, false));
        for tool in ["edit_file", "write_file", "run_command"] {
            assert!(act.iter().any(|n| n == tool), "{tool} missing from Act");
        }
    }

    /// #3384: the cost of the planner's catalog beside the default one, in
    /// the same bytes and estimated tokens the exposure controller counts.
    #[test]
    fn print_default_and_plan_catalog_size() {
        let est = crate::tokens::TokenEstimation::default();
        let line = |label: &str, tools: &Value| {
            let bytes = serde_json::to_string(tools).unwrap().len();
            println!(
                "{label} tool schema: {} tools, {bytes} bytes, {} estimated tokens",
                names(tools).len(),
                estimate_value_tokens(tools, est)
            );
        };
        // The tools a typical session offers: memory, the plan ledger and the
        // plan-mode pair, without the rarer opt-in surfaces.
        let typical = |plan_mode_active| {
            let exposure = ExposureSettings::default();
            derive_tool_set(&ToolSetInputs {
                mcp: &NoMcp,
                advertise: Advertise {
                    save_note: true,
                    recall: true,
                    memory_fetch: true,
                    scheduled: true,
                    plan_mode: true,
                    plan_mode_active,
                    ..Advertise::default()
                },
                command_budget: Default::default(),
                shell_dialect: "",
                persona_tools: None,
                smart_harness: None,
                disposition: PromptDisposition::Act,
                exposure: &exposure,
                exposure_budget_tokens: None,
                estimation: est,
                openai_compatible: false,
            })
            .0
        };
        let (default, plan) = (typical(false), typical(true));
        line("default", &default);
        line("plan-mode", &plan);
        assert!(names(&plan).len() < names(&default).len());
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:42 EST | Date: 2026-12-27
