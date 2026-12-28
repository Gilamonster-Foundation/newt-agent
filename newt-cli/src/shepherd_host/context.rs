//! Only a recording session opens a pipe to its one-shot member. Drain it
//! alongside ordinary supervision so projection cannot block work or delay
//! cancellation. The event trace, written separately, carries the expected
//! content ID. Missing, damaged or incomplete records remain unavailable.
use newt_core::agentic::context_history::{ContextHistory, MAX_MEMBER_PACKET};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::task::JoinSet;

pub(super) fn receive(pipe: Option<tokio::process::ChildStdout>) -> JoinSet<Option<Vec<u8>>> {
    let mut reader = JoinSet::new();
    if let Some(out) = pipe {
        reader.spawn(last_line(out));
    }
    reader
}

// Only the final complete line may be the packet. Discard arbitrary amounts
// of preceding output, including single lines larger than the packet cap.
async fn last_line(mut pipe: impl AsyncRead + Unpin) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let mut previous = None;
    let mut buf = [0; 8192];
    loop {
        let n = pipe.read(&mut buf).await.ok()?;
        if n == 0 {
            return if line.is_empty() { previous } else { None };
        }
        for piece in buf[..n].split_inclusive(|&b| b == b'\n') {
            let end = piece.ends_with(b"\n");
            let content = &piece[..piece.len() - usize::from(end)];
            let room = (MAX_MEMBER_PACKET + 1).saturating_sub(line.len());
            line.extend_from_slice(&content[..content.len().min(room)]);
            if end {
                previous = (line.len() <= MAX_MEMBER_PACKET).then(|| std::mem::take(&mut line));
                line.clear();
            }
        }
    }
}

pub(super) async fn collect(
    receiver: &mut JoinSet<Option<Vec<u8>>>,
    history: &ContextHistory,
    workspace: &str,
    role: &str,
    trace: &str,
) {
    let Some(head) = trace.lines().find_map(|line| {
        let row: serde_json::Value = serde_json::from_str(line).ok()?;
        if row["kind"] != "member_context" {
            return None;
        }
        Some(row["id"].as_str()?.to_owned())
    }) else {
        return;
    };
    if let Ok(Some(Ok(Some(bytes)))) =
        tokio::time::timeout(super::LAST_WORDS, receiver.join_next()).await
    {
        let _ = history.receive_member(workspace, role, &head, &bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #3834. A partial transfer must not fall back to the last printed
    /// line. A verbose member must still be able to finish.
    #[tokio::test]
    async fn only_a_complete_bounded_last_line_is_available() {
        assert_eq!(last_line(&b"reply\npartial"[..]).await, None);
        assert_eq!(
            last_line(&b"reply\npacket\n"[..]).await,
            Some(b"packet".to_vec())
        );
        let mut large = vec![b'x'; MAX_MEMBER_PACKET + 1];
        large.push(b'\n');
        assert_eq!(last_line(large.as_slice()).await, None);
        large.extend_from_slice(b"packet\n");
        assert_eq!(last_line(large.as_slice()).await, Some(b"packet".to_vec()));
    }
}
