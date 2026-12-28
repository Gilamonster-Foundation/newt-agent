//! **The RichTUI renderer for one interaction** (C2 of epic #1803, #1876).
//!
//! The whole of this module is the terminal half. The pure view model it
//! draws — rows, selection, answer — lives in
//! [`newt_core::interaction_view`], one crate down, where `ratatui` is not a
//! dependency and so a widget type in the model is a compile error rather
//! than something a source scan has to catch.
//!
//! This file is `rich-tui`-gated at its declaration in `lib.rs`, following
//! `transcript_pager`'s split: a lean binary must not carry a widget surface
//! it may never draw (`plain_scroller_tui.md`).

// ---------------------------------------------------------------------------
// The terminal half — the ONLY part that touches a TTY or names a widget.
//
// COMPILE-GATED to `rich-tui`, following `transcript_pager`'s split: everything
// above this line is the pure view model and stays compiled and unit-tested in
// every configuration, including lean. `ratatui`/`crossterm` are non-optional
// deps of this crate, so without this gate a lean binary would carry a widget
// surface it must never draw (`plain_scroller_tui.md`).
//
// INLINE DURING A TURN, NEVER AN ALTERNATE SCREEN OF ITS OWN. A Framed session
// lends rows of the screen its history is on (`framed_terminal.md`), and its
// frame stays in view around them. A form the operator's own command opens at
// the idle prompt may get an alternate screen (#3056). For any other request
// this is why it does not. `plain_scroller_tui.md` permits an
// alt-screen modal on RichTUI, but the carve-out is CONDITIONAL: "Operator-
// invoked and modal. It opens on an explicit command (`/transcript`), not
// ambiently, and never during a turn." An interaction prompt is model-
// triggered and happens DURING a turn, so it satisfies neither condition. The
// permitted shape is a transient `Viewport::Inline` region — the
// `config_panel` / #416 precedent, "TTY-only, no alternate screen".
// ---------------------------------------------------------------------------
#[cfg(all(unix, feature = "live-spill"))]
pub(crate) use terminal::MIN_DECISION_ROWS;
#[cfg(unix)]
pub(crate) use terminal::{plan_review, present_in, DialogHost};
pub(crate) use terminal::{present, reader_for_shared_decision, requested_rows, Layouts};

#[cfg(all(test, unix))]
pub(crate) use terminal::InlineGuard;

mod terminal {
    mod details;
    use crate::rich_input::{current_edit, Answer, Edit, TextField};
    use newt_core::interaction_view::{InteractionView, RowKind, ViewRow};
    use newt_core::markup::spans::Emphasis;

