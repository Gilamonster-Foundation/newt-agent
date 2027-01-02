//! `[tui] shepherd` — who implements an approved plan (#3370).
//!
//! The vocabulary and its resolution live with the rest of the config, so the
//! settings form, the session loop and a headless caller read one answer.

use serde::{Deserialize, Serialize};

use super::{BackendOverride, Config};

/// The session override `/flock shepherd on|off` writes.
pub const SHEPHERD_ENV: &str = "NEWT_SHEPHERD";

/// What shepherding is, in the operator's words: `/flock shepherd` prints it,
/// and while shepherding is off plan approval shows it for a plan that
/// shepherding would hand to members, so the operator can answer discuss,
/// type `/flock shepherd on` and approve the same plan again.
const SHEPHERDING_HINT: &str = "Shepherding lets {agent} manage a flock of sub-agents, \
     in workflows it scripts. You approve each workflow before it runs.";

/// [`SHEPHERDING_HINT`] with the agent's name filled in.
#[must_use]
pub fn shepherding_hint() -> String {
    crate::build_info::name_the_agent(SHEPHERDING_HINT)
}

/// The `shepherd` session setting: is shepherding on?
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShepherdSetting {
    /// The context that wrote the plan implements it. The default: plan
    /// approval names `/flock shepherd on` for a plan of more than one step.
    /// The retired `ask` reads as `off`, so an older config still loads.
    #[default]
    #[serde(alias = "ask")]
    Off,
    /// Every approved plan with more than one step is shepherded.
    On,
}

/// What plan approval does with a plan, given the setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtApproval {
    /// Seed the implementation turn, as before shepherd mode existed.
    Implement,
    /// Shepherd the plan on approval.
    Shepherd,
}

impl ShepherdSetting {
    pub const ALL: [Self; 2] = [Self::Off, Self::On];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
        }
    }

    /// `on` or `off`, in any case. The retired `ask` reads as `off`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.eq_ignore_ascii_case("ask") {
            return Some(Self::Off);
        }
        Self::ALL
            .into_iter()
            .find(|s| s.as_str().eq_ignore_ascii_case(text))
    }

    /// What the value does: the one copy the model's
    /// `shepherd_mode` tool and the question it asks the operator all show.
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            Self::Off => "the planner implements its own plan",
            Self::On => "every approved plan of more than one step goes to members",
        }
    }

    /// A plan of one step has nothing to hand out, so it is never shepherded.
    #[must_use]
    pub fn at_approval(self, open_steps: usize) -> AtApproval {
        match self {
            Self::On if open_steps > 1 => AtApproval::Shepherd,
            _ => AtApproval::Implement,
        }
    }

    /// Will members carry out an approved plan of several steps?
    /// What the planner is told about who does the work (#3384).
    #[must_use]
    pub fn hands_plans_to_members(self) -> bool {
        self.continuing() != AtApproval::Implement
    }

    /// What approving the rest of a plan does once members have landed part
    /// of it: the same as for a plan of many steps, however few are left.
    /// The checkout does not hold what they landed, so one last step carried
    /// out there would be built on a tree without the steps before it.
    #[must_use]
    pub fn continuing(self) -> AtApproval {
        self.at_approval(usize::MAX)
    }
}

impl std::fmt::Display for ShepherdSetting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl ShepherdSetting {
    /// Resolve a supplied override without reading the process environment.
    #[must_use]
    pub fn resolve(session_override: Option<&str>, cfg: &Config) -> Self {
        session_override
            .and_then(Self::parse)
            .unwrap_or_else(|| Self::configured(cfg))
    }

    /// `[tui] shepherd` as configured, else the default. Pure, so callers and
    /// tests never race on the environment.
    #[must_use]
    pub fn configured(cfg: &Config) -> Self {
        cfg.tui.as_ref().map(|t| t.shepherd).unwrap_or_default()
    }

