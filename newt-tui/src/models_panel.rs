//! **The model picker** — a windowed list you walk with the arrow keys.
//!
//! `/models` printed fifty-two names and asked you to type one back. The list
//! itself was fine; what was missing was any way to ACT on it, so the reply to
//! "which model?" was a second command and an exact spelling.
//!
//! # Why a list and not the dial that already existed
//!
//! `settings_panel` has a `ModelRow` — a `‹ prev / next ›` dial over the same
//! options. That shape is right for a vocabulary of three or four (edit-mode,
//! tenacity) and wrong for fifty-two: reaching the last entry is fifty-one
//! keypresses past a value you cannot see coming. A dial asks "which of these
//! few", a list asks "which of these many", and the served-model list is
//! emphatically the second question.
//!
//! The dial stays where it is. This is not a replacement for it; a settings
//! form with a fifty-row list embedded in it would be a worse settings form.
//!
//! # What is reused
//!
//! All of it. The loop is `panel::drive` (#2024), shared with `/psyche`,
//! `/settings` and `/backends`; the chrome is `config_panel::render_panel`,
//! which renders whatever slice it is handed; the cursor-and-window
//! arithmetic is `list_cursor`, which exists so the five panels behind it do
//! not each grow their own.
//!
//! Residency comes from the backend probe. Router actions run between panel
//! visits, outside the draw/key loop, and the next visit re-reads server state.

use crate::commands::model::ModelScope;
use crate::config_panel::{render_panel_with_styles, status_line, ModelChoice, RowView};
use crate::list_cursor::ListCursor;
use crate::panel::{Flow, Key, Screen};
use newt_core::backend_probe::footprint::{self, FootprintReport, FootprintView, LoadPlan};

type Provider<'a> = (&'a str, &'a std::path::Path, &'a newt_core::Caveats);

pub(crate) struct Pick {
    pub name: String,
    pub scope: ModelScope,
    served: Vec<String>,
}

/// What the operator did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Enter on a row: switch to this model.
    Chose(String, ModelScope),
    /// Esc, or Enter on the model already active.
    Cancelled,
    Manage(Action, String),
    Refresh,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    Load(Vec<String>),
    Unload,
    LoadOnly(Vec<String>),
}

/// The same decision is made when drawing up the proposal and again with
/// fresh measurements immediately before the first router mutation.
fn load_action(
    report: Option<&FootprintReport>,
    name: &str,
    only: bool,
    mut others: Vec<String>,
) -> anyhow::Result<Action> {
    others.sort();
    let evict = match report.map(|r| r.plan(name)) {
        Some(LoadPlan::TooBig) => anyhow::bail!("too big for router (solo mode)"),
        Some(LoadPlan::Unavailable) => anyhow::bail!("fit unknown — refresh before loading"),
        Some(LoadPlan::AlreadyLoaded) if !only => anyhow::bail!("already loaded"),
        Some(LoadPlan::Evict(ids) | LoadPlan::AloneOnly(ids)) => ids,
        None if !only && !others.is_empty() => {
            anyhow::bail!("rough sizes — unload first or use x for load only")
        }
        _ => Vec::new(),
    };
    Ok(if only {
        Action::LoadOnly(others)
    } else {
        Action::Load(evict)
    })
}

pub(crate) struct ModelsPanel {
    models: Vec<ModelChoice>,
    active: String,
    cursor: ListCursor,
    footprints: Option<FootprintView>,
    groups: Option<ListCursor>,
    chose: Option<String>,
    scoped: bool,
    scope: ModelScope,
    management: bool,
    action: Option<Action>,
    confirm: Option<Action>,
    review: ListCursor,
    refresh: bool,
    status: String,
}

/// Body rows the picker shows at once.
///
/// Nine, not "as many as fit": `panel::drive` takes a fixed inline height, and
/// a panel that claimed the whole terminal would push the conversation out of
/// view to answer a question about it. Nine is enough to see a neighbourhood
/// and short enough to leave the transcript legible behind it.
const VISIBLE: usize = 9;

/// Bare model commands share the picker; arguments retain text dispatch.
pub(crate) fn requested(tokens: &[&str]) -> bool {
    matches!(tokens, ["model"] | ["models"])
}

/// Two border rows, the header, and the hint line, on top of the body.
pub(crate) fn panel_height() -> u16 {
    u16::try_from(VISIBLE + 4).unwrap_or(u16::MAX)
}

impl ModelsPanel {
    pub(crate) fn new(models: Vec<ModelChoice>, active: String) -> Self {
        // Open ON the active model rather than at the top. The question a
        // picker answers is "what else", and that is asked from where you are.
        let at = models
            .iter()
            .position(|m| m.name == active)
            .unwrap_or_default();
        Self {
            cursor: ListCursor::new(models.len(), VISIBLE, at),
            footprints: None,
            groups: None,
            models,
            active,
            chose: None,
            scoped: true,
            scope: ModelScope::Project,
            management: false,
            action: None,
            confirm: None,
            review: ListCursor::new(0, VISIBLE, 0),
            refresh: false,
            status: String::new(),
        }
    }

