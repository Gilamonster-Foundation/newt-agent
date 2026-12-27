//! The same worker boundary backs the interactive turn driver and ACP.
//! Requesting cancellation and observing the worker exit are separate steps.
use std::future::Future;
use std::thread::JoinHandle;
use tokio::sync::oneshot;

/// One running turn with a dedicated runtime and a cooperative cancel signal.
/// A task owns no session, history or permissions. Callers provide all three.
pub struct DrivenTurn<T> {
    pub(super) handle: JoinHandle<()>,
    pub(super) rx: oneshot::Receiver<Result<T, String>>,
    pub(super) cancel_tx: Option<oneshot::Sender<()>>,
}

impl<T: Send + 'static> DrivenTurn<T> {
    /// Run one local future. The factory crosses the thread boundary so the
    /// future itself may still borrow non-Send session handles.
    pub fn spawn<F, Fut>(turn: F, cancelled: Result<T, String>) -> Self
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, String>>,
    {
        let (tx, rx) = oneshot::channel();
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let handle = std::thread::spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(error) => {
                    let _ = tx.send(Err(format!("failed to start turn runtime: {error}")));
                    return;
                }
            };
            let result = runtime.block_on(async move {
                tokio::select! {
                    biased;
                    _ = cancel_rx => cancelled,
                    result = turn() => result,
                }
            });
            // The response is evidence that the future was dropped AND
            // work retained by this worker's runtime has finished.
            drop(runtime);
            let _ = tx.send(result);
        });
        Self {
            handle,
            rx,
            cancel_tx: Some(cancel_tx),
        }
    }

    /// Send at most once. This does not mean the worker has stopped.
    pub fn request_cancel(&mut self) {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
    }

    /// Stop this turn and wait for the dedicated worker to exit.
    pub fn cancel(mut self) {
        self.request_cancel();
        let _ = self.handle.join();
    }

    /// Wait for this worker's single response. Safe to race against input.
    ///
    /// # Errors
    /// Reports the worker's own error or an interrupted response channel.
    pub async fn wait(&mut self) -> Result<T, String> {
        (&mut self.rx)
            .await
            .unwrap_or_else(|_| Err("turn task ended without a result".to_owned()))
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:18 EST | Date: 2026-12-26