    /// This configured value under the live [`SHEPHERD_ENV`] override, which
    /// wins when valid. The approval path and the tool read the same value.
    #[must_use]
    pub fn live(self) -> Self {
        let session = std::env::var(SHEPHERD_ENV).ok();
        session.as_deref().and_then(Self::parse).unwrap_or(self)
    }
}

/// The shepherd setting this session resolves to, over the live
/// [`SHEPHERD_ENV`] override.
#[must_use]
pub fn shepherd_setting(cfg: &Config) -> ShepherdSetting {
    ShepherdSetting::configured(cfg).live()
}

/// One of the two seats a shepherd round fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShepherdSeat {
    Coder,
    Reviewer,
}

impl ShepherdSeat {
    pub const ALL: [Self; 2] = [Self::Coder, Self::Reviewer];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Coder => "coder",
            Self::Reviewer => "reviewer",
        }
    }

    /// The session override `/settings shepherd-<seat>` writes.
    #[must_use]
    pub const fn env(self) -> &'static str {
        match self {
            Self::Coder => "NEWT_SHEPHERD_CODER",
            Self::Reviewer => "NEWT_SHEPHERD_REVIEWER",
        }
    }

    /// The seat's `[tui]` entry, if the config has one.
    #[must_use]
    pub fn configured(self, cfg: &Config) -> Option<&SeatModel> {
        let tui = cfg.tui.as_ref()?;
        match self {
            Self::Coder => tui.shepherd_coder.as_ref(),
            Self::Reviewer => tui.shepherd_reviewer.as_ref(),
        }
    }
}