    fn from_footprints(mut view: FootprintView, active: String) -> Self {
        let row = |id: &str, state: &str| ModelChoice {
            name: id.into(),
            tag: format!("[{state}]"),
        };
        let mut panel = match &mut view {
            FootprintView::Provider { report, .. } => {
                report.models.sort_by_key(|m| m.status != "loaded");
                report
                    .groups
                    .sort_by(|a, b| b.total_gib.total_cmp(&a.total_gib));
                Self::new(
                    report
                        .models
                        .iter()
                        .map(|m| row(&m.id, &m.status))
                        .collect(),
                    active,
                )
            }
            FootprintView::Rough { models, warning } => {
                models.sort_by_key(|m| m.state != "loaded");
                let mut panel = Self::new(
                    models.iter().map(|m| row(&m.id, &m.state)).collect(),
                    active,
                );
                panel.status = warning.take().unwrap_or_default();
                panel
            }
        };
        panel.footprints = Some(view);
        panel
    }

    fn report(&self) -> Option<&FootprintReport> {
        match &self.footprints {
            Some(FootprintView::Provider { report, .. }) => Some(report),
            _ => None,
        }
    }

    fn partners(&self) -> String {
        let Some(report) = self.report() else {
            return String::new();
        };
        let Some(target) = report.models.get(self.cursor.at()) else {
            return String::new();
        };
        let names: Vec<_> = report.partners(target).collect();
        format!(
            "Fits with {} ({}): {}",
            target.id,
            names.len(),
            names.join(", ")
        )
    }

    /// The visible window, as rows the shared renderer understands.
    fn window(&self) -> Vec<RowView> {
        if let (Some(cursor), Some(report)) = (self.groups, self.report()) {
            return report
                .groups
                .iter()
                .enumerate()
                .skip(cursor.top())
                .take(VISIBLE)
                .map(|(i, group)| {
                    let slots = if group.allowed_now && group.models.len() <= report.models_max {
                        String::new()
                    } else {
                        format!(" · needs models-max {}", group.models.len())
                    };
                    RowView {
                        label: "",
                        value: group.models.join(" + "),
                        provenance: format!("{:.1} GiB free{slots}", group.headroom_gib),
                        selected: i == cursor.at(),
                        editable: false,
                    }
                })
                .collect();
        }
        self.models
            .iter()
            .enumerate()
            .skip(self.cursor.top())
            .take(VISIBLE)
            .map(|(i, model)| RowView {
                label: "",
                value: model.name.clone(),
                // Session selection and server residency are independent:
                // an active session may refer to an unloaded model.
                provenance: match &self.footprints {
                    Some(FootprintView::Provider { report, .. }) => {
                        let [size, tier, ctx, kv, fit] = report.columns(&report.models[i]);
                        format!("{size}  {tier}  ctx {ctx}  KV {kv}  {fit}")
                    }
                    Some(FootprintView::Rough { models, .. }) => models[i].columns(),
                    None if model.tag == "[loaded]" => " [loaded]".into(),
                    None => String::new(),
                },
                selected: i == self.cursor.at(),
                editable: false,
            })
            .collect()
    }

    fn row_style(&self, row: &RowView) -> (ratatui::style::Style, ratatui::style::Style) {
        use crate::theme::{style, Role};
        use ratatui::style::Style;
        let value = if row.value == self.active {
            style(Role::ActiveModel)
        } else {
            Style::default()
        };
        let badge = if row.provenance.contains("[loaded]") {
            style(Role::LoadedModel)
        } else {
            Style::default()
        };
        (value, badge)
    }

    fn title(&self) -> String {
        if let Some(report) = self.report() {
            let view = if self.groups.is_some() {
                "groups"
            } else {
                "models"
            };
            return format!(" {view} — {} ", report.summary());
        }
        if self.models.is_empty() {
            " models — none served ".to_string()
        } else {
            format!(
                " models — {} of {} ",
                self.cursor.at() + 1,
                self.models.len()
            )
        }
    }

    pub(crate) fn outcome(self) -> Outcome {
        if self.refresh {
            return Outcome::Refresh;
        }
        if let (Some(action), Some(name)) = (self.action, self.chose.as_ref()) {
            return Outcome::Manage(action, name.clone());
        }
        match self.chose {
            // Enter on the model already running is a no-op, not a switch. It
            // would otherwise tear down and redial the session to arrive
            // exactly where it started.
            Some(name) if name != self.active || self.scope == ModelScope::Backend => {
                Outcome::Chose(name, self.scope)
            }
            _ => Outcome::Cancelled,
        }
    }
}

