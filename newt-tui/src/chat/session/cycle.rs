//! A session owner can wrap this loop independently of any single turn.
//! A failed step propagates its error without requesting another prompt.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Exit {
    /// EOF, interrupt, or an explicit exit command.
    Clean,
    /// Vi :wq also ends the active conversation.
    EndConversation,
    /// A broken input surface cannot service the closing extraction.
    TerminalFailure,
    /// Ctrl+D during an MCP prompt requests immediate return.
    Immediate,
}

pub(super) enum Step {
    Prompt,
    Exit(Exit),
}

pub(super) fn run_until_exit<E>(mut next: impl FnMut() -> Result<Step, E>) -> Result<Exit, E> {
    loop {
        match next()? {
            Step::Prompt => continue,
            Step::Exit(exit) => return Ok(exit),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #1417. A wake, a completed turn and the final request each cross
    /// the boundary once. Cleanup must receive the original exit reason.
    #[test]
    fn a_session_stops_on_the_exact_exit_request() {
        for stop in [
            Exit::Clean,
            Exit::EndConversation,
            Exit::TerminalFailure,
            Exit::Immediate,
        ] {
            let mut calls = 0;
            let mut steps = [Step::Prompt, Step::Prompt, Step::Exit(stop)].into_iter();
            let exit = run_until_exit(|| {
                calls += 1;
                steps.next().ok_or("read past exit")
            });
            assert_eq!(exit, Ok(stop));
            assert_eq!(calls, 3);
        }
    }

    /// #1417. An I/O or setup error propagates to the caller as before.
    #[test]
    fn an_error_does_not_request_a_new_turn_or_a_clean_exit() {
        let mut steps = [
            Ok(Step::Prompt),
            Err("read failed"),
            Ok(Step::Exit(Exit::Clean)),
        ]
        .into_iter();
        assert_eq!(run_until_exit(|| steps.next().unwrap()), Err("read failed"));
        assert_eq!(steps.len(), 1);
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
