//! The shepherd seat picker (#3370): a backend, then a model it serves, for
//! one seat, for this session.
//!
//! It opens on a bare `/settings shepherd-coder` or `/settings
//! shepherd-reviewer`, and, after Enter on either seat's row in `/settings`,
//! once `/settings` closes. Its first row is `session`, which follows what
//! this session runs; then comes each configured backend a member can run
//! ([`BackendConfig::is_http`]), in config order. A backend's models are
//! listed with `/model`'s own list, without load or unload. When they cannot
//! be listed, it asks for a model id, or, for a backend that declares one,
//! Enter for that backend's own.
//!
//! It changes nothing itself. A pick a member could not start on, as a run
//! would settle it now, is refused and the seat left as it was. The one
//! value it settles on is written by `/settings`' own writer, receipted, and
//! the session's own backend and model are never touched.

use crate::session_worker::PanelWindow;
use crate::settings_form::{Ask, Field};
use crate::shepherd_run::SeatValidation;
use newt_core::agentic::shepherd::redact_seat_diagnostic;
use newt_core::config::{BackendConfig, SeatModel, ShepherdSeat};
use newt_core::interaction_form;
use newt_core::interaction_surface::SurfaceInteraction;
use newt_policy::HumanQuestionOutcome;

/// The seat a bare `/settings <seat>` names. With a value it is the typed
/// setting, not the picker.
pub(crate) fn requested(tokens: &[&str]) -> Option<Field> {
    match tokens {
        ["settings", name] => {
            Field::from_token(name).filter(|field| field.shepherd_seat().is_some())
        }
        _ => None,
    }
}

/// What the operator chose while a plan was waiting for flock approval.
pub(crate) enum ApprovalRepair<T> {
    Ready(T),
    ThisSession,
    KeepPlanning,
}

/// Open the existing seat pickers from approval and recheck the live routes
/// after each edit. Choosing a seat never approves the waiting plan.
pub(crate) fn repair_before_approval(
    cfg: &newt_core::ResolvedConfig,
    session: &crate::BackendChoice,
    ask: Ask<'_>,
    open: &mut dyn FnMut(u16) -> Option<PanelWindow>,
) -> ApprovalRepair<crate::shepherd_run::SeatedRoles> {
    repair_loop(
        || crate::shepherd_run::validate_seats(cfg, session),
        ask,
        |field| run(field, cfg, session, ask, open),
    )
}

pub(super) fn repair_loop<T>(
    mut validate: impl FnMut() -> SeatValidation<T>,
    ask: Ask<'_>,
    mut edit: impl FnMut(Field) -> Vec<String>,
) -> ApprovalRepair<T> {
    let mut feedback = String::new();
    loop {
        let SeatValidation {
            seats: [coder, reviewer],
            flock,
        } = validate();
        let label = |seat, model: Result<SeatModel, String>| match model {
            Ok(model) => format!(
                "Configure {seat} · {}",
                redact_seat_diagnostic(&model.to_string())
            ),
            Err(problem) => format!("Configure {seat} · {}", redact_seat_diagnostic(&problem)),
        };
        let coder = label("coder", coder);
        let reviewer = label("reviewer", reviewer);
        let (body, proceed) = match &flock {
            Ok(_) => ("## Flock seats are configured".to_string(), "Return to plan approval"),
            Err(problem) => (
                format!(
                    "## Flock configuration needs attention\n\n{}\n\nImplementation in this session still requires plan approval.",
                    redact_seat_diagnostic(problem),
                ),
                "Continue without flock to plan approval",
            ),
        };
        let hint = if feedback.is_empty() {
            "Esc keeps the plan open".to_string()
        } else {
            format!("{feedback} · Esc keeps the plan open")
        };
        let menu = interaction_form::menu(
            format!("{body}\n\nChoose a backend and model for either seat."),
            hint,
            &[("1", &coder), ("2", &reviewer), ("3", proceed)],
        );
        let field = match crate::settings_form::ask_choice(ask, &menu).as_deref() {
            Some("1") => Field::ShepherdCoder,
            Some("2") => Field::ShepherdReviewer,
            Some("3") => return flock.map_or(ApprovalRepair::ThisSession, ApprovalRepair::Ready),
            _ => return ApprovalRepair::KeepPlanning,
        };
        feedback = redact_seat_diagnostic(&edit(field).join(" "));
    }
}

