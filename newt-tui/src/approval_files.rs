//! Read-only navigation rooted at the reviewed script's containing directory.
use crate::modal::{Detail, Regions};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use newt_core::{fs_cap::WorkspaceDir, markup::spans::Span};
use ratatui::{
    layout::Rect,
    widgets::{List, ListItem, ListState},
    Frame,
};
use std::path::{Path, PathBuf};

fn display_path(path: &Path) -> String {
    Span::plain(path.to_string_lossy())
        .text
        .replace('\n', "\\n")
}

pub(crate) struct Files {
    root: WorkspaceDir,
    dir: PathBuf,
    names: Vec<std::ffi::OsString>,
    selected: ListState,
    viewer: Option<crate::transcript_pager::OutputView>,
    error: Option<String>,
}

impl Files {
    pub(crate) fn open(grant: &str, relative: &Path) -> std::io::Result<Self> {
        let root = WorkspaceDir::open_root(Path::new(grant))?.open_dir(relative)?;
        let mut files = Self {
            root,
            dir: ".".into(),
            names: Vec::new(),
            selected: ListState::default(),
            viewer: None,
            error: None,
        };
        files.list(".".into())?;
        Ok(files)
    }

    fn list(&mut self, dir: PathBuf) -> std::io::Result<()> {
        let mut names = self.root.read_dir(&dir)?;
        names.sort();
        self.selected.select((!names.is_empty()).then_some(0));
        self.names = names;
        self.dir = dir;
        Ok(())
    }

    pub(crate) fn regions(&self, area: Rect) -> Regions {
        let detail = if self.viewer.is_some() {
            Detail::None
        } else {
            Detail::Heading
        };
        Regions::new(area, detail)
    }

    pub(crate) fn mouse(
        &mut self,
        mouse: crossterm::event::MouseEvent,
        pointer: crate::modal::window::Pointer,
        area: Rect,
    ) {
        use crate::modal::window::Pointer;
        use crossterm::event::{MouseButton, MouseEventKind};
        let body = self.regions(area).body;
        if let Some(viewer) = &mut self.viewer {
            if let Pointer::Scroll { top, left } = pointer {
                viewer.scroll_to(top, left);
            }
            return;
        }
        let Some(at) = self.selected.selected() else {
            return;
        };
        let index = match pointer {
            Pointer::Scroll { top, .. } => {
                *self.selected.offset_mut() = top;
                at.clamp(top, top + usize::from(body.height.saturating_sub(1)))
            }
            Pointer::Body
                if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && body.contains((mouse.column, mouse.row).into()) =>
            {
                self.selected.offset() + usize::from(mouse.row - body.y)
            }
            _ => return,
        };
        if index < self.names.len() {
            self.selected.select(Some(index));
        }
    }

    pub(crate) fn draw(
        &mut self,
        frame: &mut Frame,
        window: &mut crate::modal::window::Window<'_>,
    ) {
        let chrome = crate::modal::Chrome {
            title: "Related files · read only",
            ..Default::default()
        };
        if let Some(viewer) = &mut self.viewer {
            viewer.draw_window(frame, window, &chrome);
            return;
        }
        window.project(frame.area(), None, |_| self.names.len() + 1);
        let regions = self.regions(window.area());
        regions.draw(frame, &chrome);
        let rows = self
            .names
            .iter()
            .map(|name| ListItem::new(display_path(name.as_ref())));
        let list = List::new(rows).highlight_symbol("> ").highlight_style(
            ratatui::style::Style::default().add_modifier(ratatui::style::Modifier::REVERSED),
        );
        let hint = self
            .error
            .as_deref()
            .unwrap_or("↑↓ select · Enter open · Backspace parent · Esc return to script");
        let position = self
            .selected
            .selected()
            .map_or(0, |i| i.saturating_add(1).min(self.names.len()));
        let label = format!(
            "{position}/{}  {}",
            self.names.len(),
            display_path(&self.dir)
        );
        frame.render_widget(ratatui::widgets::Paragraph::new(label), regions.detail);
        frame.render_stateful_widget(list, regions.body, &mut self.selected);
        frame.render_widget(ratatui::widgets::Paragraph::new(hint), regions.legend);
        window.scroll_to(self.selected.offset());
        window.paint(frame, None);
    }

