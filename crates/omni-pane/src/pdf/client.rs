//! The one way to reach the PDF worker (#693). Each request is a typed call
//! that owns its reply channel, and a worker that is missing or stops
//! answers every call the same way. Nothing here needs a window.

use super::*;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

/// What a call answers when the worker is gone.
pub(super) const ENGINE_STOPPED: &str = "The PDF engine stopped · reload the PDF to try again";

/// A reply type that can say the worker is gone.
pub(super) trait Answer {
    fn stopped() -> Self;
}

impl<T> Answer for Result<T, String> {
    fn stopped() -> Self {
        Err(ENGINE_STOPPED.to_owned())
    }
}

/// The worker's answer to one request, whenever it comes.
#[must_use = "a dropped reply is a lost result"]
pub(super) struct Reply<T>(Option<oneshot::Receiver<T>>);

impl<T: Answer> Future for Reply<T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<T> {
        match &mut self.0 {
            None => Poll::Ready(T::stopped()),
            Some(rx) => Pin::new(rx)
                .poll(cx)
                .map(|answer| answer.unwrap_or_else(|_| T::stopped())),
        }
    }
}

/// A connection to a worker: the shared Pdfium thread, or a test's fake.
#[derive(Clone)]
pub(super) struct WorkerClient {
    pub(super) tx: mpsc::Sender<WorkerReq>,
}

impl WorkerClient {
    pub(super) fn new(tx: mpsc::Sender<WorkerReq>) -> Self {
        Self { tx }
    }

    fn call<T: Answer>(&self, request: impl FnOnce(oneshot::Sender<T>) -> WorkerReq) -> Reply<T> {
        let (reply, answer) = oneshot::channel();
        Reply(self.tx.send(request(reply)).is_ok().then_some(answer))
    }
}

/// One open document on the worker, closed there when dropped.
pub(super) struct PdfDocHandle {
    pub(super) id: u64,
    pub(super) worker: WorkerClient,
}

impl Drop for PdfDocHandle {
    fn drop(&mut self) {
        let _ = self.worker.tx.send(WorkerReq::Close { doc_id: self.id });
    }
}

impl PdfDocHandle {
    /// Apply one page mutation. `marked` says whether redaction marks are
    /// pending once it has applied.
    pub(super) fn mutate(
        &self,
        mutation: PageMutation,
        marked: bool,
    ) -> Reply<Result<MutationOutcome, String>> {
        self.worker.call(|reply| WorkerReq::MutatePages {
            doc_id: self.id,
            mutation,
            marked,
            reply,
        })
    }
}