/// Pick `field`'s seat and set it. `session` is what this session runs now;
/// `open` gives the model list its window.
pub(crate) fn run(
    field: Field,
    cfg: &newt_core::ResolvedConfig,
    session: &crate::BackendChoice,
    ask: Ask<'_>,
    open: &mut dyn FnMut(u16) -> Option<PanelWindow>,
) -> Vec<String> {
    let Some(seat) = field.shepherd_seat() else {
        return Vec::new();
    };
    // What the seat runs now, by its own role file only, so a refused other
    // seat does not hide it.
    let (roles, _) = newt_core::agentic::shepherd::Roles::of_operator();
    let profile = match seat {
        ShepherdSeat::Coder => &roles.coder,
        ShepherdSeat::Reviewer => &roles.reviewer,
    };
    let own = SeatModel::new(profile.backend.as_deref(), profile.model.as_deref());
    let mut models = |backend: &BackendConfig, active: Option<&str>| {
        let mut choice = crate::backend_chooser::choice_for(backend)?;
        choice.active_model = active.map(str::to_string);
        let first = crate::models_panel::snapshot(&choice).map_err(|e| format!("{e:#}"))?;
        if first.0.is_empty() {
            return Err("it lists no models".to_string());
        }
        let window = open(crate::models_panel::panel_height());
        crate::models_panel::choose_from(&choice, first, false, window)
            .map(|picked| picked.map(|(model, _)| model))
            .map_err(|e| format!("{e:#}"))
    };
    settle(field, seat, cfg, session, &own, ask, &mut models)
}

/// The picker past its two reads, the seat's role file (`own`) and a
/// backend's models (`models`): ask, check the pick as a run would, and
/// store it only if a member could start on it.
fn settle(
    field: Field,
    seat: ShepherdSeat,
    cfg: &newt_core::ResolvedConfig,
    session: &crate::BackendChoice,
    own: &SeatModel,
    ask: Ask<'_>,
    models: &mut Models<'_>,
) -> Vec<String> {
    let current = newt_core::config::seat_model_or_session(cfg, seat, own)
        .ok()
        .map(|(model, _)| model);
    let offered = offered(&cfg.backends);
    let label = session_label(session);
    let Some(picked) = ask_seat(seat, &offered, &label, current.as_ref(), ask, models) else {
        return vec![format!("{}: cancelled", field.name())];
    };
    if let Err(why) = starts(&picked, cfg, session) {
        return vec![format!(
            "{}: unchanged — {}",
            field.name(),
            redact_seat_diagnostic(&why)
        )];
    }
    let via = format!("/settings {}", field.name());
    vec![
        match crate::settings_form::apply_and_record(field, &picked.to_string(), &via) {
            Ok(line) | Err(line) => line,
        },
    ]
}

/// Whether a member could start on `picked`, as a run would settle it now:
/// on the session's route for `session`
/// ([`follow_route`](crate::shepherd_run::follow_route)), else on the seat's
/// own backend as a member is told it ([`SeatModel::route`]). It must also
/// read back as itself once stored.
///
/// # Errors
/// Why a member could not start on it, or why it cannot be stored.
fn starts(
    picked: &SeatModel,
    cfg: &newt_core::ResolvedConfig,
    session: &crate::BackendChoice,
) -> Result<(), String> {
    if SeatModel::parse(&picked.to_string()).ok().as_ref() != Some(picked) {
        return Err(format!(
            "`{picked}` cannot be stored: a backend name or model id with a space in it"
        ));
    }
    crate::shepherd_run::seat_route(picked, cfg, session).map(drop)
}

/// The model step: a backend, and the seat's model on it now if it has one,
/// to the model picked (`None` when the operator backed out), or why no
/// model could be listed.
type Models<'a> = dyn FnMut(&BackendConfig, Option<&str>) -> Result<Option<String>, String> + 'a;

