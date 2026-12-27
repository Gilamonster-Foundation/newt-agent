//! Estimate the space built-in tools need before a session starts.
use crate::headless::HeadlessArgs;
use newt_core::agentic::tool_set::{exposed_tool_set, Advertise, ToolSetInputs};
use newt_core::agentic::{initial_context_input_budget, PromptDisposition};
use newt_core::{Config, ExposureSettings, NoMcp, TurnDriverConfig};

/// Reserve at least half of a declared input budget for the instructions,
/// user prompt and results. Use the catalog builder so a schema edit or an
/// operator filter changes the estimate too.
fn crowded_catalog(config: &Config, input: u32) -> Option<usize> {
    let estimation = config
        .context
        .as_ref()
        .map(|c| c.estimation)
        .unwrap_or_default();
    let tools = exposed_tool_set(&ToolSetInputs {
        mcp: &NoMcp,
        advertise: Advertise::default(),
        command_budget: Default::default(),
        shell_dialect: "",
        persona_tools: None,
        smart_harness: None,
        disposition: PromptDisposition::Act,
        exposure: &ExposureSettings::from(config.tool_exposure()),
        exposure_budget_tokens: Some(input as usize),
        estimation,
        openai_compatible: false,
    });
    let tokens = estimation.tokens_for_chars(tools.to_string().chars().count());
    (tokens > input as usize / 2).then_some(tokens)
}

/// Only an ordinary headless run with untouched defaults can select the compact
/// prompt and tool preset together. Leave member contracts and explicit choices
/// intact, even when their full request will need a larger window.
pub(super) fn fit_defaults(
    config: &Config,
    args: &HeadlessArgs,
    driver: &mut TurnDriverConfig,
    cognition: Option<newt_core::role_profile::Cognition>,
) -> Option<Config> {
    let window = args.context_window?;
    if args.member
        || args.member_tools.is_some()
        || args.scratchpad_state.is_some()
        || driver.smart_harness.is_some()
    {
        return None;
    }
    let input = initial_context_input_budget(
        driver.kind,
        driver.openai_api,
        Some(window),
        driver.input_ceiling_pct,
        cognition,
        driver.output_allowance,
        driver.chat_completions_capability,
        driver.reasoning_replay_scope,
        driver.max_ok_input,
        driver.safe_context,
    )?;
    let schemas = crowded_catalog(config, input);
    if config.tool_exposure.is_some()
        || config.prompt.is_some()
        || args.prompt_preset.is_some()
        || driver.exposure.verbatim_system
    {
        if let Some(schemas) = schemas {
            eprintln!("newt: tool schemas need about {schemas} of {input} input tokens. Keeping the configured prompt and tools.");
        }
        return None;
    }
    // Keep ordinary large-window reads at their configured page size. The
    // turn-local spill store has a smaller page cap and is useful only when
    // one tool can consume over half the budget or the catalog is crowded.
    let max_output = config.max_output_tokens();
    driver.exposure.windowed_headless =
        schemas.is_some() || max_output == 0 || max_output > input as usize / 2;
    let schemas = schemas?;
    driver.exposure.profile = newt_core::ExposureProfile::Auto;
    let mut fitted = config.clone();
    // Preserve the active-prompt card for tools the model can discover.
    let prompt = fitted.prompt.get_or_insert_with(Default::default);
    prompt.preset = Some("pi".into());
    prompt
        .components
        .get_or_insert_with(Default::default)
        .on
        .push("card".into());
    eprintln!("newt: tool schemas need about {schemas} of {input} input tokens. Starting with the pi prompt, four tools and tool_search. Set [tool_exposure] to choose your own tools.");
    Some(fitted)
}

/// Chat startup and doctor know the configured window before a task arrives.
pub(crate) fn configured_warning(config: &Config) -> Option<String> {
    let window = newt_tui::num_ctx(config)?;
    let context = config.context.clone().unwrap_or_default();
    let input = newt_core::config::input_percentage_ceiling(window, context.input_ceiling_pct);
    let schemas = crowded_catalog(config, input)?;
    Some(format!(
        "Tool schemas need about {schemas} of {input} input tokens at num_ctx = {window}. Choose fewer tools in [tool_exposure] or increase the window."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doctor_accounts_for_explicit_tool_selection_and_window_size() {
        let mut config = Config::default();
        assert!(configured_warning(&config).is_none());
        config.tui.get_or_insert_with(Default::default).num_ctx = Some(65536);
        assert!(configured_warning(&config).is_none());
        config.tui.as_mut().unwrap().num_ctx = Some(4096);
        assert!(configured_warning(&config)
            .unwrap()
            .contains("num_ctx = 4096"));
        config.tool_exposure = Some(newt_core::ToolExposureConfig {
            allow_list: Some(vec!["read_file".into()]),
            ..Default::default()
        });
        assert!(configured_warning(&config).is_none());
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:02 EST | Date: 2026-12-25
