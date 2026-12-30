use super::Mcp;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::oneshot;

use newt_mcp_config::mcp::DiscoveredMcpServer;
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct LoginBatch {
    report: Option<crate::auth_command::BatchReport>,
    targets: VecDeque<DiscoveredMcpServer>,
    waiting_on: Option<String>,
}

pub(super) struct PendingLogin {
    server: DiscoveredMcpServer,
    result: oneshot::Receiver<anyhow::Result<()>>,
    progress: crate::mcp_token::LoginProgress,
    cancel: Arc<AtomicBool>,
    after_login: Option<Box<dyn FnOnce() -> anyhow::Result<()> + Send>>,
}

impl Drop for PendingLogin {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Mcp {
    pub(crate) fn queue_auth_batch(&mut self, targets: Vec<DiscoveredMcpServer>) -> bool {
        if self.login_batch.report.is_some() {
            return false;
        }
        self.login_batch = LoginBatch {
            report: Some(crate::auth_command::BatchReport::new(targets.len())),
            targets: targets.into(),
            waiting_on: None,
        };
        true
    }

    pub(crate) fn next_auth_target(&mut self) -> Option<DiscoveredMcpServer> {
        if self.login_batch.waiting_on.is_some() {
            return None;
        }
        self.login_batch.targets.pop_front()
    }

    pub(crate) fn stop_auth_batch(&mut self) -> Option<String> {
        let batch = std::mem::take(&mut self.login_batch);
        let mut report = batch.report?;
        if let Some(name) = batch.waiting_on {
            self.cancel_login(&name);
            report.record(
                &name,
                &crate::auth_command::BatchOutcome::Attempted(Err(
                    "batch stopped during sign-in".into()
                )),
            );
        }
        for target in batch.targets {
            report.record(
                &target.entry.name,
                &crate::auth_command::BatchOutcome::Stopped,
            );
        }
        Some(report.table())
    }

    pub(crate) fn completed_batch_summary(&mut self) -> Option<String> {
        if self.login_batch.waiting_on.is_some() || !self.login_batch.targets.is_empty() {
            return None;
        }
        self.login_batch.report.take().map(|report| report.table())
    }

    pub(crate) fn record_batch_step(
        &mut self,
        name: &str,
        outcome: &crate::auth_command::BatchOutcome,
    ) {
        if let Some(report) = &mut self.login_batch.report {
            report.record(name, outcome);
        }
    }

    pub(crate) fn record_batch_login_result(&mut self, name: &str, result: Result<(), String>) {
        if self.login_batch.waiting_on.as_deref() == Some(name) {
            self.login_batch.waiting_on = None;
            self.record_batch_step(name, &crate::auth_command::BatchOutcome::Attempted(result));
        }
    }

    pub(crate) fn wait_for_batch_login(&mut self, name: &str) {
        self.login_batch.waiting_on = Some(name.to_owned());
    }

    pub(crate) fn login_work_ready(&self) -> bool {
        self.has_finished_logins()
            || (self.login_batch.waiting_on.is_none() && self.login_batch.report.is_some())
    }

    pub(crate) fn login_waker(&self) -> crate::flock_intake::Wake {
        self.login_wake.clone()
    }

    pub(crate) fn pending_login_label(&self, name: &str) -> Option<String> {
        self.pending_logins
            .get(name)
            .map(|job| job.progress.pending_label(std::time::Instant::now()))
    }

    pub(super) fn same_login_registration(
        previous: &DiscoveredMcpServer,
        current: &DiscoveredMcpServer,
    ) -> bool {
        let mut entry = previous.entry.clone();
        entry.enabled = current.entry.enabled;
        previous.source == current.source && entry == current.entry
    }

    #[cfg(feature = "rich-tui")]
    pub(crate) fn pending_authorization_link(&self, server: &DiscoveredMcpServer) -> Option<&str> {
        let job = self.pending_logins.get(&server.entry.name)?;
        if job.cancel.load(Ordering::Acquire)
            || !job.result.is_empty()
            || !Self::same_login_registration(&job.server, server)
        {
            return None;
        }
        job.progress.pending_authorization_link()
    }

    pub(crate) fn has_pending_login(&self, name: &str) -> bool {
        self.pending_logins.contains_key(name)
    }

    pub(crate) fn has_finished_logins(&self) -> bool {
        self.pending_logins
            .values()
            .any(|job| !job.result.is_empty())
    }