    use crate::modal::{
        window::{Layout, Pointer, Window},
        Detail, Regions,
    };
    use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    use newt_core::interaction_surface::{CommandReview, SurfaceInteraction};
    use newt_core::tty::raw_mode::RawModeGuard;
    use newt_core::tty::{ControlReader, Echo, PromptLine};
    use newt_interaction::{ControlKind, SemanticRole};
    use newt_policy::HumanQuestionOutcome;
    use ratatui::layout::Rect;
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span as TuiSpan};
    use ratatui::widgets::{Paragraph, Wrap};
    use std::cell::RefCell;
    use std::io;
    use std::time::Duration;

    /// Restore the terminal on EVERY exit path — return, error, panic.
    ///
    /// **RAII, not happy-path control flow**, and that distinction is the
    /// whole point. `config_panel::run` calls `enable_raw_mode()` and then
    /// `disable_raw_mode()` as a statement AFTER its loop closure: an error
    /// return is handled, but a panic unwinds straight past it and leaves the
    /// operator's terminal raw. `AltScreenGuard`'s doc records that the
    /// hand-rolled rollback it replaced "was itself one of the three leaks"
    /// (#1411). This is a Drop obligation so there is no path to forget.
    ///
    /// The guard is bound BEFORE the fallible call, the ordering
    /// `AltScreenGuard::enter` pays for: from that point the restore is owed
    /// regardless of what the next line does.
    pub(crate) struct InlineGuard {
        /// Restores EXACTLY the mode this frame found — see below.
        _raw: RawModeGuard,
    }

    impl InlineGuard {
        pub(crate) fn enter() -> io::Result<Self> {
            // **Not `crossterm::enable_raw_mode`**, and C2b (#1891) paid for
            // the difference. crossterm keeps ONE process-global "mode prior
            // to raw", so under nesting the inner `enter` is a no-op and the
            // inner `drop` restores GLOBALLY: the outer frame is still drawn
            // while the terminal is already cooked, its keyboard
            // line-buffered and kernel-echoed. `RawModeGuard` saves the
            // termios, so each frame restores what IT found and nesting
            // composes. `a_nested_frame_does_not_restore_the_terminal_early`
            // is the PTY test that caught this version doing it wrong.
            Ok(Self {
                _raw: RawModeGuard::enter()?,
            })
        }
    }

    /// A meaning, as this surface draws it.
    ///
    /// The one place `Emphasis` becomes a `Style`. Every role is told apart
    /// by a MODIFIER (bold, italic, dim, reversed), so the surface reads
    /// correctly on a `NO_COLOR` terminal without a second code path. The
    /// colour underneath is the theme's body text: without it the rows fell
    /// back to the terminal's own foreground inside a themed border.
    fn style_of(emphasis: Emphasis) -> Style {
        let text = crate::theme::style(newt_core::tty::theme::Role::Text);
        match emphasis {
            Emphasis::Plain => text,
            Emphasis::Strong | Emphasis::Heading(_) => text.add_modifier(Modifier::BOLD),
            Emphasis::Emphasis => text.add_modifier(Modifier::ITALIC),
            Emphasis::Code | Emphasis::Quote | Emphasis::Marker => text.add_modifier(Modifier::DIM),
            Emphasis::Struck => text.add_modifier(Modifier::CROSSED_OUT),
        }
    }

    /// The rows a boxed dialog draws: the view's, less what its border
    /// already says. The plain projection keeps both, because it has no
    /// border to say them.
    fn boxed_rows(view: &InteractionView) -> Vec<ViewRow> {
        let mut rows: Vec<ViewRow> = view
            .rows()
            .iter()
            // The legend along the bottom edge is the one key list.
            .filter(|row| {
                row.kind != RowKind::Note
                    || !matches!(row.spans.as_slice(), [span] if span.text == newt_core::tty::MODAL_CONTROL_HINT)
            })
            .cloned()
            .collect();
        // The title names the dialog.
        if let Some(span) = rows.first_mut().and_then(|row| row.spans.first_mut()) {
            if let Some(rest) = span.text.strip_prefix(crate::permissions::FREE_TEXT_PREFIX) {
                span.text = rest.to_string();
            }
        }
        rows
    }

    /// One view row as a styled ratatui line.
    fn line_of(row: &ViewRow, selected: Option<usize>) -> Line<'static> {
        let is_cursor = matches!(row.kind, RowKind::Option { index } if Some(index) == selected);
        let mut spans: Vec<TuiSpan<'static>> = Vec::new();
        // The cursor is a leading marker AND a reversed row: a reversed row
        // alone is invisible on a monochrome terminal that ignores it.
        if matches!(row.kind, RowKind::Option { .. }) {
            spans.push(TuiSpan::raw(if is_cursor { "> " } else { "  " }));
        }
        for span in &row.spans {
            let mut style = style_of(span.emphasis);
            if is_cursor {
                style = style.add_modifier(Modifier::REVERSED);
            }
            spans.push(TuiSpan::styled(span.text.clone(), style));
        }
        Line::from(spans)
    }

    fn initial_view(interaction: &SurfaceInteraction) -> InteractionView {
        let mut view = InteractionView::new(interaction);
        // A host-selected offered default matches the plain adapter. Without
        // one, permission and confirmation windows retain Deny/Cancel.
        let options: Vec<_> = interaction
            .definition
            .controls
            .iter()
            .filter_map(|control| match &control.kind {
                ControlKind::Choice { options } => Some(options.as_slice()),
                _ => None,
            })
            .flatten()
            .collect();
        let selected = interaction
            .default_choice()
            .and_then(|default| options.iter().position(|option| option.id == default.id))
            .or_else(|| {
                options
                    .iter()
                    .position(|option| option.role == SemanticRole::Deny)
            })
            .or_else(|| {
                options
                    .iter()
                    .position(|option| option.role == SemanticRole::Cancel)
            });
        if let Some(index) = selected {
            view.move_selection(index as isize);
        }
        view
    }

    fn physical_rows(row: &ViewRow, width: u16) -> usize {
        let text: String = line_of(row, None)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        newt_core::tty::wrap_line(&text, usize::from(width.max(1))).len()
    }

    /// The fewest rows a decision asks for on a terminal that has them.
    pub(crate) const MIN_DECISION_ROWS: u16 = 12;

    fn plan_approval(interaction: &SurfaceInteraction) -> bool {
        let [control] = interaction.definition.controls.as_slice() else {
            return false;
        };
        let ControlKind::Choice { options } = &control.kind else {
            return false;
        };
        let choices = newt_core::agentic::PLAN_APPROVAL_CHOICES;
        options.len() == choices.len()
            && options.iter().zip(choices).all(|(option, spec)| {
                option.id.as_str() == spec.id && option.role == spec.role && option.key == spec.key
            })
    }

    /// Attach the progress panel's literal rows to the local view only.
    #[cfg(unix)]
    pub(crate) fn plan_review(
        interaction: &SurfaceInteraction,
        rows: &[String],
    ) -> Option<SurfaceInteraction> {
        if !plan_approval(interaction) {
            return None;
        }
        let mut display = interaction.clone();
        display.pending_plan = (!rows.is_empty()).then(|| rows.into());
        Some(display)
    }

    pub(crate) fn requested_rows(
        interaction: &SurfaceInteraction,
        (cols, rows): (u16, u16),
    ) -> u16 {
        // Measuring does not need to load the operator's editing preference.
        let input = ModalInput::with_edit(interaction, Edit::default);
        if input.timeline() {
            if input.plan {
                // Keep prose above a long review readable. The steps scroll
                // independently inside the decision above its responses.
                return rows.div_ceil(2).max(16).min(rows);
            }
            // Measure at the dialog's actual width. Budget the handle, both
            // borders, the hint and a single set of responses. NewtUI leaves
            // half of the interior of a column for the request.
            let mut layout = Layout::choices(true, &input.labels());
            let mut window = layout.open();
            let plan = window.project(Rect::new(0, 0, cols, rows), input.selection(), |_| 0);
            let mut content = input.body_height(plan.area.width.saturating_sub(2));
            // Leave room for the first lines of a collapsed attempt without
            // letting a short command occupy half the terminal.
            if input.details.as_ref().is_some_and(|d| d.has_folded_body()) {
                content += 2;
            }
            let buttons = plan.response_rows();
            let content = u16::try_from(content).unwrap_or(u16::MAX);
            let required = content
                .saturating_add(1)
                .max(buttons)
                .saturating_add(buttons)
                .saturating_add(2);
            // Account for the layout's height inside the accordion. Leave
            // enough room to read the warning even on a short request.
            let loan = (u32::from(required) * u32::from(rows.saturating_sub(1)))
                .div_ceil(u32::from(plan.area.height.max(1)));
            let limit = if input.details.is_some() {
                rows.div_ceil(2).max(16).min(rows)
            } else {
                rows
            };
            return u16::try_from(loan)
                .unwrap_or(u16::MAX)
                .saturating_add(1)
                .max(rows.div_ceil(3).clamp(MIN_DECISION_ROWS, 24))
                .min(limit);
        }
        let body = input.body_height(cols.saturating_sub(2));
        // A focused review can switch between a row and a column.
        // Reserve space for either, plus the border and key hint.
        let controls = input.options.as_ref().map_or(1, Vec::len);
        let needed = u16::try_from(body + 3 + controls).unwrap_or(u16::MAX);
        // Keep some conversation in view for long reviews. On short terminals
        // leave enough room to read the command, paths and choices together.
        let limit = if interaction.command_review.is_some() {
            rows.div_ceil(2).max(16).min(rows)
        } else {
            rows
        };
        needed.min(limit)
    }

    /// Reacquiring a shared terminal creates a new reader, but keeps the same
    /// live dialog. Only one reader borrows it during a draw or input event.
    pub(crate) struct Layouts {
        main: Layout,
        inspect: Layout,
    }

    pub(crate) struct Windows<'a> {
        main: RefCell<Window<'a>>,
        inspect: RefCell<Window<'a>>,
    }

    impl Layouts {
        pub(crate) fn new(interaction: &SurfaceInteraction) -> Self {
            Self::for_input(&ModalInput::with_edit(interaction, Edit::default))
        }

        fn for_input(input: &ModalInput) -> Self {
            Self {
                main: if input.options.is_some() {
                    Layout::choices(input.timeline(), &input.labels())
                } else {
                    Layout::question(input.timeline())
                },
                inspect: Layout::viewer(),
            }
        }

        pub(crate) fn open(&mut self) -> Windows<'_> {
            Windows {
                main: RefCell::new(self.main.open()),
                inspect: RefCell::new(self.inspect.open()),
            }
        }
    }

    impl<'a> Windows<'a> {
        fn active(&self, input: &ModalInput) -> std::cell::RefMut<'_, Window<'a>> {
            if input.inspection.is_some() {
                self.inspect.borrow_mut()
            } else {
                self.main.borrow_mut()
            }
        }
    }

    #[cfg(test)]
    fn draw(frame: &mut ratatui::Frame, input: &mut ModalInput, waiting: Option<&str>) {
        let mut layouts = Layouts::for_input(input);
        let windows = layouts.open();
        let mut window = windows.active(input);
        draw_in(frame, input, waiting, &mut window);
    }

    fn draw_in(
        frame: &mut ratatui::Frame,
        input: &mut ModalInput,
        waiting: Option<&str>,
        window: &mut Window<'_>,
    ) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(files) = &mut input.files {
            files.draw(frame, window);
            return;
        }
        if let Some(inspection) = &mut input.inspection {
            inspection.draw_window(
                frame,
                window,
                &crate::modal::Chrome {
                    title: match &input.review {
                        Some(CommandReview::GitReadLoop { .. }) => "Git loop · read only",
                        Some(CommandReview::Script(_)) if input.show_command => {
                            "Invocation · Tab script"
                        }
                        Some(CommandReview::Script(script)) if script.browse_dir.is_some() => {
                            "Script source · Tab command · F2 browse files"
                        }
                        Some(CommandReview::Script(_)) => "Script source · Tab command",
                        None => "inspect pending request — no decision submitted",
                    },
                    subtitle: waiting.map(str::to_owned),
                    ..Default::default()
                },
            );
            return;
        }
        let selected = input.selection();
        let plan = window.project(frame.area(), selected, |width| input.body_height(width));
        input.button_rows = plan.response_rows();
        if !window.area().is_empty() {
            draw_contents(frame, input, waiting, window);
            window.scroll_to(input.scroll.into());
        }
        window.paint_choices(frame, selected, input.view.rows());
    }

    fn draw_contents(
        frame: &mut ratatui::Frame,
        input: &mut ModalInput,
        waiting: Option<&str>,
        window: &Window<'_>,
    ) {
        let area = window.area();
        let free_text = input.options.is_none();
        let regions = input.regions(area);
        let lines: Vec<Line<'static>> = input
            .rows
            .iter()
            .map(|row| line_of(row, input.selection()))
            .collect();
        let body = regions.body;
        let visible = usize::from(body.height);
        let total = input.body_height(body.width);
        let overflows = total > visible;
        input.scroll = input
            .scroll
            .min(u16::try_from(total.saturating_sub(visible)).unwrap_or(u16::MAX));
        let top = usize::from(input.scroll);
        let keys = if input.field.as_ref().is_some_and(TextField::editing) {
            "Enter send · Esc normal"
        } else if free_text {
            "Enter send · Esc cancel"
        } else if input.button_rows > 1 {
            "↑↓ select · Enter confirm · Esc cancel"
        } else {
            "←→ select · Enter confirm · Esc cancel"
        };
        // The legend is cut on the right, so the keys that answer and leave
        // are kept longest, then scrolling.
        let scroll = if overflows {
            " · PgUp/PgDn scroll"
        } else {
            ""
        };
        // A short pane or an intentionally shrunk review can scroll the
        // selected row off screen. Keep Enter's action on the fixed border.
        let action = if overflows && input.review.is_some() {
            input
                .selection()
                .and_then(|index| input.options.as_ref()?.get(index))
                .map(|option| {
                    format!(
                        "Enter confirms {}",
                        newt_core::markup::spans::Span::plain(&option.label).text
                    )
                })
        } else {
            None
        };
        let hint = if let Some(review) = &input.review {
            let what = match review {
                CommandReview::Script(_) => "script",
                CommandReview::GitReadLoop { .. } => "loop",
            };
            let controls = if overflows {
                "↑↓ choose · PgUp/PgDn · Esc back"
            } else {
                "↑↓ choose · Enter confirm · Esc"
            };
            let sizing = if input.resizable {
                " · drag top / Ctrl-Z zoom"
            } else {
                ""
            };
            format!("F4 review {what} · {controls}{sizing}")
        } else if let Some(choice) = input
            .selection()
            .filter(|&i| window.cropped(i))
            .and_then(|i| input.options.as_ref()?.get(i))
        {
            let label = newt_core::markup::spans::Span::plain(&choice.label).text;
            format!("Enter confirms {label} · Esc cancel{scroll} · F4 inspect")
        } else if let Some(field) = &input.field {
            format!(
                "{keys}{scroll} · {} · Ctrl-C exit · F4 inspect",
                field.label()
            )
        } else {
            format!("{keys}{scroll} · Ctrl-C exit · F4 inspect")
        };
        let arrows = if input.button_rows > 1 {
            "↑↓"
        } else {
            "←→"
        };
        let hint = if input.plan && input.resizable && hint.starts_with(keys) {
            let steps = if overflows { " · PgUp/PgDn plan" } else { "" };
            let history = if input.history_scroll {
                " · Shift+PgUp/PgDn history"
            } else {
                ""
            };
            format!("{arrows} · Enter · Esc{steps}{history} · Ctrl-Z zoom")
        } else if input.timeline() && input.resizable && input.review.is_none() {
            let full = format!("{hint} · Ctrl-Z zoom");
            let width = usize::from(regions.legend.width);
            if free_text || !hint.starts_with(keys) || newt_core::tty::str_width(&full) <= width {
                full
            } else {
                let compact = format!("{arrows} · Enter confirm · Esc cancel · Ctrl-Z zoom");
                if newt_core::tty::str_width(&compact) <= width {
                    compact
                } else {
                    format!("{arrows} · Enter · Esc · Ctrl-Z")
                }
            }
        } else {
            hint
        };
        // The shared edge, for the reason it exists: a prompt that has TAKEN
        // THE KEYBOARD should not be shaped like ordinary output.
        //
        // This does not break the monochrome contract documented on
        // `style_of`. That contract is "the surface reads correctly on a
        // NO_COLOR terminal without a second code path", and a border
        // satisfies it STRUCTURALLY — the box is drawn with glyphs, so it
        // survives a terminal that discards every colour. The hue is additive:
        // the rows still tell their roles apart by modifier alone, over the
        // theme's one body colour (`style_of`).
        regions.draw(
            frame,
            &crate::modal::Chrome {
                // A free-text question is not a list to pick from: its chrome
                // names the question and the keys that answer it, nothing
                // about selecting.
                title: if let Some(action) = action.as_deref() {
                    action
                } else if input.view.selected().is_some() {
                    "decision required"
                } else if free_text {
                    "question"
                } else {
                    "input required"
                },
                // A reader who cannot see the end should know there is one.
                subtitle: waiting.map(str::to_owned).or_else(|| {
                    overflows.then(|| {
                        format!(
                            "· lines {}–{} of {total}",
                            top + 1,
                            (top + visible).min(total)
                        )
                    })
                }),
                hint: Some(&hint),
            },
        );
        if free_text {
            let answer_area = regions.detail;
            // The chat prompt's own chevron and colours: this row is where
            // the operator types, the same as that one.
            let chevron = crate::rich_input::ECHO_CHEVRON;
            if let Some(field) = &input.field {
                field.draw(frame, answer_area, chevron);
            } else {
                let shown = input.echo.display(&input.answer);
                let fitted = newt_core::tty::fit_line(
                    &format!("{chevron}{shown}"),
                    usize::from(answer_area.width),
                );
                let shown = format!("{}{}{}", fitted.head, fitted.fade, fitted.ellipsis);
                // A row cut inside the chevron has no chevron left to colour, and
                // a byte offset into it can land inside the ellipsis.
                let (mark, typed) = match shown.strip_prefix(chevron) {
                    Some(typed) => (chevron, typed),
                    None => ("", shown.as_str()),
                };
                let role = |role| crate::theme::style(role);
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        TuiSpan::styled(
                            mark.to_string(),
                            role(newt_core::tty::theme::Role::Accent),
                        ),
                        TuiSpan::styled(typed.to_string(), role(newt_core::tty::theme::Role::Text)),
                    ])),
                    answer_area,
                );
                if answer_area.width > 0 && answer_area.height > 0 {
                    frame.set_cursor_position((
                        answer_area.x
                            + (newt_core::tty::str_width(&shown) as u16).min(answer_area.width - 1),
                        answer_area.y,
                    ));
                }
            }
        }
        let intro = input.intro_height(body.width);
        let shown = intro.saturating_sub(top).min(visible) as u16;
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .scroll((input.scroll, 0)),
            Rect {
                height: shown,
                ..body
            },
        );
        if let Some(details) = &mut input.details {
            let rest = Rect::new(body.x, body.y + shown, body.width, body.height - shown);
            details.draw(frame, rest, top.saturating_sub(intro));
        }
    }

    /// Present one interaction on the terminal and report what the operator
    /// did.
    ///
    /// Blocking; owns the terminal for its lifetime and hands it back on every
    /// exit path.
    ///
    /// Returns the outcome AND the canonical text, so the caller can commit
    /// it once the guard has erased the frame. Committing from in here would
    /// write into a region this function is about to clear.
    pub(crate) fn present(
        interaction: &SurfaceInteraction,
    ) -> io::Result<(HumanQuestionOutcome, String)> {
        let mut layouts = Layouts::new(interaction);
        let windows = layouts.open();
        #[cfg(unix)]
        let _mouse =
            crate::mouse::MouseCaptureGuard::enable_drag(crate::mouse::MouseSink::Stdout, true);
        let reader = inline_reader(interaction, &windows)?;
        run(reader)
    }

    fn inline_reader<'a, 'r>(
        interaction: &SurfaceInteraction,
        windows: &'a Windows<'r>,
    ) -> io::Result<ModalReader<'a, 'r>> {
        let guard = InlineGuard::enter()?;
        let (terminal, cleanup) = open_frame(interaction)?;
        let mut reader = ModalReader::new(terminal, interaction, cleanup, windows)?;
        reader._inline = Some(guard);
        Ok(reader)
    }

    /// The frame's rows, and who erases them when it closes: under the
    /// transcript when the arbiter can place them, the bottom rows otherwise
    /// (`inline_viewport::lease_below_transcript`). Called again on a resize.
    fn open_frame(
        interaction: &SurfaceInteraction,
    ) -> io::Result<(crate::inline_viewport::InlineTerm, Cleanup<'static>)> {
        let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
        let height = requested_rows(interaction, (cols, rows)).max(1);
        // #1950: through the ONE inline constructor. A permission frame that
        // will not open is a decision the operator never gets to make.
        // #1979: Shift, for `config_panel`'s reason — a permission frame opens
        // DURING a turn, over whatever is already pinned to the bottom.
        let lease = crate::inline_viewport::lease_below_transcript(
            height,
            newt_core::tty::OnCollision::Shift,
        )?;
        let cleanup = if lease.cursor_return().is_some() {
            Cleanup::Lease
        } else {
            Cleanup::Viewport
        };
        Ok((crate::inline_viewport::inline_terminal(lease)?, cleanup))
    }

    /// Same modal on the cockpit's saved real terminal. The presenter owns
    /// the row reservation and cleanup; this loop owns input until dismissal.
    #[cfg(unix)]
    pub(crate) fn present_in(
        terminal: crate::inline_viewport::InlineTerm,
        interaction: &SurfaceInteraction,
        host: impl DialogHost,
    ) -> io::Result<(HumanQuestionOutcome, String)> {
        let mut layouts = Layouts::new(interaction);
        let windows = layouts.open();
        let cleanup = Cleanup::Presenter(Box::new(host));
        let mut reader = ModalReader::new(terminal, interaction, cleanup, &windows)?;
        reader.input.resizable = interaction.command_review.is_some() || reader.input.timeline();
        run(reader)
    }

    struct ModalInput {
        view: InteractionView,
        /// [`boxed_rows`] of `view`, which never change while it is open.
        rows: Vec<ViewRow>,
        options: Option<Vec<newt_interaction::ChoiceOption>>,
        // Only a visible free-text control gets editing history, motions
        // and a selection. Decisions and masked answers keep their reader.
        field: Option<TextField>,
        answer: String,
        echo: Echo,
        scroll: u16,
        armed: bool,
        inspection: Option<crate::transcript_pager::OutputView>,
        // Keep each side's search and scroll position while comparing them.
        other_inspection: Option<crate::transcript_pager::OutputView>,
        inspection_text: String,
        review: Option<CommandReview>,
        details: Option<crate::reading::Sections>,
        plan: bool,
        history_scroll: bool,
        show_command: bool,
        resizable: bool,
        button_rows: u16,
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        files: Option<crate::approval_files::Files>,
    }

    impl ModalInput {
        fn new(interaction: &SurfaceInteraction) -> Self {
            Self::with_edit(interaction, current_edit)
        }

        fn with_edit(interaction: &SurfaceInteraction, edit: impl FnOnce() -> Edit) -> Self {
            let echo = newt_core::interaction_terminal::echo_for(&interaction.definition);
            let field = (echo == Echo::Chars
                && interaction.command_review.is_none()
                && matches!(interaction.definition.controls.as_slice(), [control] if matches!(control.kind, ControlKind::Text)))
                .then(|| TextField::new(edit()));
            let view = initial_view(interaction);
            let mut rows = boxed_rows(&view);
            if let Some(CommandReview::Script(script)) = &interaction.command_review {
                use newt_core::markup::spans::Span;
                let mut summary = vec![
                    format!("Script   {}", script.path),
                    format!("Folder   {}", script.cwd),
                ];
                match &script.source {
                    Ok(source) => {
                        summary.push(format!(
                            "Source   {} lines · F4 opens file",
                            source.lines().count()
                        ));
                        summary.extend(source.lines().take(4).enumerate().map(|(i, line)| {
                            let fitted = newt_core::tty::fit_line(line, 88);
                            format!(
                                "{:>4}  {}{}{}",
                                i + 1,
                                fitted.head,
                                fitted.fade,
                                fitted.ellipsis
                            )
                        }));
                    }
                    Err(reason) => summary.push(format!("Source unavailable · {reason}")),
                }
                rows.splice(
                    0..0,
                    summary.into_iter().map(|line| ViewRow {
                        kind: RowKind::Body,
                        spans: vec![Span::plain(line)],
                    }),
                );
            }
            let options = match interaction.definition.controls.as_slice() {
                [control] => match &control.kind {
                    ControlKind::Choice { options } => Some(options.clone()),
                    _ => None,
                },
                _ => None,
            };
            // The button group is the only interactive rendering of a
            // single choice, even if the longest caption doesn't fit.
            if options.is_some() {
                rows.retain(|row| !matches!(row.kind, RowKind::Option { .. }));
            }
            // A cursor initially at index zero is not a host-supplied default.
            // An affirmative choice needs an offered default or a deliberate pick.
            let armed = interaction.default_choice().is_some()
                || !options
                    .as_ref()
                    .and_then(|entries| entries.get(view.selected()?))
                    .is_some_and(|choice| choice.role == SemanticRole::Allow);
            let details = crate::reading::Sections::new(details::sections(interaction));
            let mut inspection_text = format!(
                "{}\n\n{}",
                interaction.definition.markdown,
                interaction.definition.note.as_deref().unwrap_or_default()
            );
            if let Some(sections) = &details {
                sections.append_inspection(&mut inspection_text);
            }
            Self {
                rows,
                view,
                options,
                field,
                answer: String::new(),
                echo,
                scroll: 0,
                armed,
                inspection: None,
                other_inspection: None,
                review: interaction.command_review.clone(),
                details,
                plan: plan_approval(interaction),
                history_scroll: false,
                show_command: false,
                resizable: false,
                button_rows: 1,
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                files: None,
                inspection_text,
            }
        }

        fn new_shared(interaction: &SurfaceInteraction) -> Self {
            Self {
                armed: false,
                ..Self::new(interaction)
            }
        }

        fn selection(&self) -> Option<usize> {
            let options = self.options.as_ref()?;
            if self.answer.is_empty() {
                return self.armed.then(|| self.view.selected()).flatten();
            }
            let id = newt_interaction::binding::resolve_typed(options, &self.answer)?;
            options.iter().position(|option| option.id == id)
        }

        /// The focused reviewer and text field use their own terminal loan.
        fn timeline(&self) -> bool {
            self.options.is_some() && self.review.is_none()
        }

        fn labels(&self) -> Vec<String> {
            if self.options.is_none() {
                return Vec::new();
            }
            self.view
                .rows()
                .iter()
                .filter(|row| matches!(row.kind, RowKind::Option { .. }))
                .map(|row| row.spans.iter().map(|span| span.text.as_str()).collect())
                .collect()
        }

        fn intro_height(&self, width: u16) -> usize {
            self.rows.iter().map(|row| physical_rows(row, width)).sum()
        }

        fn body_height(&self, width: u16) -> usize {
            self.intro_height(width) + self.details.as_ref().map_or(0, |d| d.height(width))
        }

        fn regions(&self, area: Rect) -> Regions {
            if self.options.is_none() {
                return Regions::new(area, Detail::Answer);
            }
            let mut regions = Regions::new(area, Detail::Preview(self.button_rows));
            // Position the legend above the entire pinned response group.
            regions.legend.y = regions.body.bottom();
            regions.detail.y = regions.legend.bottom();
            regions
        }

        fn open_inspection(&mut self, area: Rect) {
            let text = match &self.review {
                Some(CommandReview::GitReadLoop { command, cwd }) => {
                    let width = usize::from(area.width.saturating_sub(2).max(1));
                    let text = format!("Working directory\n{cwd}\n\nCommand\n{command}");
                    newt_core::notes_scan::neutralize_for_display(&text)
                        .lines()
                        .flat_map(|line| newt_core::tty::wrap_line(line, width))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
                Some(CommandReview::Script(script)) if self.show_command => {
                    format!("Working directory: {}\n\n{}", script.cwd, script.command)
                }
                Some(CommandReview::Script(script)) => {
                    let mut lines = vec![script.path.clone(), String::new()];
                    match &script.source {
                        Ok(source) => lines.extend(
                            source
                                .lines()
                                .enumerate()
                                .map(|(i, line)| format!("{:>5}  {}", i + 1, line)),
                        ),
                        Err(reason) => lines.push(format!("Source unavailable: {reason}")),
                    }
                    lines.join("\n")
                }
                None => {
                    let mut text = self.inspection_text.clone();
                    for label in self.labels() {
                        text.push('\n');
                        text.push_str(&label);
                    }
                    text
                }
            };
            self.inspection = Some(crate::transcript_pager::OutputView::new(
                newt_core::notes_scan::neutralize_for_display(&text).lines(),
            ));
        }

        fn window_event(&mut self, event: Event, window: &mut Window<'_>) -> Option<PromptLine> {
            let area = window.area();
            if let Event::Mouse(mouse) = event {
                let pointer = window.pointer(mouse);
                if let Some(details) = &mut self.details {
                    if pointer == Pointer::Body && self.inspection.is_none() && !window.folded() {
                        details.pointer(mouse);
                    } else {
                        details.cancel();
                    }
                }
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                if let Some(files) = &mut self.files {
                    if pointer != Pointer::Close {
                        files.mouse(mouse, pointer, area);
                        return None;
                    }
                }
                return match pointer {
                    Pointer::Close if self.inspection.is_some() => self.event(
                        Event::Key(event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
                        area,
                    ),
                    Pointer::Close => Some(PromptLine::Back),
                    Pointer::Preview(i) => {
                        let from = self.view.selected()?;
                        self.view.move_selection(i as isize - from as isize);
                        self.answer.clear();
                        self.armed = true;
                        None
                    }
                    Pointer::Chosen(i) => {
                        let offered = self.options.as_ref()?.get(i)?;
                        Some(PromptLine::Line(offered.id.as_str().to_owned()))
                    }
                    Pointer::Scroll { top, left } => {
                        if let Some(inspection) = &mut self.inspection {
                            inspection.scroll_to(top, left);
                        } else {
                            self.scroll = u16::try_from(top).unwrap_or(u16::MAX);
                        }
                        None
                    }
                    Pointer::Body => self.event(event, area),
                    _ => None,
                };
            }
            window.cancel_press();
            if let Some(details) = &mut self.details {
                details.cancel();
            }
            if let Event::Key(key) = event {
                if window.disclosure(key) {
                    return None;
                }
                if window.folded() && key.kind == KeyEventKind::Press {
                    match (key.code, key.modifiers) {
                        (KeyCode::Esc, _) => return Some(PromptLine::Back),
                        (KeyCode::Char('c' | 'd'), m) if m.contains(KeyModifiers::CONTROL) => {
                            return Some(PromptLine::Exit)
                        }
                        _ => {}
                    }
                    return None;
                }
            }
            if window.folded() {
                return None;
            }
            if self.inspection.is_none() && self.options.is_some() {
                if let Event::Key(mut key) = event {
                    if key.kind == KeyEventKind::Press && key.modifiers.is_empty() {
                        let body = self.regions(area).body;
                        if let Some(row) = self
                            .details
                            .as_mut()
                            .and_then(|d| d.key(key.code, body.width))
                        {
                            let header = self.intro_height(body.width) + row;
                            let top = usize::from(self.scroll);
                            if header < top || header + 1 >= top + usize::from(body.height) {
                                self.scroll = u16::try_from(header).unwrap_or(u16::MAX);
                            }
                            return None;
                        }
                    }
                    match key.code {
                        // A resize must not turn an invisible choice into a grant.
                        KeyCode::Enter
                            if !window.has_buttons() || (!self.armed && self.answer.is_empty()) =>
                        {
                            return None
                        }
                        KeyCode::Left | KeyCode::BackTab => key.code = KeyCode::Up,
                        KeyCode::Right | KeyCode::Tab => key.code = KeyCode::Down,
                        _ => {}
                    }
                    return self.event(Event::Key(key), area);
                }
            }
            self.event(event, area)
        }

        fn scroll_by(&mut self, area: Rect, delta: isize) {
            let body = self.regions(area).body;
            let last = self
                .body_height(body.width)
                .saturating_sub(body.height.into());
            let next = usize::from(self.scroll)
                .saturating_add_signed(delta)
                .min(last);
            self.scroll = u16::try_from(next).unwrap_or(u16::MAX);
        }

        fn event(&mut self, event: Event, area: Rect) -> Option<PromptLine> {
            // A wheel scroll must never move the pending permission selection.
            // Inside the reader and browser, arrows already scroll their content.
            let event = match event {
                Event::Mouse(mouse)
                    if self.review.is_some() && area.contains((mouse.column, mouse.row).into()) =>
                {
                    let delta = crate::reading::wheel(mouse.kind)?;
                    if self.inspection.is_none() {
                        self.scroll_by(area, delta);
                        return None;
                    }
                    let code = if delta < 0 {
                        KeyCode::Up
                    } else {
                        KeyCode::Down
                    };
                    Event::Key(event::KeyEvent::new(code, KeyModifiers::NONE))
                }
                event => event,
            };
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            if let Event::Key(key) = event {
                if let Some(files) = &mut self.files {
                    if files.key(key, usize::from(files.regions(area).body.height)) {
                        self.files = None;
                    }
                    return None;
                }
                if self.inspection.is_some()
                    && key.kind == KeyEventKind::Press
                    && key.code == KeyCode::F(2)
                {
                    if let Some(CommandReview::Script(newt_policy::permissions::ScriptReview {
                        browse_dir: Some((grant, relative)),
                        ..
                    })) = &self.review
                    {
                        match crate::approval_files::Files::open(grant, relative) {
                            Ok(files) => self.files = Some(files),
                            Err(error) => {
                                self.inspection =
                                    Some(crate::transcript_pager::OutputView::new([format!(
                                        "Folder unavailable: {error}"
                                    )]));
                            }
                        }
                    }
                    return None;
                }
            }
            if self.inspection.is_some()
                && matches!(self.review, Some(CommandReview::Script(_)))
                && matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press && key.code == KeyCode::Tab)
            {
                self.show_command = !self.show_command;
                std::mem::swap(&mut self.inspection, &mut self.other_inspection);
                if self.inspection.is_none() {
                    self.open_inspection(area);
                }
                return None;
            }
            if let Some(inspection) = &mut self.inspection {
                if let Event::Key(key) = event {
                    if inspection.key(
                        key,
                        usize::from(Regions::new(area, Detail::None).body.height),
                    ) {
                        self.inspection = None;
                        self.other_inspection = None;
                    }
                }
                return None;
            }
            if matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press && key.code == KeyCode::F(4))
            {
                self.show_command = false;
                self.open_inspection(area);
                return None;
            }
            if let Some(field) = &mut self.field {
                match &event {
                    Event::Paste(text) => {
                        field.paste(text);
                        return None;
                    }
                    Event::Mouse(mouse) => {
                        field.mouse(*mouse);
                        return None;
                    }
                    _ => {}
                }
            }
            if let Event::Paste(text) = event {
                self.answer
                    .extend(text.chars().filter(|ch| !ch.is_control()));
                return None;
            }
            let Event::Key(key) = event else {
                return None;
            };
            if key.kind != KeyEventKind::Press {
                return None;
            }
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            // Ctrl-C and Ctrl-D belong to the parent, as in the plain modal.
            if ctrl && matches!(key.code, KeyCode::Char('c' | 'd')) {
                return Some(PromptLine::Exit);
            }
            if let Some(field) = &mut self.field {
                if !matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) {
                    return match field.key(key) {
                        Answer::Accept => Some(PromptLine::Line(field.text().to_owned())),
                        Answer::Cancel => Some(PromptLine::Back),
                        Answer::Editing => None,
                    };
                }
            }
            match key.code {
                KeyCode::Esc => return Some(PromptLine::Back),
                KeyCode::Up | KeyCode::Down if self.options.is_some() => {
                    if let Some(selection) = self.selection() {
                        self.view.move_selection(
                            selection as isize - self.view.selected().unwrap_or(0) as isize,
                        );
                    }
                    self.answer.clear();
                    self.armed = true;
                    self.view
                        .move_selection(if key.code == KeyCode::Up { -1 } else { 1 });
                }
                KeyCode::PageUp | KeyCode::PageDown => {
                    // In a short decision window a fixed five-line step
                    // could jump right over part of the proposed change.
                    let step = self.regions(area).body.height.min(5) as isize;
                    self.scroll_by(
                        area,
                        if key.code == KeyCode::PageUp {
                            -step
                        } else {
                            step
                        },
                    );
                }
                KeyCode::Backspace => {
                    self.answer.pop();
                }
                KeyCode::Enter => {
                    let typed = std::mem::take(&mut self.answer);
                    let answer = match &self.options {
                        Some(options) if !typed.is_empty() => {
                            newt_interaction::binding::resolve_typed(options, &typed)
                                .map_or(typed, |id| id.as_str().to_string())
                        }
                        Some(_) if self.armed => self.view.answer_for_selection().unwrap_or(typed),
                        _ => typed,
                    };
                    return Some(PromptLine::Line(answer));
                }
                KeyCode::Char(typed) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                    self.answer.push(typed);
                }
                _ => {}
            }
            None
        }
    }

    /// The owner of the rows surrounding an open dialog.
    pub(crate) trait DialogHost {
        fn refit(&mut self, rows: u16) -> io::Result<crate::inline_viewport::InlineTerm>;

        fn has_history(&self) -> bool {
            false
        }

        fn scroll_history(&mut self, _event: &Event) -> io::Result<bool> {
            Ok(false)
        }
    }

    impl DialogHost for &crate::session_worker::PanelWindow {
        fn refit(&mut self, rows: u16) -> io::Result<crate::inline_viewport::InlineTerm> {
            self.remeasure(Some(rows));
            self.terminal()
        }
    }

    /// Who erases the frame's rows when the reader closes, and what a resize
    /// does to it.
    enum Cleanup<'a> {
        /// The cockpit presenter lent the rows and cleans them up. On a
        /// resize or a fold it measures them again, wherever they are.
        Presenter(Box<dyn DialogHost + 'a>),
        /// The arbiter placed the rows and erases them when the lease drops,
        /// returning the cursor to the transcript
        /// (`Terminal::lease_below_cursor`). A resize closes and re-opens the
        /// frame: a `Fixed` viewport never re-measures, and ratatui's own
        /// `resize`/`clear` run `ESC[J` to the end of the screen, through
        /// whatever holds the rows below.
        Lease,
        /// A bottom-anchored `Inline` viewport, kept for a terminal that does
        /// not answer the cursor query: ratatui's `clear` erases it on drop,
        /// and its own autoresize follows a resize.
        Viewport,
    }

    /// Pollable shared dialog: web verdicts and terminal answers keep their
    /// existing arbitration loop while drawing and decoding the same window.
    pub(crate) struct ModalReader<'a, 'r> {
        windows: &'a Windows<'r>,
        /// `None` only after a resize closed the frame and re-opening failed.
        terminal: Option<crate::inline_viewport::InlineTerm>,
        input: ModalInput,
        /// The rows the operator chose. Until then the request is measured,
        /// again whenever the terminal resizes.
        size: Option<newtui::layout::ModalSize>,
        interaction: SurfaceInteraction,
        cleanup: Cleanup<'a>,
        _raw: RawModeGuard,
        // The inline guard took raw mode first, so it must restore it LAST.
        _inline: Option<InlineGuard>,
    }

    impl<'a, 'r> ModalReader<'a, 'r> {
        fn new(
            terminal: crate::inline_viewport::InlineTerm,
            interaction: &SurfaceInteraction,
            cleanup: Cleanup<'a>,
            windows: &'a Windows<'r>,
        ) -> io::Result<Self> {
            Ok(Self {
                windows,
                terminal: Some(terminal),
                input: ModalInput::new(interaction),
                size: None,
                interaction: interaction.clone(),
                cleanup,
                _raw: RawModeGuard::enter()?,
                _inline: None,
            })
        }

        /// Have the presenter measure the rows the request needs now. A
        /// folded one keeps its header row, and the transcript has the others.
        fn refit(&mut self) -> io::Result<()> {
            let Cleanup::Presenter(host) = &mut self.cleanup else {
                return Ok(());
            };
            let rows = if self.windows.main.borrow().folded() {
                1
            } else if let Some(size) = self.size {
                size.requested()
            } else {
                requested_rows(&self.interaction, crossterm::terminal::size()?)
            };
            self.terminal = Some(host.refit(rows)?);
            Ok(())
        }
    }

    /// `panel` has the rows, when a cockpit lent them.
    pub(crate) fn reader_for_shared_decision<'a, 'r>(
        panel: Option<&'a crate::session_worker::PanelWindow>,
        interaction: &SurfaceInteraction,
        windows: &'a Windows<'r>,
    ) -> io::Result<ModalReader<'a, 'r>> {
        let mut reader = match panel {
            Some(panel) => {
                let cleanup = Cleanup::Presenter(Box::new(panel));
                ModalReader::new(panel.terminal()?, interaction, cleanup, windows)?
            }
            None => inline_reader(interaction, windows)?,
        };
        reader.input = ModalInput::new_shared(interaction);
        Ok(reader)
    }

    impl Drop for ModalReader<'_, '_> {
        fn drop(&mut self) {
            if let Cleanup::Viewport = self.cleanup {
                // A web verdict or unwind must erase the entire viewport
                // before its inline guard gives raw mode back. (A leased frame
                // is erased by its lease, when the terminal field drops.)
                if let Some(terminal) = &mut self.terminal {
                    let _ = terminal.clear();
                }
            }
        }
    }

    impl ControlReader for ModalReader<'_, '_> {
        fn poll(&mut self, timeout: Duration) -> io::Result<Option<PromptLine>> {
            let terminal = self
                .terminal
                .as_mut()
                .ok_or_else(|| io::Error::other("the interaction frame has no viewport"))?;
            let input = &mut self.input;
            input.history_scroll =
                matches!(&self.cleanup, Cleanup::Presenter(host) if host.has_history());
            let waiting = newt_core::tty::Terminal::operator_wait_line();
            let windows = self.windows;
            let mut window = windows.active(input);
            terminal.draw(|f| draw_in(f, input, waiting.as_deref(), &mut window))?;
            let area = terminal.get_frame().area();
            let Some(event) = newt_core::tty::input::next(timeout)? else {
                return Ok(None);
            };
            if let Cleanup::Presenter(host) = &mut self.cleanup {
                if host.scroll_history(&event)? {
                    window.cancel_press();
                    return Ok(None);
                }
            }
            let folded = window.folded();
            if matches!(event, Event::Resize(..)) {
                window.cancel_press();
            }
            if input.resizable {
                use newtui::layout::SizeKey;
                let sizing = match event {
                    // The one row left is not a size to grow or shrink from.
                    _ if folded => None,
                    Event::Mouse(mouse) => window.edge_size(mouse, area),
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        match (key.code, key.modifiers) {
                            (KeyCode::Up, KeyModifiers::SHIFT) => Some(SizeKey::Grow),
                            (KeyCode::Down, KeyModifiers::SHIFT) => Some(SizeKey::Shrink),
                            (KeyCode::Char('z'), KeyModifiers::CONTROL) => Some(SizeKey::Zoom),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                if let Some(intent) = sizing {
                    let mut size = self
                        .size
                        .unwrap_or(newtui::layout::ModalSize::new(area.height));
                    let changed = window.size_request(&mut size, intent, area.height);
                    drop(window);
                    if changed.is_some() {
                        self.size = Some(size);
                        self.refit()?;
                    }
                    return Ok(None);
                }
            }
            if let Event::Resize(..) = event {
                drop(window);
                match self.cleanup {
                    Cleanup::Presenter(_) => self.refit()?,
                    Cleanup::Lease => {
                        // Close, so the lease returns the cursor to the
                        // transcript; then re-open from there, on the
                        // resized screen.
                        self.terminal = None;
                        let (terminal, cleanup) = open_frame(&self.interaction)?;
                        self.terminal = Some(terminal);
                        self.cleanup = cleanup;
                    }
                    Cleanup::Viewport => {}
                }
                if !self.input.resizable {
                    self.input.scroll = 0;
                }
                return Ok(None);
            }
            let line = input.window_event(event, &mut window);
            let refolded = window.folded() != folded;
            drop(window);
            // More rows would only be empty ones around a window the operator
            // sized. The inspector's corner says nothing about the request.
            if !folded && self.windows.main.borrow().hand_sized() {
                self.size
                    .get_or_insert(newtui::layout::ModalSize::new(area.height));
            }
            if refolded {
                self.refit()?;
            }
            Ok(line)
        }
    }

    fn run(mut reader: ModalReader<'_, '_>) -> io::Result<(HumanQuestionOutcome, String)> {
        let canonical = reader.input.view.fallback().to_string();
        loop {
            let Some(line) = reader.poll(Duration::from_millis(250))? else {
                continue;
            };
            let outcome = match line {
                PromptLine::Line(answer) => HumanQuestionOutcome::Answer(answer),
                PromptLine::Back => HumanQuestionOutcome::Cancelled,
                PromptLine::Exit => HumanQuestionOutcome::ExitRequested,
                PromptLine::Eof => HumanQuestionOutcome::InputClosed,
            };
            return Ok((outcome, canonical));
        }
    }

    #[cfg(test)]
    mod decision_tests;

    #[cfg(test)]
    mod tests {
        use super::*;
        use newt_interaction::{
            ChoiceOption, Control, ControlId, ControlKind, InteractionDefinition, InteractionKind,
            OptionId, Requirement, SemanticRole,
        };

        fn interaction() -> SurfaceInteraction {
            SurfaceInteraction::blocking(InteractionDefinition::new(
                InteractionKind::Choice,
                "Connect the calendar MCP server to `calendar.example.test` so it can read the morning schedule.",
                vec![Control {
                    id: ControlId::new("decision").unwrap(),
                    kind: ControlKind::Choice { options: vec![
                        ("once", "a", "allow once", SemanticRole::Allow),
                        ("permanent", "A", "allow permanently (saved for future launches)", SemanticRole::Allow),
                        ("deny", "d", "deny", SemanticRole::Deny),
                    ].into_iter().map(|(id, key, label, role)| ChoiceOption {
                        id: OptionId::new(id).unwrap(), key: key.into(), label: label.into(), role, aliases: vec![],
                    }).collect() },
                    label: String::new(), requirement: Requirement::Required,
                }],
            ))
        }

        #[test]
        fn modal_default_selection_never_grants_authority() {
            let view = initial_view(&interaction());
            assert_eq!(view.answer_for_selection().as_deref(), Some("deny"));
        }

        #[test]
        fn an_allow_only_request_never_picks_its_first_grant_by_position() {
            let mut request = interaction();
            let ControlKind::Choice { options } = &mut request.definition.controls[0].kind else {
                unreachable!()
            };
            options.retain(|o| o.role == SemanticRole::Allow);
            let mut input = ModalInput::new(&request);
            let mut layouts = Layouts::for_input(&input);
            let windows = layouts.open();
            let mut window = windows.active(&input);
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 14)).unwrap();
            term.draw(|f| draw_in(f, &mut input, None, &mut window))
                .unwrap();
            let enter = key(KeyCode::Enter, KeyModifiers::NONE);
            assert_eq!(input.selection(), None);
            assert_eq!(input.window_event(enter.clone(), &mut window), None);
            assert_eq!(
                input.window_event(key(KeyCode::Char('a'), KeyModifiers::NONE), &mut window),
                None
            );
            assert_eq!(
                input.window_event(enter, &mut window),
                Some(PromptLine::Line("once".into()))
            );
        }

        #[test]
        fn a_resize_hiding_all_buttons_must_not_accept_a_pending_grant() {
            let request = interaction();
            let mut input = ModalInput::new(&request);
            let mut layouts = Layouts::for_input(&input);
            let windows = layouts.open();
            let mut window = windows.active(&input);
            let enter = key(KeyCode::Enter, KeyModifiers::NONE);
            input.event(
                key(KeyCode::Char('a'), KeyModifiers::NONE),
                Rect::new(0, 0, 80, 20),
            );
            assert_eq!(input.selection(), Some(0));
            for (w, h) in [(6, 10), (50, 3)] {
                let mut term =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
                term.draw(|f| draw_in(f, &mut input, None, &mut window))
                    .unwrap();
                assert_eq!(input.window_event(enter.clone(), &mut window), None);
            }
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 20)).unwrap();
            term.draw(|f| draw_in(f, &mut input, None, &mut window))
                .unwrap();
            assert_eq!(
                input.window_event(enter, &mut window),
                Some(PromptLine::Line("once".into()))
            );
        }

        #[test]
        fn a_folded_live_request_keeps_its_selection_and_needs_a_second_enter() {
            let mut input = ModalInput::new(&interaction());
            let mut layouts = Layouts::for_input(&input);
            let windows = layouts.open();
            let mut window = windows.active(&input);
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 20)).unwrap();
            for code in [KeyCode::F(6), KeyCode::Up, KeyCode::Enter] {
                term.draw(|f| draw_in(f, &mut input, None, &mut window))
                    .unwrap();
                assert_eq!(
                    input.window_event(key(code, KeyModifiers::NONE), &mut window),
                    None
                );
                assert_eq!(input.selection(), Some(2));
            }
            assert!(!window.folded());
            term.draw(|f| draw_in(f, &mut input, None, &mut window))
                .unwrap();
            assert_eq!(
                input.window_event(key(KeyCode::Enter, KeyModifiers::NONE), &mut window),
                Some(PromptLine::Line("deny".into()))
            );
        }

        /// #3808: long requests used to scroll the offered answers out of view.
        /// Check the same frame before and after scrolling, including the grip.
        #[test]
        fn decision_window_keeps_the_buttons_while_the_request_scrolls() {
            let _defaults = crate::modal::window::default_choice_fixture();
            let mut request = interaction();
            request.definition.markdown = (0..80).map(|i| format!("Detail {i}\n\n")).collect();
            let mut input = ModalInput::new(&request);
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(102, 14)).unwrap();
            let mut paint = |input: &mut ModalInput| {
                term.draw(|f| draw(f, input, None)).unwrap();
                term.backend()
                    .buffer()
                    .content
                    .chunks(102)
                    .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                    .collect::<Vec<_>>()
            };
            let before = paint(&mut input);
            assert!(before.iter().any(|line| line.contains("Detail 0")));
            assert_eq!(
                input.event(
                    key(KeyCode::PageDown, KeyModifiers::NONE),
                    Rect::new(0, 0, 102, 14)
                ),
                None
            );
            let after = paint(&mut input);
            assert!(!after.iter().any(|line| line.contains("Detail 0")));
            for rows in [before, after] {
                for label in input.labels() {
                    assert_eq!(
                        rows.iter().filter(|row| row.contains(&label)).count(),
                        1,
                        "{rows:?}"
                    );
                }
                assert!(rows
                    .iter()
                    .any(|row| row.contains('×') && row.contains("decision required")));
                assert!(rows.iter().any(|row| row.contains('◢')));
            }
            assert_eq!(input.selection(), Some(2));
        }

        #[test]
        fn a_short_review_can_page_through_every_milestone_in_both_directions() {
            let _defaults = crate::modal::window::default_choice_fixture();
            let issues: String = (1..=22)
                .map(|n| format!("    #{n:02}    none -> Release 9\n"))
                .collect();
            let form = SurfaceInteraction::blocking(newt_core::interaction_form::confirm(
                format!(
                    "Change issue milestones in Owner/Repo?\n\n    Issue    Current -> Proposed    (22 listed, 22 to change)\n{issues}"
                ),
                "",
                "Allow once",
                "Deny",
            ));
            let mut input = ModalInput::new(&form);
            let selected = input.selection();
            let mut layouts = Layouts::new(&form);
            let windows = layouts.open();
            let mut window = windows.active(&input);
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 10)).unwrap();
            for direction in [KeyCode::PageDown, KeyCode::PageUp] {
                let mut seen = String::new();
                for _ in 0..30 {
                    term.draw(|frame| draw_in(frame, &mut input, None, &mut window))
                        .unwrap();
                    for cell in &term.backend().buffer().content {
                        seen.push_str(cell.symbol());
                    }
                    let before = input.scroll;
                    assert_eq!(
                        input.window_event(key(direction, KeyModifiers::NONE), &mut window),
                        None
                    );
                    assert_eq!(input.selection(), selected);
                    if before == input.scroll {
                        break;
                    }
                }
                for issue in issues.lines() {
                    assert!(seen.contains(issue.trim()), "{direction:?} skipped {issue}");
                }
            }
        }

        #[test]
        fn operator_wait_status_replaces_working_for_the_open_prompt() {
            let mut input = ModalInput::new(&interaction());
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 12)).unwrap();
            for waiting in [None, Some("waiting for operator — 125s elapsed"), None] {
                terminal
                    .draw(|frame| draw(frame, &mut input, waiting))
                    .unwrap();
                let text: String = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect();
                assert_eq!(
                    text.contains("waiting for operator — 125s elapsed"),
                    waiting.is_some(),
                    "{text}"
                );
                assert!(!text.contains("still working"));
                assert!(
                    text.contains("[d]eny"),
                    "the decision remains usable: {text}"
                );
            }
        }

        #[test]
        fn modal_height_counts_wrapped_reason_and_every_choice() {
            let view = InteractionView::new(&interaction());
            let height = requested_rows(&interaction(), (30, 60));
            assert!(
                height > view.rows().len() as u16 + 2,
                "a narrow window must reserve the wrapped reason and choices"
            );
        }

        fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
            Event::Key(crossterm::event::KeyEvent::new(code, modifiers))
        }

        #[test]
        fn modal_input_enter_defaults_to_deny() {
            let mut input = ModalInput::new(&interaction());
            assert_eq!(
                input.event(
                    key(KeyCode::Enter, KeyModifiers::NONE),
                    Rect::new(0, 0, 80, 24)
                ),
                Some(newt_core::tty::PromptLine::Line("deny".into()))
            );
        }

        #[test]
        fn script_review_can_reach_the_end_of_a_wide_line_and_return_to_it_after_tab() {
            let mut request = interaction();
            request.command_review = Some(CommandReview::Script(
                newt_policy::permissions::ScriptReview {
                    path: "/project/check.sh".into(),
                    cwd: "/project".into(),
                    command: "bash check.sh".into(),
                    source: Ok(format!("head\n{}終 END_OF_LINE", "x".repeat(73_000))),
                    browse_dir: None,
                },
            ));
            let area = Rect::new(0, 0, 80, 14);
            let mut input = ModalInput::new(&request);
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 14)).unwrap();
            let mut read = |keys: &[KeyCode]| {
                for code in keys {
                    assert_eq!(input.event(key(*code, KeyModifiers::NONE), area), None);
                }
                terminal
                    .draw(|frame| draw(frame, &mut input, None))
                    .unwrap();
                terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>()
            };
            let initial = read(&[KeyCode::F(4)]);
            assert!(initial.contains("head") && !initial.contains("END_OF_LINE"));
            assert!(
                initial.contains('◀') && initial.contains('▶'),
                "wide lines need a bottom scrollbar"
            );
            let mut search = "/END_OF".chars().map(KeyCode::Char).collect::<Vec<_>>();
            search.push(KeyCode::Enter);
            assert!(read(&search).contains("END_OF_LINE"));
            assert!(read(&[KeyCode::Tab]).contains("bash check.sh"));
            assert!(read(&[KeyCode::Tab]).contains("END_OF_LINE"));
            assert!(initial.contains("→ more"));
            assert_eq!(read(&[KeyCode::Home]), initial);
        }

        #[test]
        fn review_git_loop_starts_at_its_wrapped_content_height() {
            let form = crate::permissions::git_read_loop_form(
                r#"for d in */; do d=${d%/}; if [ -e "$d/.git" ]; then printf '\n=== %s ===\n' "$d"; git -C "$d" worktree list --porcelain; fi; done"#,
                "/project",
            );
            assert_eq!(requested_rows(&form, (102, 59)), 13);
            assert!(requested_rows(&form, (50, 59)) > 13);
        }

        #[test]
        fn review_git_loop_leaves_room_for_history_above_a_long_report() {
            let form = crate::permissions::git_read_loop_form(
                &"git -C \"$d\" worktree list --porcelain\n".repeat(70),
                "/project",
            );
            assert_eq!(requested_rows(&form, (102, 59)), 30);
            assert_eq!(requested_rows(&form, (80, 24)), 16);
            assert_eq!(requested_rows(&form, (80, 10)), 10);
        }

        #[test]
        fn review_git_loop_scrolling_keeps_choices_in_view_and_selection_keeps_place() {
            let form = crate::permissions::git_read_loop_form(
                &"git -C \"$d\" worktree list --porcelain\n".repeat(70),
                "/project",
            );
            let mut input = ModalInput::new(&form);
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 16)).unwrap();
            for (code, selected) in [
                (KeyCode::PageDown, "> Allow once"),
                (KeyCode::Down, "> Deny"),
            ] {
                assert_eq!(
                    input.event(key(code, KeyModifiers::NONE), Rect::new(0, 0, 80, 16)),
                    None
                );
                terminal
                    .draw(|frame| draw(frame, &mut input, None))
                    .unwrap();
                let choices: String = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    // A forced column spans both response rows.
                    .skip((15 - usize::from(input.button_rows)) * 80)
                    .take(usize::from(input.button_rows) * 80)
                    .map(|cell| cell.symbol())
                    .collect();
                assert!(
                    choices.contains(selected)
                        && choices.contains("Allow once")
                        && choices.contains("Deny"),
                    "{choices}"
                );
                assert_eq!(input.scroll, 5);
            }
        }

        #[test]
        fn review_git_loop_keeps_the_enter_action_visible_on_short_screens() {
            let source = format!(
                "for d in */; do{}git -C \"$d\" worktree list; done",
                "\n".repeat(24)
            );
            let form = crate::permissions::git_read_loop_form(&source, "/project");
            let mut input = ModalInput::new(&form);
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(50, 8)).unwrap();
            for (code, expected) in [
                (KeyCode::PageDown, "Enter confirms Allow once"),
                (KeyCode::Down, "Enter confirms Deny"),
                (KeyCode::PageUp, "Enter confirms Deny"),
            ] {
                assert_eq!(
                    input.event(key(code, KeyModifiers::NONE), Rect::new(0, 0, 50, 8)),
                    None
                );
                terminal
                    .draw(|frame| draw(frame, &mut input, None))
                    .unwrap();
                let title: String = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .take(50)
                    .map(|cell| cell.symbol())
                    .collect();
                assert!(title.contains(expected), "{title}");
            }
        }

        #[test]
        fn script_review_wheel_scrolls_the_request_without_selecting_an_answer() {
            use crossterm::event::{MouseEvent, MouseEventKind};
            let form = crate::permissions::git_read_loop_form(
                &"git -C \"$d\" worktree list\n".repeat(30),
                "/project",
            );
            let mut input = ModalInput::new(&form);
            let selected = input.selection();
            let area = Rect::new(0, 5, 64, 12);
            for (row, expected) in [(1, 0), (8, 1)] {
                let wheel = MouseEvent {
                    row,
                    column: 10,
                    kind: MouseEventKind::ScrollDown,
                    modifiers: KeyModifiers::NONE,
                };
                assert_eq!(input.event(Event::Mouse(wheel), area), None);
                assert_eq!(input.scroll, expected);
                assert_eq!(input.selection(), selected);
            }
        }

        #[test]
        fn inspecting_a_pending_decision_never_answers_or_changes_it() {
            let mut input = ModalInput::new(&interaction());
            let area = Rect::new(0, 0, 40, 10);
            input.event(key(KeyCode::Char('a'), KeyModifiers::NONE), area);
            assert_eq!(
                input.event(key(KeyCode::F(4), KeyModifiers::NONE), area),
                None
            );
            assert!(input.inspection.is_some());
            for code in [KeyCode::Enter, KeyCode::Char('d'), KeyCode::Down] {
                assert_eq!(input.event(key(code, KeyModifiers::NONE), area), None);
            }
            assert_eq!(
                input.event(key(KeyCode::Esc, KeyModifiers::NONE), area),
                None
            );
            assert!(input.inspection.is_none());
            assert_eq!(input.answer, "a");
            assert_eq!(
                input.event(key(KeyCode::Enter, KeyModifiers::NONE), area),
                Some(PromptLine::Line("once".into()))
            );
        }

        #[cfg(any(target_os = "macos", target_os = "linux"))]
        #[test]
        fn script_review_browses_a_real_sibling_without_answering_the_prompt() {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            std::fs::write(root.join("helper.sh"), "echo helper-body").unwrap();
            let mut request = interaction();
            request.command_review = Some(CommandReview::Script(
                newt_policy::permissions::ScriptReview {
                    path: root.join("script.sh").display().to_string(),
                    cwd: root.display().to_string(),
                    command: "bash script.sh".into(),
                    source: Ok("echo snapshot-body".into()),
                    browse_dir: Some((root.display().to_string(), ".".into())),
                },
            ));
            let area = Rect::new(0, 0, 90, 26);
            let mut input = ModalInput::new(&request);
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 26)).unwrap();
            let mut render = |input: &mut ModalInput| {
                terminal.draw(|frame| draw(frame, input, None)).unwrap();
                terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>()
            };
            assert!(render(&mut input).contains("F4 review script"));
            for (code, visible) in [
                (KeyCode::F(4), "snapshot-body"),
                (KeyCode::Tab, "bash script.sh"),
                (KeyCode::F(2), "helper.sh"),
                (KeyCode::Enter, "helper-body"),
                (KeyCode::Esc, "helper.sh"),
                (KeyCode::Esc, "bash script.sh"),
                (KeyCode::Esc, "F4 review script"),
            ] {
                assert_eq!(input.event(key(code, KeyModifiers::NONE), area), None);
                assert!(render(&mut input).contains(visible), "{visible}");
            }
            assert_eq!(
                input.event(key(KeyCode::Enter, KeyModifiers::NONE), area),
                Some(PromptLine::Line("deny".into()))
            );
        }

        #[test]
        fn publication_choices_put_yes_on_the_left_and_escape_cancels() {
            use newt_policy::permissions::PUBLICATION_CHOICES;
            let _defaults = crate::modal::window::default_choice_fixture();
            let form = crate::permissions::choice_form("Publish?", &PUBLICATION_CHOICES);
            let snapshot = screen(&form, 103, 20, 0);
            let row = snapshot
                .lines()
                .find(|row| row.contains("[y]es — Allow once (default)"))
                .unwrap_or_else(|| panic!("{snapshot}"));
            assert!(
                row.split_once("[y]es").unwrap().1.contains("[n]o — Deny"),
                "{snapshot}"
            );
            for (move_to_no, keypress, expected) in [
                (false, KeyCode::Enter, PromptLine::Line("allow_once".into())),
                (true, KeyCode::Enter, PromptLine::Line("deny".into())),
                (false, KeyCode::Esc, PromptLine::Back),
            ] {
                let mut input = ModalInput::new(&form);
                let mut layouts = Layouts::for_input(&input);
                let windows = layouts.open();
                let mut window = windows.active(&input);
                let mut term =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(103, 20)).unwrap();
                term.draw(|f| draw_in(f, &mut input, None, &mut window))
                    .unwrap();
                if move_to_no {
                    assert_eq!(
                        input.window_event(key(KeyCode::Right, KeyModifiers::NONE), &mut window),
                        None
                    );
                }
                assert_eq!(
                    input.window_event(key(keypress, KeyModifiers::NONE), &mut window),
                    Some(expected)
                );
            }
        }

        #[test]
        fn modal_input_enter_uses_the_configured_offered_default() {
            for expected in ["once", "deny"] {
                let interaction =
                    interaction().with_default_option(OptionId::new(expected).unwrap());
                let mut input = ModalInput::new(&interaction);
                assert_eq!(input.view.answer_for_selection().as_deref(), Some(expected));
                assert_eq!(
                    input.event(
                        key(KeyCode::Enter, KeyModifiers::NONE),
                        Rect::new(0, 0, 80, 24)
                    ),
                    Some(PromptLine::Line(expected.into()))
                );
            }
        }

        #[test]
        fn modal_input_ignores_an_unoffered_default() {
            let interaction = interaction().with_default_option(OptionId::new("absent").unwrap());
            let mut input = ModalInput::new(&interaction);
            assert_eq!(
                input.event(
                    key(KeyCode::Enter, KeyModifiers::NONE),
                    Rect::new(0, 0, 80, 24)
                ),
                Some(PromptLine::Line("deny".into()))
            );
        }

        #[test]
        fn modal_input_preserves_case_sensitive_permanent_grants() {
            for (typed, modifiers, expected) in [
                ('a', KeyModifiers::NONE, "once"),
                ('A', KeyModifiers::SHIFT, "permanent"),
            ] {
                let mut input = ModalInput::new(&interaction());
                assert_eq!(
                    input.event(
                        key(KeyCode::Char(typed), modifiers),
                        Rect::new(0, 0, 80, 24)
                    ),
                    None,
                    "an accelerator selects; Enter confirms without leaking to the next prompt"
                );
                assert_eq!(
                    input.event(
                        key(KeyCode::Enter, KeyModifiers::NONE),
                        Rect::new(0, 0, 80, 24)
                    ),
                    Some(newt_core::tty::PromptLine::Line(expected.into())),
                    "permanent approval must require its distinct accelerator"
                );
            }
        }

        #[test]
        fn modal_input_confirmation_never_defaults_to_yes() {
            let interaction = SurfaceInteraction::blocking(newt_core::interaction_form::confirm(
                "Delete this conversation?",
                "",
                "yes",
                "no",
            ));
            let mut input = ModalInput::new(&interaction);
            assert_eq!(
                input.event(
                    key(KeyCode::Enter, KeyModifiers::NONE),
                    Rect::new(0, 0, 80, 24)
                ),
                Some(PromptLine::Line("no".into()))
            );
        }

        #[test]
        fn modal_input_resolves_complete_numbered_keys_and_aliases() {
            let menu = SurfaceInteraction::blocking(newt_core::interaction_form::menu(
                "Choose a setting",
                "",
                &[("1", "first"), ("10", "tenth"), ("11", "eleventh")],
            ));
            let confirm = SurfaceInteraction::blocking(newt_core::interaction_form::confirm(
                "Continue?",
                "",
                "yes",
                "no",
            ));
            for (interaction, typed, expected) in [
                (&menu, "10", "10"),
                (&menu, "11", "11"),
                (&confirm, "Y", "yes"),
            ] {
                let mut input = ModalInput::new(interaction);
                for ch in typed.chars() {
                    assert_eq!(
                        input.event(
                            key(KeyCode::Char(ch), KeyModifiers::NONE),
                            Rect::new(0, 0, 80, 24)
                        ),
                        None
                    );
                }
                assert_eq!(
                    input.event(
                        key(KeyCode::Enter, KeyModifiers::NONE),
                        Rect::new(0, 0, 80, 24)
                    ),
                    Some(PromptLine::Line(expected.into()))
                );
            }
        }

        #[test]
        fn modal_input_shared_decision_waits_for_explicit_selection() {
            let mut input = ModalInput::new_shared(&interaction());
            let area = Rect::new(0, 0, 80, 24);
            assert_eq!(input.selection(), None);
            assert_eq!(
                input.event(key(KeyCode::Enter, KeyModifiers::NONE), area),
                Some(PromptLine::Line(String::new()))
            );
            assert_eq!(
                input.event(key(KeyCode::Char('A'), KeyModifiers::SHIFT), area),
                None
            );
            assert_eq!(
                input.event(key(KeyCode::Enter, KeyModifiers::NONE), area),
                Some(PromptLine::Line("permanent".into()))
            );
        }

        #[test]
        fn modal_input_keeps_back_and_exit_distinct_from_answers() {
            for (code, modifiers, expected) in [
                (
                    KeyCode::Esc,
                    KeyModifiers::NONE,
                    newt_core::tty::PromptLine::Back,
                ),
                (
                    KeyCode::Char('c'),
                    KeyModifiers::CONTROL,
                    newt_core::tty::PromptLine::Exit,
                ),
                (
                    KeyCode::Char('d'),
                    KeyModifiers::CONTROL,
                    newt_core::tty::PromptLine::Exit,
                ),
            ] {
                let mut input = ModalInput::new(&interaction());
                assert_eq!(
                    input.event(key(code, modifiers), Rect::new(0, 0, 80, 24)),
                    Some(expected)
                );
            }
        }

        /// Visible text controls used to append every character, even after
        /// moving left to correct a word. Check both a question and a form.
        #[test]
        fn embedded_editor_inserts_in_the_middle_of_questions_and_form_fields() {
            for form in [
                crate::permissions::free_text_form("Name this task"),
                newt_core::interaction_form::text_field("Deployment label", "Optional"),
            ] {
                let interaction = SurfaceInteraction::blocking(form);
                let mut input = ModalInput::new(&interaction);
                let area = Rect::new(0, 0, 60, 12);
                for code in [
                    KeyCode::Char('a'),
                    KeyCode::Char('c'),
                    KeyCode::Left,
                    KeyCode::Char('b'),
                ] {
                    assert_eq!(input.event(key(code, KeyModifiers::NONE), area), None);
                }
                assert_eq!(
                    input.event(key(KeyCode::Enter, KeyModifiers::NONE), area),
                    Some(PromptLine::Line("abc".into()))
                );
            }
        }

        #[test]
        fn modal_input_edits_and_submits_free_text_without_consuming_ordinary_letters() {
            let interaction =
                SurfaceInteraction::blocking(crate::permissions::free_text_form("Name this task"));
            let mut input = ModalInput::new(&interaction);
            let area = Rect::new(0, 0, 80, 24);
            for code in [
                KeyCode::Char('a'),
                KeyCode::Char('é'),
                KeyCode::Char('x'),
                KeyCode::Backspace,
                KeyCode::Up,
                KeyCode::Down,
                KeyCode::Char('!'),
            ] {
                assert_eq!(input.event(key(code, KeyModifiers::NONE), area), None);
            }
            assert_eq!(
                input.event(key(KeyCode::Enter, KeyModifiers::NONE), area),
                Some(newt_core::tty::PromptLine::Line("aé!".into()))
            );
        }

        #[test]
        fn workspace_review_wraps_and_scrolls_without_losing_save_or_cancel() {
            let _defaults = crate::modal::window::default_choice_fixture();
            let (_directory, interaction) = crate::workspace_settings::tests::review_for_renderer();
            for (width, height) in [(80, 20), (40, 12)] {
                let area = Rect::new(0, 0, width, height);
                let mut input = ModalInput::new(&interaction);
                let mut terminal =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                        .unwrap();
                let mut snapshots = Vec::new();
                let mut layouts = Layouts::new(&interaction);
                let windows = layouts.open();
                let mut window = windows.active(&input);
                let mut all_visible = String::new();
                let mut reached_end = false;
                for _ in 0..512 {
                    terminal
                        .draw(|frame| draw_in(frame, &mut input, None, &mut window))
                        .unwrap();
                    let buffer = terminal.backend().buffer();
                    let rows: Vec<String> = (0..height)
                        .map(|y| {
                            (0..width)
                                .map(|x| buffer.cell((x, y)).unwrap().symbol())
                                .collect()
                        })
                        .collect();
                    let body = input.regions(window.area()).body;
                    for y in body.y..body.bottom() {
                        for x in body.x..body.right() {
                            all_visible.extend(
                                buffer
                                    .cell((x, y))
                                    .unwrap()
                                    .symbol()
                                    .chars()
                                    .filter(|ch| !ch.is_whitespace()),
                            );
                        }
                    }
                    // The pinned choices may occupy a single row or a column.
                    let end = window.area().bottom() - 1;
                    for button in end - input.button_rows..end {
                        all_visible.extend(
                            rows[usize::from(button)]
                                .chars()
                                .filter(|ch| !ch.is_whitespace()),
                        );
                    }
                    snapshots.push(rows.join("\n"));
                    let before = input.scroll;
                    assert_eq!(
                        input.window_event(key(KeyCode::PageDown, KeyModifiers::NONE), &mut window),
                        None
                    );
                    if input.scroll == before {
                        reached_end = true;
                        break;
                    }
                }
                assert!(reached_end, "the finite review can be fully inspected");
                for text in [
                    "Active this session",
                    "Saved for next launch",
                    "Draft for next launch",
                    "workspace-tail-marker",
                    "[y]es, save for next launch",
                    "[n]o, cancel (default)",
                ] {
                    let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
                    assert!(
                        all_visible.contains(&compact),
                        "missing {text:?} at {width}x{height}\n{}",
                        snapshots.join("\n--- scroll ---\n")
                    );
                }
                println!(
                    "WORKSPACE REVIEW {width}x{height} FIRST\n{}\nLAST\n{}",
                    snapshots.first().unwrap(),
                    snapshots.last().unwrap()
                );
                assert_eq!(
                    input.event(key(KeyCode::Enter, KeyModifiers::NONE), area),
                    Some(PromptLine::Line("no".into())),
                    "scrolling never changes Cancel as the default"
                );
                let mut explicit_save = ModalInput::new(&interaction);
                assert_eq!(
                    explicit_save.event(key(KeyCode::Char('y'), KeyModifiers::NONE), area),
                    None
                );
                assert_eq!(
                    explicit_save.event(key(KeyCode::Enter, KeyModifiers::NONE), area),
                    Some(PromptLine::Line("yes".into()))
                );
            }
        }

        fn drawn(question: &str, width: u16, height: u16, pages: usize) -> String {
            let interaction =
                SurfaceInteraction::blocking(crate::permissions::free_text_form(question));
            screen(&interaction, width, height, pages)
        }

        fn screen(
            interaction: &SurfaceInteraction,
            width: u16,
            height: u16,
            pages: usize,
        ) -> String {
            let mut input = ModalInput::new(interaction);
            let area = Rect::new(0, 0, width, height);
            for _ in 0..pages {
                input.event(key(KeyCode::PageDown, KeyModifiers::NONE), area);
            }
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw(frame, &mut input, None))
                .unwrap();
            let buffer = terminal.backend().buffer();
            (0..height)
                .map(|y| {
                    (0..width)
                        .map(|x| buffer.cell((x, y)).unwrap().symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        }

        /// The border names the dialog and the legend lists the keys, once
        /// each. The plain projection's `Prompt —` and control note said both
        /// a second time, with `Esc=back` beside `Esc cancel`.
        #[test]
        fn a_boxed_question_says_each_thing_once() {
            let screen = drawn("Which branches should go?", 70, 5, 0);
            assert!(screen.contains(" question "), "{screen}");
            assert!(screen.contains("Which branches should go?"), "{screen}");
            assert!(!screen.contains("Prompt"), "{screen}");
            assert!(!screen.contains("Esc=back"), "{screen}");
            assert_eq!(screen.matches("Esc").count(), 1, "{screen}");
            assert!(screen.contains("›"), "{screen}");
            // Nothing to scroll, so nothing about scrolling.
            assert!(
                !screen.contains("PgUp") && !screen.contains("lines"),
                "{screen}"
            );
            assert_eq!(
                requested_rows(
                    &SurfaceInteraction::blocking(crate::permissions::free_text_form("One row?")),
                    (70, 24)
                ),
                5,
                "two borders, the question, the answer row and the legend"
            );
        }

        /// A question longer than the box scrolls under a fixed answer row,
        /// says where it is, and stops at its last line.
        #[test]
        fn a_long_question_scrolls_and_says_where_it_is() {
            let question = (1..=20)
                .map(|n| format!("line {n}"))
                .collect::<Vec<_>>()
                .join("\n\n");
            let top = drawn(&question, 80, 8, 0);
            assert!(top.contains("· lines 1–4 of 20"), "{top}");
            assert!(top.contains("PgUp/PgDn scroll"), "{top}");
            assert!(top.contains("line 1") && !top.contains("line 20"), "{top}");
            assert!(
                top.contains(crate::scrollbar::SCROLL_THUMB),
                "the right border carries a scrollbar: {top}"
            );
            // Narrower than the legend: the cut takes the tail, and the keys
            // that answer, leave and scroll stay.
            let narrow = drawn(&question, 46, 8, 0);
            assert!(
                narrow.contains("Enter send · Esc cancel · PgUp/PgDn scroll"),
                "{narrow}"
            );
            // A decision dialog's legend is longer: 80 columns still show how
            // to scroll, and 40 still show how to leave.
            let decision = SurfaceInteraction::blocking(newt_core::interaction_form::confirm(
                &question, "", "yes", "no",
            ));
            let wide = screen(&decision, 80, 8, 0);
            assert!(wide.contains("Esc cancel · PgUp/PgDn scroll"), "{wide}");
            let narrow = screen(&decision, 40, 8, 0);
            assert!(narrow.contains("Esc cancel"), "{narrow}");
            let end = drawn(&question, 80, 8, 99);
            assert!(end.contains("· lines 17–20 of 20"), "{end}");
            assert!(end.contains("line 20") && end.contains("›"), "{end}");
        }

        /// A pane squeezed to a few columns cuts the answer row inside its
        /// chevron. Splitting that row at the chevron's byte length landed
        /// inside the ellipsis and panicked.
        #[test]
        fn a_squeezed_question_still_draws() {
            let interaction =
                SurfaceInteraction::blocking(crate::permissions::free_text_form("Narrow?"));
            // Nothing typed, a narrow character, and a wide one.
            for typed in [None, Some('x'), Some('界')] {
                for (width, height) in (1..=8).flat_map(|w| (1..=9).map(move |h| (w, h))) {
                    let mut input = ModalInput::new(&interaction);
                    if let Some(c) = typed {
                        let area = Rect::new(0, 0, width, height);
                        input.event(key(KeyCode::Char(c), KeyModifiers::NONE), area);
                    }
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                        .unwrap()
                        .draw(|frame| draw(frame, &mut input, None))
                        .unwrap();
                }
            }
        }

        /// The question takes the theme's text colour and the answer row's
        /// chevron its accent. Before #3119 only the border was themed.
        #[test]
        fn a_boxed_question_follows_the_theme() {
            use newt_core::tty::theme::Role;
            let interaction =
                SurfaceInteraction::blocking(crate::permissions::free_text_form("Themed?"));
            let mut input = ModalInput::new(&interaction);
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 5)).unwrap();
            terminal
                .draw(|frame| draw(frame, &mut input, None))
                .unwrap();
            let buffer = terminal.backend().buffer();
            // Inside the left border: row 1 is the question, row 2 the answer.
            let (question, chevron) = (buffer.cell((1, 1)).unwrap(), buffer.cell((1, 2)).unwrap());
            assert_eq!((question.symbol(), chevron.symbol()), ("T", "›"));
            assert_eq!(question.fg, crate::theme::color(Role::Text));
            assert_eq!(chevron.fg, crate::theme::color(Role::Accent));
            assert_ne!(question.fg, chevron.fg, "two roles, two colours");
        }

        #[test]
        fn modal_input_masks_secret_answer_in_the_shared_renderer() {
            let mut definition = crate::permissions::free_text_form("Enter the credential");
            definition.controls[0].kind = ControlKind::Secret;
            let interaction = SurfaceInteraction::blocking(definition);
            let mut input = ModalInput::new(&interaction);
            let area = Rect::new(0, 0, 60, 12);
            assert!(
                input.field.is_none(),
                "masked input must never enter a reusable draft"
            );
            let secret = "synthetic-secret";
            for ch in secret.chars() {
                assert_eq!(
                    input.event(key(KeyCode::Char(ch), KeyModifiers::NONE), area),
                    None
                );
            }
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(area.width, area.height))
                    .unwrap();
            terminal
                .draw(|frame| draw(frame, &mut input, None))
                .unwrap();
            let visible: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(
                !visible.contains(secret),
                "a secret control must never paint its answer"
            );
            assert!(
                visible.contains(&"*".repeat(secret.chars().count())),
                "the masked answer must remain visible as feedback"
            );
            assert_eq!(
                input.event(key(KeyCode::Enter, KeyModifiers::NONE), area),
                Some(newt_core::tty::PromptLine::Line(secret.into())),
                "masking changes presentation, not the submitted value"
            );
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:27 EST | Date: 2026-12-27
