//! Bind the Rich session's existing sources to a NewtUI version 1 document.
//! Only the operator selects a file. Neither a project nor a model picks one.
use super::{Session, HISTORY, PLAN, PROMPT};
use newtui::interface::{
    documents::{self, Format},
    Bindings, Bound, Control, Pin, Slot, Source,
};
use std::{
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::LazyLock,
};

const DEFAULT: &str = include_str!("../../../assets/session.yaml");
const LIMIT: u64 = 64 * 1024;
pub(super) static BUILTIN: LazyLock<Bound> =
    LazyLock::new(|| parse(DEFAULT, Format::Yaml).expect("embedded Rich session layout"));

fn sources() -> Bindings {
    Bindings::from([
        ("status", Source::Status),
        ("events", Source::Entries),
        ("steps", Source::Entries),
        ("draft", Source::Editor),
        ("ready", Source::Flag),
    ])
}

fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}

pub(super) fn parse(text: &str, format: Format) -> io::Result<Bound> {
    // Never echo document contents into scrollback. The decoder knows the
    // location of syntax errors and the field path of binding failures.
    let bound = documents::read(text, format, &sources()).map_err(|error| match error {
        documents::Error::Syntax {
            location: Some((line, column)),
            ..
        } => invalid(format!("invalid layout at line {line}, column {column}")),
        documents::Error::Syntax { .. } => invalid("invalid layout syntax"),
        documents::Error::Invalid(e) => invalid(format!("invalid layout at {}", e.path)),
    })?;
    // NewtUI checked the types and slot uniqueness. The presenter additionally
    // needs these particular sources, with an always-visible, gated draft.
    let root = &bound.definition().root;
    if root.id != "session" || !matches!(root.control, Control::Frame(_)) || root.visible.is_some()
    {
        return Err(invalid("expected an always-visible session frame"));
    }
    if bound.nodes().any(|n| n.dialog.is_some()) {
        return Err(invalid("session layouts cannot add dialogs"));
    }
    if let Some(banner) = root.child(Slot::Header) {
        if banner.id != "banner" || banner.control.source() != Some("status") {
            return Err(invalid("the header must be the banner bound to status"));
        }
        if banner
            .label
            .as_deref()
            .is_some_and(|s| s.chars().any(char::is_control))
        {
            return Err(invalid("banner label must be a single line of text"));
        }
    }
    for (id, source) in [(HISTORY, "events"), (PLAN, "steps")] {
        if !root.children().iter().any(|node| {
            node.id == id && node.control.source() == Some(source) && node.visible.is_none()
        }) {
            return Err(invalid(format!(
                "expected {id} bound to {source} in body or above_input"
            )));
        }
    }
    if !root.child(Slot::Footer).is_some_and(|node| {
        node.id == PROMPT
            && node.visible.is_none()
            && matches!(&node.control, Control::Input { source, enabled, .. }
                if source == "draft" && enabled.as_deref() == Some("ready"))
    }) {
        return Err(invalid(
            "expected a prompt footer bound to draft with enabled: ready",
        ));
    }
    Ok(bound)
}

fn read_file(path: &Path) -> io::Result<Bound> {
    let format = match path.extension().and_then(|s| s.to_str()) {
        Some("yaml" | "yml") => Format::Yaml,
        Some("json") => Format::Json,
        _ => return Err(invalid("expected a .yaml, .yml or .json layout file")),
    };
    // A pipe at the configured path must never stall the terminal thread.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("expected a regular layout file"));
    }
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > LIMIT {
        return Err(invalid("layout exceeds 64 KiB"));
    }
    parse(&text, format)
}

impl Session {
    /// Resize within the same terminal lease. Reconcile only when crossing
    /// a size boundary, so the draft, list selections and open folds survive.
    pub(super) fn fit_header(&mut self, cols: u16, rows: u16) {
        use crate::presentation::Presentation;
        if Presentation::at_size(cols, rows, true) == Presentation::Framed {
            if let Some(frame) = self.suspended_frame.take() {
                self.install(frame);
            }
        } else if self.pinned() {
            let frame = self.ui.layout().clone();
            let mut compact = frame.definition().clone();
            if let Control::Frame(children) = &mut compact.root.control {
                children.retain(|node| node.slot != Some(Slot::Header));
            }
            self.install(compact.bind(&sources()).expect("optional session header"));
            self.suspended_frame = Some(frame);
        }
    }

    fn install(&mut self, layout: Bound) {
        // A successful reload while small replaces the saved preference.
        self.suspended_frame = None;
        self.ui
            .reconcile(layout, &self.inputs, self.ui.viewport())
            .expect("the current occurrence IDs are unique");
        #[cfg(feature = "live-spill")]
        {
            self.pressed = None;
        }
    }

    pub(in crate::cockpit) fn load_layout(&mut self, path: &Path) -> io::Result<()> {
        let path = std::path::absolute(path)?;
        let layout = read_file(&path)?;
        self.install(layout);
        self.layout_path = Some(path);
        Ok(())
    }

    pub(in crate::cockpit) fn reload_layout(&mut self) -> io::Result<()> {
        if let Some(path) = &self.layout_path {
            self.install(read_file(path)?);
        }
        Ok(())
    }

    /// Tests of the persistent header opt in just as a live session does.
    #[cfg(test)]
    pub(in crate::cockpit) fn framed(color: bool) -> Self {
        let mut session = Self::new(color);
        session.configure(true, 40, 3);
        session
    }

    /// Existing [tui] preferences parameterize the shipped layout. An
    /// explicitly supplied document owns its own presentation policy.
    pub(super) fn configure(&mut self, sticky: bool, percent: u8, preview: u16) {
        if self.layout_path.is_some() {
            return;
        }
        let mut definition = BUILTIN.definition().clone();
        if let Control::Frame(children) = &mut definition.root.control {
            for node in children {
                match &mut node.control {
                    Control::Status { pin, .. } => {
                        *pin = if sticky { Pin::OnReach } else { Pin::Scroll };
                    }
                    Control::Accordion { policy, .. } if node.id == HISTORY => {
                        policy.window_percent = percent.clamp(1, 100);
                        policy.preview_rows = preview;
                    }
                    _ => {}
                }
            }
        }
        self.install(
            definition
                .bind(&sources())
                .expect("embedded session preferences"),
        );
    }

    #[cfg(feature = "live-spill")]
    pub(super) fn preview_rows(&self) -> u16 {
        match &self
            .ui
            .layout()
            .node(HISTORY)
            .expect("history binding")
            .control
        {
            Control::Accordion { policy, .. } => policy.preview_rows,
            _ => unreachable!("events must be bound to an accordion"),
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:13 EST | Date: 2026-12-26