    pub(crate) fn key(&mut self, key: KeyEvent, rows: usize) -> bool {
        if key.kind != KeyEventKind::Press {
            return false;
        }
        if let Some(viewer) = &mut self.viewer {
            if viewer.key(key, rows) {
                self.viewer = None;
            }
            return false;
        }
        self.error = None;
        match key.code {
            KeyCode::Esc | KeyCode::F(2) => return true,
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageUp
            | KeyCode::PageDown
                if !self.names.is_empty() =>
            {
                let current = self.selected.selected().unwrap_or(0);
                let last = self.names.len() - 1;
                let page = rows.max(1);
                let next = match key.code {
                    KeyCode::Home => 0,
                    KeyCode::End => last,
                    KeyCode::PageUp => current.saturating_sub(page),
                    KeyCode::PageDown => current.saturating_add(page),
                    KeyCode::Up => current.saturating_sub(1),
                    _ => current.saturating_add(1),
                };
                self.selected.select(Some(next.min(last)));
            }
            KeyCode::Backspace => {
                if let Some(parent) = self.dir.parent().filter(|p| !p.as_os_str().is_empty()) {
                    self.error = self.list(parent.to_owned()).err().map(|e| e.to_string());
                }
            }
            KeyCode::Enter => {
                if let Some(name) = self.selected.selected().and_then(|n| self.names.get(n)) {
                    let path = self.dir.join(name);
                    if self.root.open_dir(&path).is_ok() {
                        self.error = self.list(path).err().map(|e| e.to_string());
                    } else {
                        match self
                            .root
                            .open_regular(&path, true)
                            .map_err(|e| e.to_string())
                            .and_then(newt_core::interaction_surface::read_review_text)
                        {
                            Ok(source) => {
                                let title = format!("Related file   {}", display_path(&path));
                                self.viewer = Some(crate::transcript_pager::OutputView::new(
                                    std::iter::once(title).chain(source.lines().enumerate().map(
                                        |(i, line)| {
                                            format!("{:>5}  {}", i + 1, Span::plain(line).text)
                                        },
                                    )),
                                ));
                            }
                            Err(error) => self.error = Some(error),
                        }
                    }
                }
            }
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_review_browser_stays_beneath_the_script_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let scripts = root.join("scripts");
        std::fs::create_dir_all(scripts.join("lib")).unwrap();
        std::fs::write(scripts.join("lib/helper.sh"), "echo helper").unwrap();
        std::fs::write(root.join("outside"), "not a related script").unwrap();
        std::os::unix::fs::symlink("../outside", scripts.join("link")).unwrap();
        let mut browser = Files::open(root.to_str().unwrap(), Path::new("scripts")).unwrap();
        let key = |browser: &mut Files, code| {
            assert!(!browser.key(KeyEvent::new(code, crossterm::event::KeyModifiers::NONE), 5));
        };
        key(&mut browser, KeyCode::End);
        key(&mut browser, KeyCode::Enter);
        assert!(browser.error.is_some() && browser.viewer.is_none());
        key(&mut browser, KeyCode::Home);
        key(&mut browser, KeyCode::Enter);
        assert_eq!(browser.dir, Path::new("./lib"));
        key(&mut browser, KeyCode::Enter);
        assert!(browser.viewer.is_some());
        key(&mut browser, KeyCode::Esc);
        key(&mut browser, KeyCode::Backspace);
        key(&mut browser, KeyCode::Backspace);
        assert_eq!(browser.dir, Path::new("."));
        assert_eq!(browser.names.len(), 2);
    }
}