    pub(crate) fn cancel_login(&self, name: &str) -> bool {
        if let Some(job) = self.pending_logins.get(name) {
            job.cancel.store(true, Ordering::Release);
            return true;
        }
        false
    }

    pub(crate) fn track_login(
        &mut self,
        server: DiscoveredMcpServer,
        progress: crate::mcp_token::LoginProgress,
        cancel: Arc<AtomicBool>,
        after_login: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
        completion: impl std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
    ) {
        let (send, result) = oneshot::channel();
        let wake = self.login_waker();
        let task = tokio::spawn(completion);
        tokio::spawn(async move {
            let result = task
                .await
                .map_err(anyhow::Error::from)
                .and_then(|result| result);
            let _ = send.send(result);
            wake.fire();
        });
        self.pending_logins.insert(
            server.entry.name.clone(),
            PendingLogin {
                server,
                progress,
                result,
                cancel,
                after_login: Some(Box::new(after_login)),
            },
        );
    }

    pub(crate) fn take_finished_logins(
        &mut self,
    ) -> Vec<(DiscoveredMcpServer, anyhow::Result<()>)> {
        let mut completed = Vec::new();
        self.pending_logins.retain(|_, job| {
            let outcome = match job.result.try_recv() {
                Ok(result) => result,
                Err(oneshot::error::TryRecvError::Empty) => return true,
                Err(oneshot::error::TryRecvError::Closed) => {
                    Err(anyhow::anyhow!("MCP login stopped"))
                }
            };
            let outcome = outcome.and_then(|()| {
                anyhow::ensure!(!job.cancel.load(Ordering::Acquire), "MCP login cancelled");
                job.after_login
                    .take()
                    .expect("a pending login completes once")()
            });
            completed.push((job.server.clone(), outcome));
            false
        });
        completed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::McpStatus;

    fn server(name: &str) -> DiscoveredMcpServer {
        DiscoveredMcpServer {
            entry: crate::auth_command::test_http_entry(name),
            source: newt_mcp_config::mcp::McpSource::UserMcpFile,
        }
    }

    #[tokio::test]
    async fn pending_browser_login_leaves_other_status_available_and_cancels_only_its_server() {
        let mut mcp = Mcp::empty();
        let selected = server("waiting");
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (finish, callback) = tokio::sync::oneshot::channel::<()>();
        mcp.track_login(
            selected.clone(),
            Default::default(),
            cancel.clone(),
            || panic!("a cancelled login cannot enable a server"),
            async move {
                callback.await?;
                Ok(())
            },
        );

        let duplicate = mcp
            .login_http(
                &selected,
                (newt_core::Caveats::top(), Vec::new()),
                None,
                (Arc::new(AtomicBool::new(false)), false),
                || Ok(()),
            )
            .await
            .unwrap_err();
        assert!(duplicate.to_string().contains("already pending"));
        mcp.statuses.push(("other".into(), McpStatus::Disabled));
        assert!(mcp.has_pending_login("waiting"));
        assert!(!mcp.has_finished_logins());
        assert!(!mcp.cancel_login("other"));
        assert_eq!(mcp.status_json()[0]["name"], "other");
        assert!(mcp.cancel_login("waiting"));
        assert!(cancel.load(std::sync::atomic::Ordering::Acquire));
        finish.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !mcp.has_finished_logins() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let [(entry, result)] = mcp.take_finished_logins().try_into().unwrap();
        assert_eq!(entry.entry.name, "waiting");
        assert!(result.is_err());
        assert!(!mcp.has_pending_login("waiting"));
    }

    #[cfg(feature = "rich-tui")]
    #[tokio::test]
    async fn forgetting_a_pending_registration_discards_its_late_result_and_resumes_the_batch() {
        let mut mcp = Mcp::empty();
        let winner = server("duplicate");
        let name = winner.entry.name.as_str();
        let next = server("next");
        assert!(mcp.queue_auth_batch(vec![winner.clone(), next]));
        assert_eq!(mcp.next_auth_target().unwrap().entry.name, name);
        mcp.wait_for_batch_login(name);
        let cancel = Arc::new(AtomicBool::new(false));
        let (finish, callback) = oneshot::channel();
        let wake = mcp.login_waker();
        mcp.track_login(
            winner.clone(),
            Default::default(),
            cancel.clone(),
            || panic!("the removed registration cannot reconnect"),
            async move {
                callback.await?;
                Ok(())
            },
        );
        mcp.record_login(&winner, "browser sign-in pending".into(), false);

        mcp.forget_registration(name);
        assert!(cancel.load(Ordering::Acquire));
        assert!(!mcp.has_pending_login(name));
        assert_eq!(mcp.next_auth_target().unwrap().entry.name, "next");
        finish.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !wake.take() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(mcp.take_finished_logins().is_empty());
        // A newly discovered row with the same name has its own login history.
        mcp.statuses.push((name.to_owned(), McpStatus::Disabled));
        assert!(mcp.status_json()[0]["last_login"].is_null());
    }

    #[tokio::test]
    async fn a_batch_waits_for_its_own_login_and_preserves_other_jobs() {
        let mut mcp = Mcp::empty();
        assert!(mcp.queue_auth_batch(vec![server("first"), server("second")]));
        assert!(!mcp.queue_auth_batch(vec![server("third")]));
        let first = mcp.next_auth_target().unwrap();
        mcp.wait_for_batch_login(&first.entry.name);
        assert!(mcp.next_auth_target().is_none());
        let other = Arc::new(AtomicBool::new(false));
        mcp.track_login(
            server("unrelated"),
            Default::default(),
            other.clone(),
            || Ok(()),
            std::future::pending(),
        );
        mcp.track_login(
            first,
            Default::default(),
            Arc::new(AtomicBool::new(false)),
            || Ok(()),
            async { Ok(()) },
        );
        while !mcp.has_finished_logins() {
            tokio::task::yield_now().await;
        }
        let [(first, result)] = mcp.take_finished_logins().try_into().unwrap();
        assert_eq!(first.entry.name, "first");
        result.unwrap();
        mcp.record_batch_login_result("first", Ok(()));
        assert!(mcp.login_work_ready());
        let second = mcp.next_auth_target().unwrap();
        assert_eq!(second.entry.name, "second");
        mcp.record_batch_step(
            &second.entry.name,
            &crate::auth_command::BatchOutcome::Stopped,
        );
        let report = mcp.stop_auth_batch().unwrap();
        assert_eq!(report,
            "Server  Result\nfirst  signed in\nsecond  not attempted · batch stopped\nsigned in to 1 of 2 server(s); stopped, 1 not attempted");

        assert!(mcp.has_pending_login("unrelated"));
        assert!(!other.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn stopping_an_active_batch_names_skipped_pending_and_untouched_servers() {
        let mut mcp = Mcp::empty();
        assert!(mcp.queue_auth_batch(vec![
            server("remembered"),
            server("pending"),
            server("next")
        ]));
        let first = mcp.next_auth_target().unwrap();
        mcp.record_batch_step(
            &first.entry.name,
            &crate::auth_command::BatchOutcome::Skipped(Some("authorization rejected".into())),
        );
        let pending = mcp.next_auth_target().unwrap();
        mcp.wait_for_batch_login(&pending.entry.name);
        let cancel = Arc::new(AtomicBool::new(false));
        mcp.track_login(
            pending,
            Default::default(),
            cancel.clone(),
            || Ok(()),
            std::future::pending(),
        );
        assert_eq!(
            mcp.stop_auth_batch().unwrap(),
            "Server  Result\nremembered  skipped · authorization rejected\npending  failed · batch stopped during sign-in\nnext  not attempted · batch stopped\nsigned in to 0 of 3 server(s); 1 failed; 1 skipped; stopped, 1 not attempted"
        );
        assert!(cancel.load(Ordering::Acquire));
        assert!(mcp.completed_batch_summary().is_none());
    }

    #[tokio::test]
    async fn dropping_the_session_cancels_every_pending_login() {
        let mut mcp = Mcp::empty();
        let mut signals = Vec::new();
        for name in ["first", "second"] {
            let cancel = Arc::new(AtomicBool::new(false));
            signals.push(cancel.clone());
            mcp.track_login(
                server(name),
                Default::default(),
                cancel,
                || panic!("a dropped session cannot reconnect"),
                std::future::pending(),
            );
        }
        drop(mcp);
        assert!(signals.iter().all(|signal| signal.load(Ordering::Acquire)));
    }
}

// Model: gpt-6.2-astra | Harness: Codex | Operator: S Hartsock | Time: 20:10 EST | Date: 2026-12-09