impl Screen for ModelsPanel {
    fn draw(&self, frame: &mut ratatui::Frame) {
        let mut rows = self.window();
        let pick = if self.scoped {
            "Enter project · t temporary · d backend default"
        } else {
            "Enter use"
        };
        let hint = if let Some(action) = &self.confirm {
            let name = &self.models[self.cursor.at()].name;
            match action {
                Action::LoadOnly(ids) if ids.is_empty() => {
                    format!("Load {name} alone? Enter confirms · Esc back")
                }
                Action::Load(ids) | Action::LoadOnly(ids) => {
                    rows = ids
                        .iter()
                        .enumerate()
                        .map(|(i, id)| RowView {
                            label: "Unload ",
                            value: id.clone(),
                            provenance: String::new(),
                            selected: i == self.review.at(),
                            editable: false,
                        })
                        .collect();
                    format!(
                        "Unload {} then load {name}? Enter confirms · Esc back",
                        ids.len()
                    )
                }
                Action::Unload => format!("Unload {name}? Enter confirms · Esc back"),
            }
        } else if self.groups.is_some() {
            "↑↓ browse groups · g/Esc back".into()
        } else if !self.status.is_empty() {
            format!("{} · {pick} · r refresh · Esc close", self.status)
        } else if self.management || self.report().is_some() {
            let groups = if self.report().is_some() {
                "g groups · "
            } else {
                ""
            };
            let actions = if self.management {
                "l load · u unload · x load only · "
            } else {
                ""
            };
            format!("{pick} · {actions}{groups}r refresh · Esc close")
        } else {
            format!("↑↓ choose · {pick} · r refresh · Esc close")
        };
        if self.report().is_some() && self.groups.is_none() && self.confirm.is_none() {
            rows.push(RowView {
                label: "",
                value: self.partners(),
                provenance: String::new(),
                selected: false,
                editable: false,
            });
        }
        let width = if self.footprints.is_some() && self.groups.is_none() {
            self.models
                .iter()
                .map(|m| m.name.chars().count())
                .max()
                .unwrap_or_default()
                .min(30)
        } else {
            0
        };
        render_panel_with_styles(
            frame,
            &self.title(),
            &rows,
            status_line(&hint),
            0,
            width,
            |row| self.row_style(row),
        );
    }

    fn key(&mut self, key: Key) -> Flow {
        if self.confirm.is_some() {
            return match key {
                Key::Up | Key::Char('k') => {
                    self.review.step(-1);
                    Flow::Stay
                }
                Key::Down | Key::Char('j') => {
                    self.review.step(1);
                    Flow::Stay
                }
                Key::Esc => {
                    self.confirm = None;
                    Flow::Stay
                }
                Key::Enter => {
                    self.chose = Some(self.models[self.cursor.at()].name.clone());
                    self.action = self.confirm.take();
                    Flow::Close(true)
                }
                _ => Flow::Stay,
            };
        }
        self.status.clear();
        if let Some(groups) = self.groups.as_mut() {
            match key {
                Key::Esc | Key::Char('g') => self.groups = None,
                Key::Up | Key::Char('k') => groups.step(-1),
                Key::Down | Key::Char('j') => groups.step(1),
                Key::Ctrl('u') => groups.step(-(groups.page() as isize)),
                Key::Ctrl('d') => groups.step(groups.page() as isize),
                Key::Char('G') => groups.end(),
                _ => {}
            }
            return Flow::Stay;
        }
        let page = self.cursor.page() as isize;
        match key {
            Key::Char('r') => {
                self.refresh = true;
                Flow::Close(true)
            }
            Key::Char(op @ ('l' | 'u' | 'x')) if self.management && !self.models.is_empty() => {
                let name = &self.models[self.cursor.at()].name;
                let action = if op == 'u' {
                    Action::Unload
                } else {
                    let others = self
                        .models
                        .iter()
                        .filter(|m| {
                            m.name != *name
                                && matches!(m.tag.as_str(), "[loaded]" | "[loading]" | "[sleeping]")
                        })
                        .map(|m| m.name.clone())
                        .collect();
                    match load_action(self.report(), name, op == 'x', others) {
                        Ok(action) => action,
                        Err(e) => {
                            self.status = e.to_string();
                            return Flow::Stay;
                        }
                    }
                };
                if let Action::Load(ids) | Action::LoadOnly(ids) = &action {
                    if ids.is_empty() && op == 'l' {
                        self.chose = Some(name.clone());
                        self.action = Some(action);
                        return Flow::Close(true);
                    }
                    self.review = ListCursor::new(ids.len(), VISIBLE, 0);
                }
                self.confirm = Some(action);
                Flow::Stay
            }
            Key::Esc => Flow::Close(false),
            Key::Char('t' | 'd') if !self.scoped => Flow::Stay,
            Key::Enter | Key::Char('t' | 'd') => {
                self.scope = match key {
                    Key::Char('t') => ModelScope::Session,
                    Key::Char('d') => ModelScope::Backend,
                    _ => ModelScope::Project,
                };
                if let Some(model) = self.models.get(self.cursor.at()) {
                    self.chose = Some(model.name.clone());
                }
                Flow::Close(true)
            }
            // The vi vocabulary the rest of the crate already speaks —
            // `spill_view` and `transcript_pager` bind exactly these, so a
            // fourth scrolling surface should not invent a fifth set.
            Key::Up | Key::Char('k') => {
                self.cursor.step(-1);
                Flow::Stay
            }
            Key::Down | Key::Char('j') => {
                self.cursor.step(1);
                Flow::Stay
            }
            Key::Ctrl('u') => {
                self.cursor.step(-page);
                Flow::Stay
            }
            Key::Ctrl('d') => {
                self.cursor.step(page);
                Flow::Stay
            }
            Key::Char('g') => {
                if let Some(report) = self.report() {
                    self.groups = Some(ListCursor::new(report.groups.len(), VISIBLE, 0));
                } else {
                    self.cursor.home();
                }
                Flow::Stay
            }
            Key::Char('G') => {
                self.cursor.end();
                Flow::Stay
            }
            _ => Flow::Stay,
        }
    }
}

