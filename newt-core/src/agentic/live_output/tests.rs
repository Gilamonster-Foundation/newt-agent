use super::*;
use crate::test_guard::{recv_guarded, HANG_GUARD};

#[derive(Default)]
pub(in crate::agentic) struct RecordingLiveOutput {
    pub(in crate::agentic) events: std::sync::Mutex<Vec<String>>,
}

impl crate::agentic::LiveOutput for RecordingLiveOutput {
    fn start(&self, _generation: u64) {
        self.events.lock().unwrap().push("start".into());
    }

    fn write(&self, _generation: u64, stream: crate::agentic::LiveOutputStream, chunk: &[u8]) {
        self.events
            .lock()
            .unwrap()
            .push(format!("{stream:?}:{}", String::from_utf8_lossy(chunk)));
    }

    fn finish(&self, _generation: u64) {
        self.events.lock().unwrap().push("finish".into());
    }

    fn abandon(&self, _generation: u64) {
        self.events.lock().unwrap().push("abandon".into());
    }
}

#[test]
fn live_output_session_closes_before_late_chunks() {
    let sink = std::sync::Arc::new(RecordingLiveOutput::default());
    let mut session = LiveOutputSession::start(Some(sink.clone())).expect("live session");
    let relay = session.relay();
    relay.write(crate::agentic::LiveOutputStream::Stdout, b"now");
    session.finish();
    relay.write(crate::agentic::LiveOutputStream::Stderr, b"late");

    assert_eq!(
        *sink.events.lock().unwrap(),
        ["start", "Stdout:now", "finish"]
    );
}

