//! Estimate the space built-in tools need before a session starts.
use crate::headless::HeadlessArgs;
use newt_core::agentic::tool_set::{exposed_tool_set, Advertise, ToolSetInputs};
use newt_core::agentic::{initial_context_input_budget, PromptDisposition};
use newt_core::{Config, ExposureSettings, NoMcp, TurnDriverConfig};

/// Reserve at least half of a declared input budget for the instructions,
/// user prompt and results.
fn crowded_catalog(config: &Config, input: u32) -> Option<usize> {
    let tokens = catalog_tokens(config, input);
    (tokens > input as usize / 2).then_some(tokens)
}

/// Estimated tokens of the built-in tool schemas at this input budget. Use the
/// catalog builder so a schema edit or an operator filter changes the estimate
/// too.
fn catalog_tokens(config: &Config, input: u32) -> usize {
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
    estimation.tokens_for_chars(tools.to_string().chars().count())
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

/// What a first request holds before any task text: the system prompt and the
/// tool schemas. A window whose input budget is under it can start no task
/// (#3716).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Floor {
    /// Estimated tokens of the assembled system prompt.
    pub(crate) prompt: usize,
    /// Estimated tokens of the advertised tool schemas.
    pub(crate) schemas: usize,
}

impl Floor {
    /// Input tokens the floor takes.
    pub(crate) fn input(self) -> usize {
        self.prompt + self.schemas
    }

    /// The smallest `num_ctx` whose input budget holds the floor.
    pub(crate) fn window(self, input_ceiling_pct: u32) -> u64 {
        let pct = u64::from(newt_core::config::normalize_input_ceiling_pct(
            input_ceiling_pct,
        ));
        (self.input() as u64 * 100).div_ceil(pct)
    }
}

/// The doctor's line for `floor` at a configured `window`, and whether the
/// window is under the floor.
pub(crate) fn floor_line(floor: Floor, window: u32, input_ceiling_pct: u32) -> (String, bool) {
    let input = newt_core::config::input_percentage_ceiling(window, input_ceiling_pct) as usize;
    let Floor { prompt, schemas } = floor;
    let need = floor.input();
    if need > input {
        let least = floor.window(input_ceiling_pct);
        (
            format!(
                "FINDING: num_ctx = {window} is under the request floor. The system prompt (about {prompt} tokens) and the tool schemas (about {schemas}) need about {need} input tokens, and this window gives {input}. Set num_ctx to at least {least}, or choose fewer tools in [tool_exposure]."
            ),
            true,
        )
    } else {
        (
            format!(
                "Request floor: about {need} of {input} input tokens at num_ctx = {window} (system prompt about {prompt}, tool schemas about {schemas})."
            ),
            false,
        )
    }
}

/// Measure the floor for this configuration in `workspace`: the prompt a
/// headless run would send to the selected backend's model, and the built-in
/// tool schemas. `None` without a configured window or a selected backend
/// with a model. It is a lower bound: a profile that adds the knowledge base
/// and any MCP tools make the real request larger.
pub(crate) async fn floor(config: &Config, workspace: &str) -> Option<(Floor, u32, u32)> {
    let window = newt_tui::num_ctx(config)?;
    let backend = config.select_configured_backend()?;
    let model = backend.effective_model()?;
    let context = config.context.clone().unwrap_or_default();
    let pct = context.input_ceiling_pct;
    let input = newt_core::config::input_percentage_ceiling(window, pct);
    let prompt = newt_tui::headless_system_prompt(
        workspace,
        config,
        false,
        &newt_tui::HeadlessRoute {
            kind: backend.kind.unwrap_or(newt_core::BackendKind::Openai),
            backend_name: &backend.name,
            serving: backend.serving,
            model,
            served_window: Some(window),
        },
        None,
    )
    .await;
    let floor = Floor {
        prompt: context.estimation.tokens_for_chars(prompt.chars().count()),
        schemas: catalog_tokens(config, input),
    };
    Some((floor, window, pct))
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

/// The one warning chat startup prints about the configured window (#3716).
/// Under the request floor no task can start, so that finding comes first and
/// names the window that is needed. Otherwise the crowded tool list, if any.
pub(crate) async fn startup_warning(config: &Config, workspace: &str) -> Option<String> {
    if let Some((floor, window, pct)) = floor(config, workspace).await {
        let (line, under) = floor_line(floor, window, pct);
        if under {
            return Some(line.trim_start_matches("FINDING: ").to_string());
        }
    }
    configured_warning(config)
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

    /// #3716: under roughly an 8k window no task can start, and the floor was
    /// only found by hitting it. The doctor names the window that is needed.
    #[test]
    fn the_floor_names_the_smallest_window_that_holds_it() {
        let floor = Floor {
            prompt: 2_600,
            schemas: 3_072,
        };
        assert_eq!(floor.input(), 5_672);
        // 80% of 7090 is 5672. One token less of window does not hold it.
        assert_eq!(floor.window(80), 7_090);
        for (window, under) in [
            (4_096, true),
            (7_089, true),
            (7_090, false),
            (65_536, false),
        ] {
            let (line, is_under) = floor_line(floor, window, 80);
            assert_eq!(is_under, under, "{window}: {line}");
            assert!(line.contains(&format!("num_ctx = {window}")), "{line}");
            assert!(line.contains("5672"), "{line}");
            assert_eq!(line.contains("at least 7090"), under, "{line}");
            assert_eq!(line.starts_with("FINDING:"), under, "{line}");
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:02 EST | Date: 2026-12-25