/// The menu, then the model step for a backend: the seat picked, or `None`
/// when the operator backed out anywhere.
fn ask_seat(
    seat: ShepherdSeat,
    offered: &[&BackendConfig],
    session: &str,
    current: Option<&SeatModel>,
    ask: Ask<'_>,
    models: &mut Models<'_>,
) -> Option<SeatModel> {
    let rows = rows(offered, session, current);
    let entries: Vec<(&str, &str)> = rows.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let menu = interaction_form::menu(
        format!("shepherd {} — this session", seat.as_str()),
        "Esc leaves it unchanged",
        &entries,
    );
    let row: usize = crate::settings_form::ask_choice(ask, &menu)?.parse().ok()?;
    if row == 1 {
        return Some(SeatModel::default());
    }
    let backend = *offered.get(row.checked_sub(2)?)?;
    let on_it = current.filter(|now| now.backend.as_deref() == Some(backend.name.as_str()));
    match models(backend, on_it.and_then(|now| now.model.as_deref())) {
        Ok(model) => model.map(|model| SeatModel::new(Some(&backend.name), Some(&model))),
        Err(why) => typed(seat, backend, &why, ask),
    }
}

/// The model step when the list cannot be read: a model id, or Enter for
/// the backend's own model when it declares one. A member must be told a
/// model, so for a backend that declares none Enter alone changes nothing.
fn typed(
    seat: ShepherdSeat,
    backend: &BackendConfig,
    why: &str,
    ask: Ask<'_>,
) -> Option<SeatModel> {
    let enter = backend.effective_model().map_or_else(
        || "it has no model of its own, so Enter alone changes nothing".to_string(),
        |model| format!("Enter alone runs its own, {model}"),
    );
    // A probe's error names the endpoint it tried, credential and all.
    let why = if newt_core::config::url_carries_secrets(&backend.endpoint) {
        "the reason names its endpoint, which carries a credential".to_string()
    } else {
        redact_seat_diagnostic(why)
    };
    let question = interaction_form::text_field(
        format!("shepherd {} — a model on {}", seat.as_str(), backend.name),
        format!(
            "its models could not be listed ({why}) · type a model id · {enter} · Esc leaves it unchanged"
        ),
    );
    let HumanQuestionOutcome::Answer(answer) = ask(&SurfaceInteraction::blocking(question)) else {
        return None;
    };
    let model = Some(answer.trim()).filter(|model| !model.is_empty());
    (model.is_some() || backend.effective_model().is_some())
        .then(|| SeatModel::new(Some(&backend.name), model))
}

/// Each configured backend a member can run and a seat can store, in config
/// order: a name with a space in it would not read back.
fn offered(backends: &[BackendConfig]) -> Vec<&BackendConfig> {
    backends
        .iter()
        .filter(|backend| backend.is_http() && !backend.name.contains(char::is_whitespace))
        .collect()
}

/// What this session runs, as its row says it: its backend by name, or by
/// endpoint when it has none (never one that carries a credential), and its
/// model.
fn session_label(session: &crate::BackendChoice) -> String {
    let backend = match session.name.as_str() {
        "" if newt_core::config::url_carries_secrets(&session.url) => {
            "an endpoint that carries a credential"
        }
        "" => &session.url,
        name => name,
    };
    let model = session
        .active_model
        .as_deref()
        .filter(|model| !model.trim().is_empty())
        .unwrap_or("no model of its own");
    format!("{backend} · {model}")
}