#[test]
fn live_output_slow_start_does_not_block_execution_and_is_abandoned_on_drop() {
    struct BlockingStart {
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        abandoned: std::sync::mpsc::Sender<()>,
        writes: std::sync::atomic::AtomicUsize,
        finishes: std::sync::atomic::AtomicUsize,
    }
    impl crate::agentic::LiveOutput for BlockingStart {
        fn start(&self, _generation: u64) {
            let _ = self.entered.send(());
            let _ = self.release.lock().unwrap().recv();
        }
        fn write(
            &self,
            _generation: u64,
            _stream: crate::agentic::LiveOutputStream,
            _chunk: &[u8],
        ) {
            self.writes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        fn finish(&self, _generation: u64) {
            self.finishes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        fn abandon(&self, _generation: u64) {
            let _ = self.abandoned.send(());
        }
    }

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (abandoned_tx, abandoned_rx) = std::sync::mpsc::channel();
    let sink = std::sync::Arc::new(BlockingStart {
        entered: entered_tx,
        release: std::sync::Mutex::new(release_rx),
        abandoned: abandoned_tx,
        writes: std::sync::atomic::AtomicUsize::new(0),
        finishes: std::sync::atomic::AtomicUsize::new(0),
    });

    let (created_tx, created_rx) = std::sync::mpsc::channel();
    let creator_sink = sink.clone();
    let creator = std::thread::spawn(move || {
        let session = LiveOutputSession::start(Some(creator_sink)).expect("live session");
        let _ = created_tx.send(session);
    });
    recv_guarded(&entered_rx, "the presentation worker entering start");
    // The sink's `start` is held until `release_tx` fires below, so the
    // session arriving at all proves startup did not block tool execution;
    // a session that waited on the sink would never arrive.
    let session = recv_guarded(
        &created_rx,
        "LiveOutputSession::start returning while the sink's start is held \
         (arbitrary sink startup must not block tool execution)",
    );
    creator.join().unwrap();
    let relay = session.relay();
    relay.write(crate::agentic::LiveOutputStream::Stdout, b"queued");
    drop(session);
    abandoned_rx
        .try_recv()
        .expect("drop invalidated the blocked startup synchronously");

    release_tx.send(()).unwrap();
    assert!(
        relay.wait_finished(HANG_GUARD),
        "worker did not close after blocked startup returned"
    );
    assert_eq!(sink.writes.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert_eq!(
        sink.finishes.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "delayed startup queued a late erase"
    );
}

#[test]
fn live_output_start_panic_is_contained_and_abandoned() {
    struct PanickingStart {
        abandoned: std::sync::mpsc::Sender<()>,
    }
    impl crate::agentic::LiveOutput for PanickingStart {
        fn start(&self, _generation: u64) {
            panic!("startup failed");
        }
        fn write(
            &self,
            _generation: u64,
            _stream: crate::agentic::LiveOutputStream,
            _chunk: &[u8],
        ) {
            panic!("failed startup must not receive writes");
        }
        fn finish(&self, _generation: u64) {
            panic!("failed startup must not finish");
        }
        fn abandon(&self, _generation: u64) {
            let _ = self.abandoned.send(());
        }
    }

    let (abandoned_tx, abandoned_rx) = std::sync::mpsc::channel();
    let mut session = LiveOutputSession::start(Some(std::sync::Arc::new(PanickingStart {
        abandoned: abandoned_tx,
    })))
    .expect("worker creation succeeds independently of sink startup");
    session
        .relay()
        .write(crate::agentic::LiveOutputStream::Stdout, b"ignored");
    session.finish();

    recv_guarded(
        &abandoned_rx,
        "the startup panic invalidating its generation",
    );
}

#[test]
fn live_output_finish_does_not_wait_for_an_inflight_write() {
    struct BlockingOutput {
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        finished: std::sync::mpsc::Sender<()>,
        abandoned: std::sync::mpsc::Sender<()>,
    }
    impl crate::agentic::LiveOutput for BlockingOutput {
        fn start(&self, _generation: u64) {}
        fn write(
            &self,
            _generation: u64,
            _stream: crate::agentic::LiveOutputStream,
            _chunk: &[u8],
        ) {
            let _ = self.entered.send(());
            let _ = self.release.lock().unwrap().recv();
        }
        fn finish(&self, _generation: u64) {
            let _ = self.finished.send(());
        }
        fn abandon(&self, _generation: u64) {
            let _ = self.abandoned.send(());
        }
    }

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    let (abandoned_tx, abandoned_rx) = std::sync::mpsc::channel();
    let sink = std::sync::Arc::new(BlockingOutput {
        entered: entered_tx,
        release: std::sync::Mutex::new(release_rx),
        finished: finished_tx,
        abandoned: abandoned_tx,
    });
    let mut session = LiveOutputSession::start(Some(sink)).unwrap();
    let relay = session.relay();
    let writer_relay = relay.clone();
    let writer = std::thread::spawn(move || {
        writer_relay.write(crate::agentic::LiveOutputStream::Stdout, b"held");
    });
    entered_rx.recv().unwrap();
    let (returned_tx, returned_rx) = std::sync::mpsc::channel();
    let finisher = std::thread::spawn(move || {
        session.finish();
        let _ = returned_tx.send(());
    });

    // `finish` returning while the write is still held is the property;
    // it does so after its own bounded wait, which is production's clock,
    // not this test's.
    recv_guarded(
        &returned_rx,
        "session finish returning while an observer callback is held",
    );
    recv_guarded(
        &abandoned_rx,
        "timed-out teardown invalidating the generation before returning",
    );
    assert!(
        finished_rx.try_recv().is_err(),
        "timed-out teardown must not queue a late terminal erase"
    );
    release_tx.send(()).unwrap();
    writer.join().unwrap();
    finisher.join().unwrap();
    // The worker's exit is the event; only then is "it never finished" a
    // proof rather than a hope that it ran within some window.
    assert!(relay.wait_finished(HANG_GUARD), "worker did not exit");
    assert!(
        finished_rx.try_recv().is_err(),
        "worker erased the generation after canonical rendering could resume"
    );
}

#[test]
fn live_output_timeout_invalidates_an_inflight_finish_before_returning() {
    struct SlowFinish {
        finish_entered: std::sync::mpsc::Sender<()>,
        release_finish: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        generation_valid: std::sync::atomic::AtomicBool,
        erased: std::sync::atomic::AtomicBool,
    }
    impl crate::agentic::LiveOutput for SlowFinish {
        fn start(&self, _generation: u64) {
            self.generation_valid
                .store(true, std::sync::atomic::Ordering::Release);
        }
        fn write(
            &self,
            _generation: u64,
            _stream: crate::agentic::LiveOutputStream,
            _chunk: &[u8],
        ) {
        }
        fn finish(&self, _generation: u64) {
            let _ = self.finish_entered.send(());
            let _ = self.release_finish.lock().unwrap().recv();
            if self
                .generation_valid
                .load(std::sync::atomic::Ordering::Acquire)
            {
                self.erased
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        }
        fn abandon(&self, _generation: u64) {
            self.generation_valid
                .store(false, std::sync::atomic::Ordering::Release);
        }
    }

    let (finish_entered_tx, finish_entered_rx) = std::sync::mpsc::channel();
    let (release_finish_tx, release_finish_rx) = std::sync::mpsc::channel();
    let sink = std::sync::Arc::new(SlowFinish {
        finish_entered: finish_entered_tx,
        release_finish: std::sync::Mutex::new(release_finish_rx),
        generation_valid: std::sync::atomic::AtomicBool::new(false),
        erased: std::sync::atomic::AtomicBool::new(false),
    });
    let mut session = LiveOutputSession::start(Some(sink.clone())).unwrap();
    let relay = session.relay();
    relay.write(crate::agentic::LiveOutputStream::Stdout, b"paint");
    let (returned_tx, returned_rx) = std::sync::mpsc::channel();
    let finisher = std::thread::spawn(move || {
        session.finish();
        let _ = returned_tx.send(());
    });

    recv_guarded(&finish_entered_rx, "the worker entering finish");
    recv_guarded(
        &returned_rx,
        "bounded teardown returning after invalidating the generation",
    );
    assert!(
        !sink
            .generation_valid
            .load(std::sync::atomic::Ordering::Acquire),
        "canonical rendering resumed before generation invalidation"
    );

    release_finish_tx.send(()).unwrap();
    assert!(relay.wait_finished(HANG_GUARD));
    finisher.join().unwrap();
    assert!(
        !sink.erased.load(std::sync::atomic::Ordering::Acquire),
        "in-flight finish erased terminal output after canonical rendering resumed"
    );
}

#[test]
fn live_output_cancel_stops_finishing_queue_drain() {
    struct GatedOutput {
        writes: std::sync::Mutex<Vec<Vec<u8>>>,
        first_entered: std::sync::mpsc::Sender<()>,
        release_first: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        held_entered: std::sync::mpsc::Sender<()>,
        release_held: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        finished: std::sync::mpsc::Sender<()>,
    }
    impl crate::agentic::LiveOutput for GatedOutput {
        fn start(&self, _generation: u64) {}

        fn write(&self, _generation: u64, _stream: crate::agentic::LiveOutputStream, chunk: &[u8]) {
            self.writes.lock().unwrap().push(chunk.to_vec());
            match chunk {
                b"first" => {
                    let _ = self.first_entered.send(());
                    let _ = self.release_first.lock().unwrap().recv();
                }
                b"held" => {
                    let _ = self.held_entered.send(());
                    let _ = self.release_held.lock().unwrap().recv();
                }
                _ => {}
            }
        }

        fn finish(&self, _generation: u64) {
            let _ = self.finished.send(());
        }

        fn abandon(&self, _generation: u64) {}
    }

    let (first_entered_tx, first_entered_rx) = std::sync::mpsc::channel();
    let (release_first_tx, release_first_rx) = std::sync::mpsc::channel();
    let (held_entered_tx, held_entered_rx) = std::sync::mpsc::channel();
    let (release_held_tx, release_held_rx) = std::sync::mpsc::channel();
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    let sink = std::sync::Arc::new(GatedOutput {
        writes: std::sync::Mutex::new(Vec::new()),
        first_entered: first_entered_tx,
        release_first: std::sync::Mutex::new(release_first_rx),
        held_entered: held_entered_tx,
        release_held: std::sync::Mutex::new(release_held_rx),
        finished: finished_tx,
    });
    let mut session = LiveOutputSession::start(Some(sink.clone())).unwrap();
    let relay = session.relay();
    relay.write(crate::agentic::LiveOutputStream::Stdout, b"first");
    first_entered_rx.recv().unwrap();
    relay.write(crate::agentic::LiveOutputStream::Stdout, b"held");
    relay.write(crate::agentic::LiveOutputStream::Stdout, b"stale");

    let (returned_tx, returned_rx) = std::sync::mpsc::channel();
    let finisher = std::thread::spawn(move || {
        session.finish();
        let _ = returned_tx.send(());
    });
    while relay.phase.load(std::sync::atomic::Ordering::Acquire) != LIVE_OUTPUT_FINISHING {
        std::thread::yield_now();
    }
    release_first_tx.send(()).unwrap();
    recv_guarded(
        &held_entered_rx,
        "the finishing worker draining the next queued write",
    );
    recv_guarded(&returned_rx, "finish cancelling after its bounded wait");
    release_held_tx.send(()).unwrap();
    finisher.join().unwrap();
    // Await the worker's exit, then the absence of `finish` is a fact.
    assert!(relay.wait_finished(HANG_GUARD), "worker did not exit");
    assert!(
        finished_rx.try_recv().is_err(),
        "cancelled queue drain must not finish after the bounded handoff"
    );

    assert_eq!(
        *sink.writes.lock().unwrap(),
        vec![b"first".to_vec(), b"held".to_vec()]
    );
}

#[test]
fn live_output_write_panic_is_contained_and_abandons_the_generation() {
    struct PanickingOutput(std::sync::mpsc::Sender<()>);
    impl crate::agentic::LiveOutput for PanickingOutput {
        fn start(&self, _generation: u64) {}
        fn write(
            &self,
            _generation: u64,
            _stream: crate::agentic::LiveOutputStream,
            _chunk: &[u8],
        ) {
            panic!("presentation failed");
        }
        fn finish(&self, _generation: u64) {
            panic!("cancelled generation must not finish");
        }
        fn abandon(&self, _generation: u64) {
            let _ = self.0.send(());
        }
    }

    let (abandoned_tx, abandoned_rx) = std::sync::mpsc::channel();
    let mut session =
        LiveOutputSession::start(Some(std::sync::Arc::new(PanickingOutput(abandoned_tx)))).unwrap();
    session
        .relay()
        .write(crate::agentic::LiveOutputStream::Stdout, b"panic");
    session.finish();

    recv_guarded(
        &abandoned_rx,
        "the panic teardown abandoning the live generation",
    );
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:03 EST | Date: 2026-12-25