/// Open the picker and report what the operator chose.
///
/// Assembled in ONE place, for `backend_chooser::choose`'s reason: a second
/// caller resolving the served list from config again would be a second answer
/// to "which models are choosable", and the two drift the first time one of
/// them learns something.
///
/// # Errors
///
/// The terminal could not be taken, built, polled, read or repainted.
pub(crate) fn choose(
    choice: &crate::BackendChoice,
    window: Option<crate::session_worker::PanelWindow>,
    provider: Option<Provider<'_>>,
) -> anyhow::Result<Option<Pick>> {
    pick(choice, None, true, window, provider)
}

/// [`choose`], from a first roster the caller already fetched, and offering
/// load and unload only when `may_manage` is set. The shepherd seat picker
/// needs both: it decides on an empty or failed list before any window
/// opens, and a seat only names a server, so picking one must not load or
/// unload models on it.
///
/// # Errors
///
/// As [`choose`], or a refresh that cannot fetch the list again.
pub(crate) fn choose_from(
    choice: &crate::BackendChoice,
    first: (Vec<ModelChoice>, bool),
    may_manage: bool,
    window: Option<crate::session_worker::PanelWindow>,
) -> anyhow::Result<Option<(String, Vec<String>)>> {
    Ok(pick(choice, Some(first), may_manage, window, None)?.map(|pick| (pick.name, pick.served)))
}

fn pick(
    choice: &crate::BackendChoice,
    mut first: Option<(Vec<ModelChoice>, bool)>,
    may_manage: bool,
    window: Option<crate::session_worker::PanelWindow>,
    provider: Option<Provider<'_>>,
) -> anyhow::Result<Option<Pick>> {
    let active = choice.active_model.clone().unwrap_or_default();
    let scoped = first.is_none();
    let mut focused = active.clone();
    let mut status = String::new();
    loop {
        let mut panel = match first.take() {
            Some((models, management)) => {
                let mut panel = ModelsPanel::new(models, focused);
                panel.management = management;
                panel
            }
            None => read_panel(choice, focused, provider)?,
        };
        panel.scoped = scoped;
        panel.active = active.clone();
        panel.management &= may_manage;
        if !status.is_empty() {
            panel.status = std::mem::take(&mut status);
        }
        let applied = crate::panel::drive(&mut panel, panel_height(), window.as_ref())?;
        focused = panel
            .models
            .get(panel.cursor.at())
            .map(|m| m.name.clone())
            .unwrap_or_default();
        if !applied {
            return Ok(None);
        }
        // PR #2626 review residual finding 3: the picker's own served roster
        // (fetched fresh THIS iteration via `snapshot`, above) is the single
        // source of truth for what the choice may be validated against — not
        // a list the caller captured before the panel ever opened. Return it
        // alongside the pick so no caller is tempted to reuse a stale outer
        // snapshot.
        let served: Vec<String> = panel.models.iter().map(|m| m.name.clone()).collect();
        match panel.outcome() {
            Outcome::Chose(name, scope) => {
                return Ok(Some(Pick {
                    name,
                    scope,
                    served,
                }))
            }
            Outcome::Cancelled => return Ok(None),
            Outcome::Refresh => {}
            Outcome::Manage(action, name) => {
                // The panel releases raw mode before network I/O. Refresh from
                // the server afterward; an HTTP success never invents residency.
                status = match manage(choice, action, &name, provider) {
                    Ok(()) => "Request accepted".to_string(),
                    Err(e) => format!("Model action failed: {e}"),
                };
            }
        }
    }
}

pub(crate) fn snapshot(choice: &crate::BackendChoice) -> anyhow::Result<(Vec<ModelChoice>, bool)> {
    let panel = read_panel(choice, String::new(), None)?;
    Ok((panel.models, panel.management))
}

async fn measurements(
    client: &reqwest::Client,
    choice: &crate::BackendChoice,
    provider: Option<Provider<'_>>,
) -> anyhow::Result<FootprintView> {
    let empty = newt_core::Caveats::default();
    let (command, workspace, grants) = match provider {
        Some((command, workspace, grants)) => (Some(command), workspace, grants),
        None => (None, std::path::Path::new("."), &empty),
    };
    footprint::probe(
        client,
        &choice.url,
        choice.api_key.as_deref(),
        choice.kind,
        command,
        workspace,
        grants,
    )
    .await
}

