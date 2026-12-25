//! Pending redaction marks are boxes over intact content, so no copy of the
//! live document may leave the worker unless it is scrubbed first. This is
//! the one place that enforces it, whichever panel or command asked.

use super::*;

pub(super) const PENDING_MARKS: &str = "Apply or remove the pending redactions first";

/// `req`, or `None` after refusing it because `marked` documents would leak.
pub(super) fn admit(req: WorkerReq, marked: &HashSet<u64>) -> Option<WorkerReq> {
    fn refuse<T>(reply: oneshot::Sender<Result<T, String>>) -> Option<WorkerReq> {
        let _ = reply.send(Err(PENDING_MARKS.to_owned()));
        None
    }
    fn refuse_save<T>(reply: oneshot::Sender<Result<T, SaveFailure>>) -> Option<WorkerReq> {
        let _ = reply.send(Err(SaveFailure::refused(PENDING_MARKS)));
        None
    }
    let held = |id: &u64| marked.contains(id);
    match req {
        WorkerReq::ExportPages { doc_id, reply, .. } if held(&doc_id) => refuse(reply),
        WorkerReq::Serialize { doc_id, reply } if held(&doc_id) => refuse(reply),
        WorkerReq::SetPermissions { doc_id, reply, .. } if held(&doc_id) => refuse_save(reply),
        WorkerReq::PrintBytes { doc_id, reply } if held(&doc_id) => refuse(reply),
        WorkerReq::SaveFlattenedCopy { doc_id, reply, .. } if held(&doc_id) => refuse(reply),
        // A save that carries the marks scrubs them.
        WorkerReq::SaveDocument {
            doc_id,
            redactions,
            reply,
            ..
        } if held(&doc_id) && redactions.is_empty() => refuse_save(reply),
        WorkerReq::SaveCopy {
            doc_id,
            redactions,
            reply,
            ..
        } if held(&doc_id) && redactions.is_empty() => refuse(reply),
        WorkerReq::Stamp(stamp::Request::Copy { doc_id, reply, .. }) if held(&doc_id) => {
            refuse(reply)
        }
        other => Some(other),
    }
}
