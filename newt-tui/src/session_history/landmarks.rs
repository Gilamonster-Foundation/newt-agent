//! Conversation landmarks share the action timeline and its bounded
//! detail archive. Only accepted prompts occupy a place in the list.
use super::{Detail, History};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Voice {
    Human,
    Assistant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Submission {
    Rejected,
    Recorded,
    Echo,
}

impl History {
    /// Delivery can immediately wake work. Remember the insertion point
    /// before sending, without holding the log across a channel or tool.
    pub(crate) fn prompt(&self, text: &str, send: impl FnOnce() -> bool) -> Submission {
        let prior = self.lock().items.back().map(|e| e.id.clone());
        if !send() {
            return Submission::Rejected;
        }
        if self.landmark(Voice::Human, text, prior, None) {
            Submission::Recorded
        } else {
            Submission::Echo
        }
    }

    pub(crate) fn reply(&self, text: &str, publish: bool) -> bool {
        let document = publish.then(|| super::Document::new(text, true, true));
        !text.trim().is_empty() && self.landmark(Voice::Assistant, text, None, document) && publish
    }

    fn landmark(
        &self,
        voice: Voice,
        text: &str,
        prior: Option<String>,
        document: Option<super::Document>,
    ) -> bool {
        let Some(id) = self.archive.upgrade().and_then(|a| a.retain_landmark(text)) else {
            return false;
        };
        let label = match voice {
            Voice::Human => "You".to_string(),
            Voice::Assistant => newt_core::build_info::agent_title(),
        };
        let mut log = self.lock();
        if log
            .insert(None, label, None, Detail::Retained(id))
            .is_none()
        {
            return false;
        }
        let mut entry = log.items.pop_back().expect("inserted landmark");
        entry.voice = Some(voice);
        if voice == Voice::Assistant {
            // A streamed reply already has a writer. Queue only whole documents.
            entry.committed = document.is_none();
            entry.document = document;
            log.items.push_back(entry);
        } else {
            let at = prior
                .and_then(|id| log.items.iter().position(|item| item.id == id))
                .map_or(0, |i| i + 1);
            log.items.insert(at, entry);
        }
        true
    }
}