fn read_panel(
    choice: &crate::BackendChoice,
    focused: String,
    provider: Option<Provider<'_>>,
) -> anyhow::Result<ModelsPanel> {
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            use newt_core::backend_probe::{api_for_engine, detect_engine};
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()?;
            let engine =
                detect_engine(&client, &choice.url, choice.kind, choice.api_key.as_deref()).await;
            let router = engine == Some(newt_core::config::Engine::LlamaCpp);
            if router || provider.is_some() || choice.kind == newt_core::BackendKind::Ollama {
                let view = measurements(&client, choice, provider).await?;
                let mut panel = ModelsPanel::from_footprints(view, focused);
                panel.management = router && panel.models.iter().any(|m| m.tag != "[unknown]");
                return Ok(panel);
            }
            let api = api_for_engine(choice.kind, engine);
            let names = api
                .list_models(&client, &choice.url, choice.api_key.as_deref())
                .await?;
            let warm = api
                .warm_models(&client, &choice.url, choice.api_key.as_deref())
                .await;
            let models = names
                .into_iter()
                .map(|name| {
                    let state = match &warm {
                        Some(loaded) if loaded.contains(&name) => "loaded",
                        Some(_) => "unloaded",
                        None => "state unknown",
                    };
                    ModelChoice {
                        name,
                        tag: format!("[{state}]"),
                    }
                })
                .collect();
            Ok(ModelsPanel::new(models, focused))
        })
    })
}

fn manage(
    choice: &crate::BackendChoice,
    action: Action,
    name: &str,
    provider: Option<Provider<'_>>,
) -> anyhow::Result<()> {
    eprintln!("Updating residency for {name} — waiting for the server…");
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            let mut fresh = None;
            if provider.is_some() && action != Action::Unload {
                let client = reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(10))
                    .build()?;
                match measurements(&client, choice, provider).await? {
                    FootprintView::Provider { report, .. } => fresh = Some(report),
                    FootprintView::Rough { warning, .. } => anyhow::bail!(
                        "{}",
                        warning.unwrap_or_else(|| "No current estimate".into())
                    ),
                }
            }
            apply_action(choice, &action, name, fresh.as_ref()).await
        })
    })
}