/// `session` first, then each offered backend with its wire kind and its
/// declared model, and `(current)` on what the seat runs now.
fn rows(
    offered: &[&BackendConfig],
    session: &str,
    current: Option<&SeatModel>,
) -> Vec<(String, String)> {
    let mark = |on: bool| if on { "  (current)" } else { "" };
    let follows = current.is_some_and(SeatModel::follows_session);
    let mut rows = vec![(
        "1".to_string(),
        format!(
            "session — what this session runs ({session}){}",
            mark(follows)
        ),
    )];
    rows.extend(offered.iter().enumerate().map(|(i, backend)| {
        let on = current.is_some_and(|seat| seat.backend.as_deref() == Some(backend.name.as_str()));
        let model = backend.effective_model().unwrap_or("no model of its own");
        (
            (i + 2).to_string(),
            format!(
                "{} — {} · {model}{}",
                backend.name,
                backend.kind_label(),
                mark(on)
            ),
        )
    }));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use newt_core::config::BackendOverride;
    use newt_core::BackendKind;
    use std::cell::{Cell, RefCell};

    #[test]
    fn approval_repairs_both_seats_and_returns_the_validated_routes() {
        let configured = Cell::new([false, false]);
        let answers = RefCell::new(["1", "2", "3"].into_iter());
        let prompts = RefCell::new(Vec::new());
        let ask = |interaction: &SurfaceInteraction| {
            prompts.borrow_mut().push(interaction.definition.clone());
            HumanQuestionOutcome::Answer(answers.borrow_mut().next().unwrap().into())
        };
        let outcome = repair_loop(
            || SeatValidation {
                flock: (configured.get() == [true, true])
                    .then_some("validated flock routes")
                    .ok_or_else(|| "invalid seat".into()),
                seats: configured.get().map(|valid| {
                    valid
                        .then(SeatModel::default)
                        .ok_or_else(|| "choose a backend".to_string())
                }),
            },
            &ask,
            |field| {
                let mut now = configured.get();
                match field {
                    Field::ShepherdCoder => now[0] = true,
                    Field::ShepherdReviewer => now[1] = true,
                    _ => panic!("not a flock seat"),
                }
                configured.set(now);
                vec!["Seat updated".into()]
            },
        );
        assert!(matches!(
            outcome,
            ApprovalRepair::Ready("validated flock routes")
        ));
        let prompts = prompts.into_inner();
        assert_eq!(prompts.len(), 3);
        assert!(prompts[0].markdown.contains("needs attention"));
        assert!(prompts[1].note.as_deref().unwrap().contains("Seat updated"));
        assert!(prompts[2].markdown.contains("Flock seats are configured"));
    }

    #[test]
    fn approval_repair_leaves_both_exit_paths_free_of_flock_routes() {
        for answer in [
            HumanQuestionOutcome::Cancelled,
            HumanQuestionOutcome::Answer("3".into()),
        ] {
            let ask = |_: &SurfaceInteraction| answer.clone();
            let outcome = repair_loop(
                || SeatValidation::<()> {
                    flock: Err("invalid seat".into()),
                    seats: [Err("coder route".into()), Err("reviewer route".into())],
                },
                &ask,
                |_| panic!("leaving the menu must not edit a seat"),
            );
            match answer {
                HumanQuestionOutcome::Cancelled => {
                    assert!(matches!(outcome, ApprovalRepair::KeepPlanning));
                }
                _ => assert!(matches!(outcome, ApprovalRepair::ThisSession)),
            }
        }
    }

    #[test]
    fn approval_preserves_aggregate_and_seat_diagnostics_without_credential_values() {
        let prompt = RefCell::new(String::new());
        let ask = |interaction: &SurfaceInteraction| {
            prompt.replace(newt_core::markup::plain::render(&interaction.definition));
            HumanQuestionOutcome::Cancelled
        };
        let result = repair_loop(
            || SeatValidation::<()> {
                flock: Err("the flock session route collides with http://user:secret@local".into()),
                seats: [
                    Err("choose a named backend for the coder model".into()),
                    Err("reviewer backend requires auth_token=secret-value".into()),
                ],
            },
            &ask,
            |_| panic!("cancelling cannot edit a seat"),
        );
        assert!(matches!(result, ApprovalRepair::KeepPlanning));
        let shown = prompt.into_inner();
        for wording in [
            "flock session route collides",
            "choose a named backend",
            "reviewer backend requires",
            "requires plan approval",
        ] {
            assert!(shown.contains(wording), "{shown}");
        }
        assert!(!shown.contains("secret"), "{shown}");
    }

    fn backend(
        name: &str,
        endpoint: &str,
        kind: Option<BackendKind>,
        model: Option<&str>,
    ) -> BackendConfig {
        BackendConfig {
            name: name.into(),
            endpoint: endpoint.into(),
            kind,
            model: model.map(Into::into),
            ..BackendConfig::default()
        }
    }

    /// `lab` and `bare` can run a member; `local` is embedded and `nowhere`
    /// has no endpoint, so neither can, and `my lab` could not be stored.
    fn backends() -> Vec<BackendConfig> {
        vec![
            backend("lab", "http://h:1", Some(BackendKind::Openai), Some("m")),
            backend(
                "local",
                "http://h:2",
                Some(BackendKind::Embedded),
                Some("tiny"),
            ),
            backend("nowhere", "", None, Some("x")),
            backend("bare", "http://h:3", None, None),
            backend("my lab", "http://h:4", None, Some("m")),
        ]
    }

    /// What a model step answers: a model or none, or why it could not list.
    type Listed<'a> = Result<Option<&'a str>, &'a str>;
    /// Each model step's backend, and the active model it was handed.
    type Calls = Vec<(String, Option<String>)>;

    /// Run the picker over [`backends`] with `answers` typed in order (`esc`
    /// backs out, as does running out) and a model step that answers
    /// `listed`. Returns the value picked, the model steps, and each question
    /// as the plain surface shows it.
    fn pick(
        answers: &[&str],
        current: Option<&SeatModel>,
        listed: Listed<'_>,
    ) -> (Option<String>, Calls, Vec<String>) {
        let asked = RefCell::new(Vec::new());
        let next = Cell::new(0);
        let ask = |interaction: &SurfaceInteraction| {
            asked
                .borrow_mut()
                .push(newt_core::markup::plain::render(&interaction.definition));
            let i = next.get();
            next.set(i + 1);
            match answers.get(i) {
                Some(&"esc") | None => HumanQuestionOutcome::Cancelled,
                Some(answer) => HumanQuestionOutcome::Answer((*answer).to_string()),
            }
        };
        let mut calls = Vec::new();
        let mut models = |backend: &BackendConfig, active: Option<&str>| {
            calls.push((backend.name.clone(), active.map(str::to_string)));
            listed
                .map(|model| model.map(str::to_string))
                .map_err(str::to_string)
        };
        let all = backends();
        let value = ask_seat(
            ShepherdSeat::Coder,
            &offered(&all),
            "dgx · qwen",
            current,
            &ask,
            &mut models,
        );
        (
            value.map(|seat| seat.to_string()),
            calls,
            asked.into_inner(),
        )
    }

    #[test]
    fn only_a_bare_seat_field_opens_the_picker() {
        assert_eq!(
            requested(&["settings", "shepherd-coder"]),
            Some(Field::ShepherdCoder)
        );
        assert_eq!(
            requested(&["settings", "SHEPHERD-REVIEWER"]),
            Some(Field::ShepherdReviewer)
        );
        // A value is the typed setting, and other fields are not seats.
        let not_the_picker: [&[&str]; 4] = [
            &["settings", "shepherd-coder", "session"],
            &["settings", "shepherd"],
            &["settings", "tools"],
            &["settings"],
        ];
        for typed in not_the_picker {
            assert_eq!(requested(typed), None, "{typed:?}");
        }
    }

    #[test]
    fn the_session_comes_first_then_each_backend_a_member_can_run() {
        let all = backends();
        let offered = offered(&all);
        assert_eq!(
            rows(&offered, "dgx · qwen", Some(&SeatModel::default())),
            vec![
                (
                    "1".to_string(),
                    "session — what this session runs (dgx · qwen)  (current)".to_string()
                ),
                ("2".to_string(), "lab — openai · m".to_string()),
                (
                    "3".to_string(),
                    "bare — auto · no model of its own".to_string()
                ),
            ]
        );
        // On a backend of its own, the mark is on that backend.
        let on_lab = rows(&offered, "s", Some(&SeatModel::new(Some("lab"), Some("q"))));
        assert!(!on_lab[0].1.contains("(current)"));
        assert!(on_lab[1].1.ends_with("  (current)"));
        assert!(!on_lab[2].1.contains("(current)"));
        // A seat whose setting is refused marks nothing.
        assert!(rows(&offered, "s", None)
            .iter()
            .all(|(_, row)| !row.contains("(current)")));
    }

    #[test]
    fn choosing_the_session_stores_session_and_lists_nothing() {
        let (value, calls, _) = pick(&["1"], None, Ok(Some("never")));
        assert_eq!(value.as_deref(), Some("session"));
        assert!(calls.is_empty());
    }

    #[test]
    fn a_served_model_is_stored_with_its_backend() {
        let follows = SeatModel::default();
        let (value, calls, _) = pick(&["2"], Some(&follows), Ok(Some("qwen")));
        assert_eq!(value.as_deref(), Some("backend=lab model=qwen"));
        assert_eq!(calls, vec![("lab".to_string(), None)]);
        // The seat's own model is the list's active row (where Enter changes
        // nothing) only on the seat's own backend.
        let on_lab = SeatModel::new(Some("lab"), Some("qwen"));
        let (_, calls, _) = pick(&["2"], Some(&on_lab), Ok(None));
        assert_eq!(calls, vec![("lab".to_string(), Some("qwen".to_string()))]);
        let (_, calls, _) = pick(&["3"], Some(&on_lab), Ok(None));
        assert_eq!(calls, vec![("bare".to_string(), None)]);
    }

    #[test]
    fn a_backend_that_cannot_list_takes_a_typed_id_or_its_own_model() {
        let refused = Err("connection refused");
        let (value, _, asked) = pick(&["2", " org/big:v2 "], None, refused);
        assert_eq!(value.as_deref(), Some("backend=lab model=org/big:v2"));
        assert!(asked[1].contains("(connection refused)"), "{}", asked[1]);
        // `lab` declares `m`, so Enter alone runs it.
        let (value, _, asked) = pick(&["2", ""], None, refused);
        assert_eq!(value.as_deref(), Some("backend=lab"));
        assert!(asked[1].contains("its own, m"), "{}", asked[1]);
        // `bare` declares none, and a member must be told one.
        let (value, _, asked) = pick(&["3", " "], None, refused);
        assert_eq!(value, None);
        assert!(asked[1].contains("no model of its own"), "{}", asked[1]);
        // A probe's error names the endpoint it tried, so one whose endpoint
        // carries a credential is not shown.
        let vault = backend("vault", "http://u:s3cret@h:5", None, Some("m"));
        let asked = RefCell::new(String::new());
        let ask = |interaction: &SurfaceInteraction| {
            asked.replace(newt_core::markup::plain::render(&interaction.definition));
            HumanQuestionOutcome::Cancelled
        };
        let why = "unreachable inference endpoint http://u:s3cret@h:5";
        assert_eq!(typed(ShepherdSeat::Coder, &vault, why, &ask), None);
        assert!(!asked.borrow().contains("s3cret"), "{}", asked.borrow());
        assert!(asked.borrow().contains("carries a credential"));
    }

    #[test]
    fn backing_out_anywhere_changes_nothing() {
        let (value, calls, _) = pick(&["esc"], None, Ok(Some("qwen")));
        assert_eq!((value, calls.len()), (None, 0));
        let (value, calls, _) = pick(&["2"], None, Ok(None));
        assert_eq!((value, calls.len()), (None, 1));
        let (value, _, _) = pick(&["2", "esc"], None, Err("refused"));
        assert_eq!(value, None);
    }

    /// What the picker stores is what a member could start on: each value
    /// it produces passes the route a run settles, and a pick that route
    /// refuses is refused here, before anything is stored: following a
    /// session whose server picks its model, a backend whose session flags
    /// bound a card to another model, or a name that would not read back.
    #[test]
    fn the_picker_stores_only_a_seat_a_member_can_start_on() {
        let config = newt_core::Config {
            backends: backends(),
            ..newt_core::Config::default()
        };
        let cfg = newt_core::ResolvedConfig::unrequested(config.clone());
        let session = crate::BackendChoice {
            declared: true,
            ..crate::BackendChoice::synthesized(
                "lab",
                "http://h:1".into(),
                BackendKind::Openai,
                Some("qwen".into()),
            )
        };
        let paths: [(&[&str], Listed<'_>); 6] = [
            (&["1"], Ok(None)),
            (&["2"], Ok(Some("qwen"))),
            (&["3"], Ok(Some("qwen"))),
            (&["2", "org/big:v2"], Err("x")),
            (&["2", ""], Err("x")),
            (&["3", "small"], Err("x")),
        ];
        for (answers, listed) in paths {
            let value = pick(answers, None, listed).0.expect("a value");
            let seat = SeatModel::parse(&value).unwrap();
            assert_eq!(starts(&seat, &cfg, &session), Ok(()), "{value}");
        }
        let server_picks = crate::BackendChoice::synthesized(
            "lab",
            "http://h:1".into(),
            BackendKind::Openai,
            None,
        );
        let refused = starts(&SeatModel::default(), &cfg, &server_picks).unwrap_err();
        assert!(refused.contains("/model"), "{refused}");
        // A backend of its own needs no model from the session.
        let own = SeatModel::new(Some("lab"), Some("qwen"));
        assert_eq!(starts(&own, &cfg, &server_picks), Ok(()));
        let flags = BackendOverride {
            name: Some("lab".into()),
            model: Some("m".into()),
            card: Some("c".into()),
            ..BackendOverride::default()
        };
        let lab = newt_core::Config {
            backends: vec![config.backends[0].clone()],
            ..newt_core::Config::default()
        };
        let carded =
            newt_core::ResolvedConfig::assemble_for_test(lab, &[], Some(flags.clone())).unwrap();
        let refused = starts(
            &SeatModel::new(Some("lab"), Some("qwen")),
            &carded,
            &session,
        )
        .unwrap_err();
        assert!(
            refused.contains("`--backend-card c` is bound to `m`"),
            "{refused}"
        );
        // Each is held to its own route: the flags shaped `lab`, so a seat on
        // `lab` is refused while one following a session on `bare` is not.
        let two = newt_core::Config {
            backends: vec![config.backends[0].clone(), config.backends[3].clone()],
            ..newt_core::Config::default()
        };
        let shaped = newt_core::ResolvedConfig::assemble_for_test(two, &[], Some(flags)).unwrap();
        let on_bare = crate::BackendChoice {
            declared: true,
            ..crate::BackendChoice::synthesized(
                "bare",
                "http://h:3".into(),
                BackendKind::Openai,
                Some("qwen".into()),
            )
        };
        assert_eq!(starts(&SeatModel::default(), &shaped, &on_bare), Ok(()));
        let refused = starts(&own, &shaped, &on_bare).unwrap_err();
        assert!(refused.contains("is bound to `m`"), "{refused}");
        let spaced = starts(&SeatModel::new(Some("my lab"), Some("m")), &cfg, &session);
        assert!(spaced.unwrap_err().contains("a space in it"));
    }

    /// Past its two reads, a pick a member could not start on is refused
    /// with the reason and nothing is stored. The session's row and the
    /// reason never show its endpoint's credential.
    #[test]
    fn a_refused_pick_leaves_the_seat_as_it_was() {
        let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
        let env = ShepherdSeat::Coder.env();
        newt_core::process_env::remove_var(env);
        let cfg = newt_core::ResolvedConfig::unrequested(newt_core::Config {
            backends: backends(),
            ..newt_core::Config::default()
        });
        let asked = RefCell::new(Vec::new());
        let ask = |interaction: &SurfaceInteraction| {
            let shown = newt_core::markup::plain::render(&interaction.definition);
            asked.borrow_mut().push(shown);
            HumanQuestionOutcome::Answer("1".to_string())
        };
        let mut lists = |_: &BackendConfig, _: Option<&str>| -> Result<Option<String>, String> {
            Err("the session row lists nothing".to_string())
        };
        let server_picks = crate::BackendChoice::synthesized(
            "",
            "http://u:s3cret@h:9".into(),
            BackendKind::Openai,
            None,
        );
        let own = SeatModel::default();
        let field = Field::ShepherdCoder;
        let lines = settle(
            field,
            ShepherdSeat::Coder,
            &cfg,
            &server_picks,
            &own,
            &ask,
            &mut lists,
        );
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with("shepherd-coder: unchanged — "),
            "{lines:?}"
        );
        assert!(lines[0].contains("/model"), "{lines:?}");
        assert_eq!(std::env::var(env).ok(), None);
        let asked = asked.into_inner();
        assert!(
            !format!("{lines:?}{asked:?}").contains("s3cret"),
            "{asked:?}"
        );
    }

    #[test]
    fn the_session_row_names_what_the_session_runs() {
        let mut session = crate::BackendChoice::synthesized(
            "dgx",
            "http://h:9".into(),
            BackendKind::Openai,
            Some("qwen".into()),
        );
        assert_eq!(session_label(&session), "dgx · qwen");
        session.name.clear();
        assert_eq!(session_label(&session), "http://h:9 · qwen");
        session.active_model = None;
        assert_eq!(session_label(&session), "http://h:9 · no model of its own");
        session.url = "https://svc:s3cret@proxy.example".into();
        assert_eq!(
            session_label(&session),
            "an endpoint that carries a credential · no model of its own"
        );
    }

    /// One writer, reached only past the check a run would make, and the
    /// session itself is never moved: the backend chooser's guard, for the
    /// same reason. The one model list offers no load or unload, since a
    /// seat only names a server.
    #[test]
    fn the_picker_writes_only_through_the_seat_writer() {
        let src = crate::production_source(include_str!("seat_picker.rs"));
        assert_eq!(src.matches("settings_form::apply_and_record(").count(), 1);
        assert_eq!(src.matches("models_panel::choose_from(").count(), 1);
        let squeezed: String = src.split_whitespace().collect();
        assert!(squeezed.contains("models_panel::choose_from(&choice,first,false,window)"));
        let at = |needle: &str| squeezed.find(needle).unwrap_or_else(|| panic!("{needle}"));
        assert!(at("starts(&picked,cfg,session)") < at("settings_form::apply_and_record("));
        for never in [
            "set_var(",
            "remove_var(",
            "apply_model_choice",
            "apply_backend_choice",
            "refresh_backend",
            "NEWT_PROVIDER",
            "NEWT_DGX_MODEL",
            "Config::resolve",
        ] {
            assert!(!src.contains(never), "{never}");
        }
    }

    /// Every door, the bare command, the `/settings` seat row and a seat row
    /// of `/flock tui`, opens this one picker through the one macro. Read through
    /// `slash_registry::production`, which keeps chat.rs's production code
    /// between its test items.
    #[test]
    fn both_doors_open_the_one_seat_picker() {
        let chat = crate::slash_registry::session_source();
        assert_eq!(chat.matches("crate::seat_picker::requested(").count(), 1);
        assert_eq!(chat.matches("crate::seat_picker::run(").count(), 1);
        assert_eq!(chat.matches("manage_seat!(").count(), 3);
        assert_eq!(chat.matches("Outcome::OpenPicker").count(), 1);
        assert!(!chat.contains("OpenTools"));
        // From `/settings`, the session is refreshed and its family profile
        // re-picked before the picker reads it, as every refresh funnel does.
        let squeezed: String = chat.split_whitespace().collect();
        assert_eq!(squeezed.matches("=walked_to_picker{").count(), 1);
        let door = squeezed
            .split_once("matchsettings_panel::run(")
            .and_then(|(_, after)| after.split_once("manage_seat!(field);"))
            .map_or("", |(before, _)| before);
        let at = |needle: &str| door.find(needle).unwrap_or_else(|| panic!("{needle}"));
        let route = at("refresh_backend(&self.env.cfg");
        let profile = at("repick_active_profile(&self.env.cfg,&self.backend.choice,&mutself.backend.active_profile");
        let subpanel = at("=walked_to_picker{");
        assert!(route < profile && profile < subpanel);
        assert!(at("surface.reload()?") < subpanel);
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