/// The backend and model one seat runs on (#3370): the session's, both of
/// them, or a backend of the seat's own with a model on it. A model belongs
/// to the backend that serves it, so a seat never takes one from the session
/// and the other from its own setting ([`SeatModel::check`]).
///
/// Two seats on two models is the point of having seats: which model reviews
/// which is the operator's to tune, on one backend or across backends.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeatModel {
    /// A `[backends]` entry, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// A model id on `backend`. Left out, the seat runs that backend's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl SeatModel {
    /// What a seat that names nothing is shown as.
    pub const SESSION: &'static str = "session";

    #[must_use]
    pub fn new(backend: Option<&str>, model: Option<&str>) -> Self {
        let own = |axis: Option<&str>| {
            axis.map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        Self {
            backend: own(backend),
            model: own(model),
        }
    }

    /// Does this seat name nothing of its own?
    #[must_use]
    pub fn follows_session(&self) -> bool {
        self.backend.is_none() && self.model.is_none()
    }

    /// `backend=<name>` and `model=<id>`, in either order, or `session` (in
    /// any case), which follows the session's backend and model, both. Which
    /// of them a seat may name is [`check`](Self::check)'s to say, for every
    /// source.
    ///
    /// # Errors
    /// Anything else, with the accepted form. Two keys rather than one
    /// `backend/model` word because a model id may itself hold `/` or `:`.
    pub fn parse(text: &str) -> Result<Self, String> {
        const FORM: &str = "expected `session`, or `backend=<name>` with `model=<id>` or without";
        if text.trim().eq_ignore_ascii_case(Self::SESSION) {
            return Ok(Self::default());
        }
        let mut seat = Self::default();
        for word in text.split_whitespace() {
            let (key, value) = word.split_once('=').ok_or_else(|| FORM.to_string())?;
            let slot = match key {
                "backend" => &mut seat.backend,
                "model" => &mut seat.model,
                _ => return Err(format!("`{word}`: {FORM}")),
            };
            if value.is_empty() || slot.is_some() {
                return Err(format!("`{word}`: {FORM}, each once"));
            }
            *slot = Some(value.to_string());
        }
        if seat.follows_session() {
            return Err(FORM.to_string());
        }
        Ok(seat)
    }

    /// The first of these that names anything: the session override, the
    /// `[tui]` entry, the role file's own front-matter. One source wins
    /// whole, so a model is never paired with a backend from another source.
    /// A blank axis names nothing, in `[tui]` as in a role file. An override
    /// of `session` names the session itself, so it wins over `[tui]` and
    /// the role file until it is reset.
    ///
    /// # Errors
    /// A session override that does not parse.
    pub fn resolve(
        session_override: Option<&str>,
        configured: Option<&Self>,
        role_file: &Self,
    ) -> Result<Self, String> {
        if let Some(text) = session_override.filter(|t| !t.trim().is_empty()) {
            return Self::parse(text);
        }
        Ok(configured
            .map(|seat| Self::new(seat.backend.as_deref(), seat.model.as_deref()))
            .filter(|seat| !seat.follows_session())
            .unwrap_or_else(|| role_file.clone()))
    }

    /// A named backend must be one the config defines, and a model must be
    /// named with its backend. A seat that could not start is refused here,
    /// before a plan is handed to members, and is never quietly run on the
    /// session's model instead: that would record a review by a model that
    /// did not do it.
    ///
    /// # Errors
    /// The unknown backend, or the model named with no backend, each with
    /// the configured names.
    pub fn check(&self, cfg: &Config) -> Result<(), String> {
        let known = || {
            let known: Vec<&str> = cfg.backends.iter().map(|b| b.name.as_str()).collect();
            if known.is_empty() {
                "none".to_string()
            } else {
                known.join(", ")
            }
        };
        match (&self.backend, &self.model) {
            (None, None) => Ok(()),
            // The session's backend need not serve it: live, a coder's model
            // was asked of the hosted backend its planner had moved to.
            (None, Some(model)) => Err(format!(
                "`model={model}` names no backend. A seat runs the session's backend and \
                 model, both, or names its own: `backend=<name> model={model}` \
                 (configured: {})",
                known()
            )),
            (Some(backend), _) if cfg.backends.iter().any(|b| &b.name == backend) => Ok(()),
            (Some(backend), _) => Err(format!(
                "backend `{backend}` is not configured (configured: {})",
                known()
            )),
        }
    }

    /// What the seat's member runs on, given the route the session runs on:
    /// its own backend as `cfg` resolved it, with that backend's own model
    /// unless it names one
    /// ([`member_route`](super::ResolvedConfig::member_route)), or else the
    /// session's route, whole. Neither side's model is ever carried to the
    /// other's backend.
    ///
    /// # Errors
    /// A backend `cfg` does not define, or one a member could not be told as
    /// `cfg` has it.
    pub fn route(
        &self,
        cfg: &super::ResolvedConfig,
        session: &BackendOverride,
    ) -> Result<BackendOverride, String> {
        let Some(name) = &self.backend else {
            return Ok(session.clone());
        };
        let backend = cfg
            .backends()
            .find(|slot| &slot.backend.name == name)
            .ok_or_else(|| format!("backend `{name}` is not configured"))?;
        let model = self
            .model
            .clone()
            .or_else(|| backend.backend.effective_model().map(str::to_string));
        cfg.member_route(&backend, model)
    }
}

impl std::fmt::Display for SeatModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.backend, &self.model) {
            (None, None) => f.write_str(Self::SESSION),
            (Some(backend), None) => write!(f, "backend={backend}"),
            (None, Some(model)) => write!(f, "model={model}"),
            (Some(backend), Some(model)) => write!(f, "backend={backend} model={model}"),
        }
    }
}

/// The seat's backend and model for this session: its live override, else
/// `[tui] shepherd_<seat>`, else `role_file` (the persona's own front-matter).
///
/// # Errors
/// An override that does not parse, a backend the config does not define, or
/// a model named with no backend.
pub fn seat_model(
    cfg: &Config,
    seat: ShepherdSeat,
    role_file: &SeatModel,
) -> Result<SeatModel, String> {
    named_seat(cfg, seat, role_file)
        .and_then(|model| model.check(cfg).map(|()| model))
        .map_err(|error| format!("shepherd {}: {error}", seat.as_str()))
}