async fn apply_action(
    choice: &crate::BackendChoice,
    action: &Action,
    name: &str,
    report: Option<&FootprintReport>,
) -> anyhow::Result<()> {
    use newt_core::backend_probe::{fetch_llamacpp_model_states, set_llamacpp_model_loaded};
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()?;
    let key = choice.api_key.as_deref();
    let victims = match action {
        Action::Unload => {
            return set_llamacpp_model_loaded(&client, &choice.url, key, name, false).await
        }
        Action::Load(ids) | Action::LoadOnly(ids) => ids,
    };
    // Validate the router independently of the provider: either can change
    // while the operator is reading the proposal.
    let states = fetch_llamacpp_model_states(&client, &choice.url, key)
        .await?
        .ok_or_else(|| anyhow::anyhow!("server no longer reports model residency"))?;
    anyhow::ensure!(
        states.iter().any(|(id, _)| id == name),
        "selected model is no longer available"
    );
    let mut loaded = Vec::new();
    for (id, state) in states {
        match state.as_str() {
            "loaded" => loaded.push(id),
            "unloaded" => {}
            _ => anyhow::bail!("router state is unsettled — refresh before loading"),
        }
    }
    if let Some(report) = report {
        anyhow::ensure!(
            loaded.len() == report.loaded.len()
                && loaded.iter().all(|id| report.loaded.contains(id)),
            "residency changed — review the new plan"
        );
    }
    let already_loaded = loaded.iter().any(|id| id == name);
    loaded.retain(|id| id != name);
    let proposed = load_action(report, name, matches!(action, Action::LoadOnly(_)), loaded)?;
    anyhow::ensure!(
        *action == proposed,
        "load plan changed — review the new plan"
    );
    for id in victims {
        set_llamacpp_model_loaded(&client, &choice.url, key, id, false).await?;
    }
    if !already_loaded {
        set_llamacpp_model_loaded(&client, &choice.url, key, name, true).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measured() -> FootprintReport {
        let mut report: FootprintReport = serde_json::from_str(include_str!(
            "../../newt-core/src/backend_probe_tests/footprint.json"
        ))
        .unwrap();
        report.loaded.push("other".into());
        report.models[2].status = "loaded".into();
        report.models[0].fits_now = false;
        report.mem_available_gib = 28.7;
        report
    }

    fn measured_panel(report: FootprintReport) -> ModelsPanel {
        let mut panel = ModelsPanel::from_footprints(
            FootprintView::Provider {
                report,
                json: vec![],
            },
            "chosen".into(),
        );
        panel.management = true;
        panel
    }

    #[test]
    fn footprint_rough_view_explains_failure_and_never_assumes_a_free_slot() {
        use newt_core::backend_probe::footprint::{FootprintView, RoughModel};
        let mut panel = ModelsPanel::from_footprints(
            FootprintView::Rough {
                models: vec![
                    RoughModel {
                        id: "warm".into(),
                        state: "loaded".into(),
                        size_bytes: Some(1073741824),
                    },
                    RoughModel {
                        id: "cold".into(),
                        state: "unloaded".into(),
                        size_bytes: None,
                    },
                ],
                warning: Some("provider timed out".into()),
            },
            "cold".into(),
        );
        panel.management = true;
        assert!(panel.status.contains("timed out"));
        assert!(panel.window()[0].provenance.contains("1.0 GiB rough"));
        assert_eq!(panel.key(Key::Char('l')), Flow::Stay);
        assert!(panel.confirm.is_none());
    }

    #[test]
    fn footprint_rows_groups_and_partners_share_the_picker() {
        let mut report = measured();
        report.groups.push(
            serde_json::from_value(serde_json::json!({
                "models":["a","b","c"], "tiers":["small","small","small"],
                "allowed_now":false, "total_gib":99.0, "headroom_gib":3.7
            }))
            .unwrap(),
        );
        let mut p = measured_panel(report);
        let rows = p.window();
        let row = rows.iter().find(|row| row.selected).unwrap();
        for part in ["50.3 GiB", "medium", "65536", "KV", "1.5", "evict other"] {
            assert!(row.provenance.contains(part), "{part}");
        }
        assert!(p.title().contains("28.7") && p.title().contains("2/2"));
        assert!(p.partners().contains("warm"));
        assert_eq!(p.key(Key::Char('g')), Flow::Stay);
        let rows = p.window();
        assert!(rows[0].value.contains("a") && rows[0].provenance.contains("models-max 3"));
        assert!(rows[1].provenance.contains("10.8 GiB"));
        assert_eq!(p.key(Key::Char('l')), Flow::Stay);
        assert_eq!(p.key(Key::Enter), Flow::Stay);
        assert_eq!(p.key(Key::Esc), Flow::Stay);
        assert!(p.window().iter().any(|r| r.selected && r.value == "chosen"));
    }

    #[test]
    fn footprint_load_requires_confirmation_of_the_exact_plan_and_blocks_oversize() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut p = measured_panel(measured());
        assert_eq!(p.key(Key::Char('l')), Flow::Stay);
        assert_eq!(p.confirm, Some(Action::Load(vec!["other".into()])));
        let mut term = Terminal::new(TestBackend::new(80, panel_height())).unwrap();
        term.draw(|frame| p.draw(frame)).unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("Unload other") && text.contains("load chosen? Enter confirms"));
        assert!(!text.contains("Unload warm"));
        assert_eq!(p.key(Key::Esc), Flow::Stay);
        assert_eq!(p.outcome(), Outcome::Cancelled);
        let mut p = measured_panel(measured());
        assert_eq!(p.key(Key::Char('l')), Flow::Stay);
        assert_eq!(p.key(Key::Enter), Flow::Close(true));
        assert_eq!(
            p.outcome(),
            Outcome::Manage(Action::Load(vec!["other".into()]), "chosen".into())
        );
        let mut report = measured();
        report.models[0].fits_alone = false;
        let mut p = measured_panel(report);
        for key in ['l', 'x'] {
            assert_eq!(p.key(Key::Char(key)), Flow::Stay);
            assert!(p.status.contains("too big"));
            assert!(p.confirm.is_none());
        }
    }

    #[tokio::test]
    async fn footprint_load_rechecks_residency_and_only_unloads_confirmed_victims() {
        use wiremock::matchers::{body_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let choice = crate::BackendChoice::synthesized(
            "fixture",
            server.uri(),
            newt_core::BackendKind::Openai,
            None,
        );
        let action = Action::Load(vec!["other".into()]);
        let mut report = measured();
        for (route, id) in [("/models/unload", "other"), ("/models/load", "chosen")] {
            Mock::given(method("POST"))
                .and(path(route))
                .and(body_json(serde_json::json!({"model":id})))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({"success":true})),
                )
                .expect(1)
                .mount(&server)
                .await;
        }
        for (resident, ok) in [("newcomer", false), ("other", true)] {
            let _states = Mock::given(method("GET"))
                .and(path("/models"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({"data":[
                        {"id":"warm","state":"loaded"},{"id":resident,"state":"loaded"},
                        {"id":"chosen","state":"unloaded"}
                    ]})),
                )
                .mount_as_scoped(&server)
                .await;
            if ok {
                report.models[0].fits_alone = false;
                let error = apply_action(&choice, &action, "chosen", Some(&report))
                    .await
                    .unwrap_err();
                assert!(error.to_string().contains("too big"));
                report.models[0].fits_alone = true;
                let stale = Action::Load(vec!["warm".into()]);
                let error = apply_action(&choice, &stale, "chosen", Some(&report))
                    .await
                    .unwrap_err();
                assert!(error.to_string().contains("plan changed"));
            }
            assert_eq!(
                apply_action(&choice, &action, "chosen", Some(&report))
                    .await
                    .is_ok(),
                ok
            );
            let posts: Vec<_> = server
                .received_requests()
                .await
                .unwrap()
                .into_iter()
                .filter(|r| r.method.as_str() == "POST")
                .map(|r| r.url.path().to_owned())
                .collect();
            if ok {
                assert_eq!(posts, ["/models/unload", "/models/load"]);
            } else {
                assert!(posts.is_empty());
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn load_only_evicts_other_residents_before_loading_and_stops_on_failure() {
        use wiremock::matchers::{body_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        for unload_status in [200, 503] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/models"))
                .respond_with(ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"data": [
                        {"id":"old", "status":{"value":"loaded"}},
                        {"id":"cold", "status":{"value":"unloaded"}},
                        {"id":"chosen", "status":{"value":"unloaded"}}
                    ]}),
                ))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/models/unload"))
                .and(body_json(serde_json::json!({"model":"old"})))
                .respond_with(
                    ResponseTemplate::new(unload_status)
                        .set_body_json(serde_json::json!({"success":true})),
                )
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/models/load"))
                .and(body_json(serde_json::json!({"model":"chosen"})))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({"success":true})),
                )
                .expect(if unload_status == 200 { 1 } else { 0 })
                .mount(&server)
                .await;
            let choice = crate::BackendChoice::synthesized(
                "fixture",
                server.uri(),
                newt_core::BackendKind::Openai,
                Some("old".into()),
            );
            let result = manage(
                &choice,
                Action::LoadOnly(vec!["old".into()]),
                "chosen",
                None,
            );
            assert_eq!(result.is_ok(), unload_status == 200);
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests[1].url.path(), "/models/unload");
            if unload_status == 200 {
                assert_eq!(requests[2].url.path(), "/models/load");
            }
            server.verify().await;
        }
    }

    #[test]
    fn eviction_requires_confirmation_and_escape_does_not_evict() {
        let mut p = panel(3, "model-00");
        p.management = true;
        p.key(Key::Down);
        assert_eq!(p.key(Key::Char('x')), Flow::Stay);
        assert_eq!(p.key(Key::Esc), Flow::Stay);
        assert_eq!(p.outcome(), Outcome::Cancelled);

        let mut p = panel(3, "model-00");
        p.management = true;
        p.key(Key::Down);
        p.key(Key::Char('x'));
        assert_eq!(p.key(Key::Enter), Flow::Close(true));
        assert_eq!(
            p.outcome(),
            Outcome::Manage(Action::LoadOnly(vec![]), "model-01".into())
        );
    }

    #[test]
    fn load_state_is_visible_beside_the_name_and_controls_need_management() {
        let mut p = ModelsPanel::new(
            vec![ModelChoice {
                name: "resident".into(),
                tag: "[loaded]".into(),
            }],
            "resident".into(),
        );
        assert_eq!(p.window()[0].value, "resident");
        assert_eq!(p.window()[0].provenance, " [loaded]");
        assert_eq!(p.key(Key::Char('l')), Flow::Stay);
        assert_eq!(p.outcome(), Outcome::Cancelled);
    }

    #[test]
    fn unloaded_and_failed_rows_have_no_badges() {
        let p = ModelsPanel::new(
            vec![
                ModelChoice {
                    name: "cold".into(),
                    tag: "[unloaded]".into(),
                },
                ModelChoice {
                    name: "failed".into(),
                    tag: "[failed]".into(),
                },
            ],
            "cold".into(),
        );
        assert!(p.window().iter().all(|r| r.provenance.is_empty()));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn optional_router_state_failure_keeps_the_model_list_usable() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/props"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"default_generation_settings":{}})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"data":[{"id":"fixture"}]})),
            )
            .mount(&server)
            .await;
        let choice = crate::BackendChoice::synthesized(
            "fixture",
            server.uri(),
            newt_core::BackendKind::Openai,
            None,
        );
        let (models, management) = snapshot(&choice).unwrap();
        assert_eq!(models[0].name, "fixture");
        assert!(!management);
    }

    #[test]
    fn both_bare_model_commands_open_the_picker() {
        assert!(requested(&["model"]));
        assert!(requested(&["models"]));
        for tokens in [
            vec![],
            vec!["model", "other"],
            vec!["models", "capabilities"],
            vec!["backends"],
        ] {
            assert!(!requested(&tokens));
        }
    }

    fn models(n: usize) -> Vec<ModelChoice> {
        (0..n)
            .map(|i| ModelChoice {
                name: format!("model-{i:02}"),
                tag: String::new(),
            })
            .collect()
    }

    fn panel(n: usize, active: &str) -> ModelsPanel {
        ModelsPanel::new(models(n), active.to_string())
    }

    /// The window invariant itself lives in `list_cursor`; what this asserts
    /// is that the picker's RENDERED rows track it — a correct cursor drawn
    /// through a wrong slice is still a picker you cannot use.
    #[test]
    fn the_rendered_window_always_contains_the_selected_row() {
        let mut p = panel(52, "model-00");
        for _ in 0..60 {
            p.key(Key::Down);
            assert_eq!(
                p.window().iter().filter(|r| r.selected).count(),
                1,
                "exactly one rendered row is selected"
            );
        }
        assert!(p
            .window()
            .iter()
            .any(|r| r.value == "model-51" && r.selected));
    }

    /// Opening ON the active model is the point: the question a picker answers
    /// is "what else", and that is asked from where you already are.
    #[test]
    fn it_opens_on_the_active_model_not_at_the_top() {
        let p = panel(52, "model-40");
        assert_eq!(p.cursor.at(), 40);
        assert!(
            p.window()
                .iter()
                .any(|r| r.value == "model-40" && r.selected),
            "the active model is visible AND selected on open"
        );
    }

    /// An active model the backend no longer serves must not silently point
    /// the cursor at a different one.
    #[test]
    fn an_unserved_active_model_opens_at_the_top_rather_than_guessing() {
        let p = panel(5, "a-model-that-went-away");
        assert_eq!(p.cursor.at(), 0);
    }

    /// Enter on the model already running is a no-op. Treating it as a switch
    /// would tear down and redial the session to arrive where it started.
    #[test]
    fn choosing_the_active_model_is_cancel_not_a_redial() {
        let mut p = panel(5, "model-02");
        assert_eq!(p.key(Key::Enter), Flow::Close(true));
        assert_eq!(p.outcome(), Outcome::Cancelled);

        let mut p = panel(5, "model-02");
        p.key(Key::Down);
        assert_eq!(p.key(Key::Enter), Flow::Close(true));
        assert_eq!(
            p.outcome(),
            Outcome::Chose("model-03".to_string(), ModelScope::Project)
        );
    }

    #[test]
    fn preference_scope_picker_offers_temporary_and_backend_choices() {
        for (key, scope) in [('t', ModelScope::Session), ('d', ModelScope::Backend)] {
            let mut p = panel(3, "model-00");
            p.key(Key::Down);
            assert_eq!(p.key(Key::Char(key)), Flow::Close(true));
            assert_eq!(p.outcome(), Outcome::Chose("model-01".into(), scope));
            let mut seat = panel(3, "model-00");
            seat.scoped = false;
            assert_eq!(seat.key(Key::Char(key)), Flow::Stay);
        }
    }

    #[test]
    fn the_active_model_can_be_promoted_to_backend_default() {
        let mut p = panel(3, "model-00");
        p.key(Key::Char('d'));
        assert_eq!(
            p.outcome(),
            Outcome::Chose("model-00".into(), ModelScope::Backend)
        );
    }

    #[test]
    fn esc_cancels_without_choosing() {
        let mut p = panel(5, "model-00");
        p.key(Key::Down);
        assert_eq!(p.key(Key::Esc), Flow::Close(false));
        assert_eq!(p.outcome(), Outcome::Cancelled);
    }

    /// Paging and the ends, which is what makes fifty-two navigable at all.
    #[test]
    fn paging_and_the_ends_reach_the_whole_list() {
        let mut p = panel(52, "model-00");
        p.key(Key::Char('G'));
        assert_eq!(p.cursor.at(), 51);
        assert!(p.window().iter().any(|r| r.value == "model-51"));
        p.key(Key::Char('g'));
        assert_eq!(p.cursor.at(), 0);

        p.key(Key::Ctrl('d'));
        assert_eq!(
            p.cursor.at(),
            VISIBLE - 1,
            "a page is one window, less an overlap row"
        );
        p.key(Key::Ctrl('u'));
        assert_eq!(p.cursor.at(), 0);
    }

    /// A backend serving nothing must render and refuse, not panic. `/models`
    /// on an unreachable endpoint is a normal Tuesday.
    #[test]
    fn an_empty_list_is_survivable() {
        let mut p = ModelsPanel::new(Vec::new(), "whatever".to_string());
        assert_eq!(p.cursor.at(), 0);
        assert!(p.window().is_empty());
        assert!(p.title().contains("none served"));
        p.key(Key::Down);
        p.key(Key::Ctrl('d'));
        p.key(Key::Char('G'));
        assert_eq!(p.cursor.at(), 0);
        assert_eq!(p.key(Key::Enter), Flow::Close(true));
        assert_eq!(p.outcome(), Outcome::Cancelled, "nothing to choose");
    }

    /// A list shorter than the window must not scroll at all, or the last rows
    /// render against blank space the operator can walk into.
    #[test]
    fn a_short_list_never_scrolls() {
        let mut p = panel(3, "model-00");
        p.key(Key::Char('G'));
        assert_eq!(
            p.cursor.top(),
            0,
            "three rows in a nine-row window: no scroll"
        );
        assert_eq!(p.window().len(), 3);
    }

    /// Active styling remains distinct from the moving keyboard cursor.
    #[test]
    fn exactly_one_row_is_marked_active() {
        let p = panel(52, "model-07");
        let marked: Vec<_> = p
            .window()
            .into_iter()
            .filter(|r| {
                p.row_style(r).0.fg == Some(crate::theme::color(crate::theme::Role::ActiveModel))
            })
            .collect();
        assert_eq!(marked.len(), 1);
        assert_eq!(marked[0].value, "model-07");
    }
}