fn named_seat(
    cfg: &Config,
    seat: ShepherdSeat,
    role_file: &SeatModel,
) -> Result<SeatModel, String> {
    SeatModel::resolve(
        std::env::var(seat.env()).ok().as_deref(),
        seat.configured(cfg),
        role_file,
    )
}

/// [`seat_model`] for a session with an operator to tell (#4057): a model
/// named with no backend follows the session, whole, and is returned beside
/// the seat so the caller can say it is not used. An unattended run has
/// nobody to tell and keeps [`seat_model`]'s refusal.
///
/// # Errors
/// As [`seat_model`], except for the model named with no backend.
pub fn seat_model_or_session(
    cfg: &Config,
    seat: ShepherdSeat,
    role_file: &SeatModel,
) -> Result<(SeatModel, Option<String>), String> {
    match named_seat(cfg, seat, role_file) {
        Ok(SeatModel {
            backend: None,
            model: Some(unused),
        }) => Ok((SeatModel::default(), Some(unused))),
        _ => seat_model(cfg, seat, role_file).map(|model| (model, None)),
    }
}

#[cfg(test)]
mod tests {
    use crate::config::TuiConfig;

    /// #3370: the harness makes the worktree for what a run landed unless the
    /// operator turns it off; a config that says nothing leaves it on.
    #[test]
    fn the_task_worktree_is_on_unless_the_config_turns_it_off() {
        let tui =
            |text: &str| -> bool { toml::from_str::<TuiConfig>(text).unwrap().shepherd_worktree };
        assert!(tui(""));
        assert!(tui("shepherd_worktree = true"));
        assert!(!tui("shepherd_worktree = false"));
    }

    /// #3370: a model named with no backend is refused from `[tui]` and from
    /// the role file alike, the two sources an operator writes by hand. Live,
    /// it was `[tui] shepherd_coder = { model = "…" }`. A blank model names
    /// nothing, so such an entry follows the session.
    #[test]
    fn a_model_with_no_backend_is_refused_from_the_config_and_the_role_file() {
        use super::{seat_model, SeatModel, ShepherdSeat};
        let _guard = crate::test_guard::GlobalSettingsGuard::acquire();
        crate::process_env::remove_var(ShepherdSeat::Coder.env());
        let with_coder = |entry: &str| crate::Config {
            tui: Some(toml::from_str(&format!("shepherd_coder = {entry}")).unwrap()),
            ..crate::Config::default()
        };
        for (cfg, role_file) in [
            (with_coder(r#"{ model = "ornith" }"#), SeatModel::default()),
            (
                crate::Config::default(),
                SeatModel::new(None, Some("ornith")),
            ),
        ] {
            let problem = seat_model(&cfg, ShepherdSeat::Coder, &role_file).unwrap_err();
            assert!(
                problem.starts_with("shepherd coder: `model=ornith` names no backend"),
                "{problem}"
            );
        }
        // An attended session follows its own model, and can say so.
        assert_eq!(
            super::seat_model_or_session(
                &with_coder(r#"{ model = "ornith" }"#),
                ShepherdSeat::Coder,
                &SeatModel::default()
            ),
            Ok((SeatModel::default(), Some("ornith".to_string())))
        );
        // A backend the config does not define is still refused.
        assert!(super::seat_model_or_session(
            &with_coder(r#"{ backend = "gone", model = "ornith" }"#),
            ShepherdSeat::Coder,
            &SeatModel::default()
        )
        .is_err());
        let blank = with_coder(r#"{ model = " " }"#);
        assert_eq!(
            seat_model(&blank, ShepherdSeat::Coder, &SeatModel::default()),
            Ok(SeatModel::default())
        );
    }
}
