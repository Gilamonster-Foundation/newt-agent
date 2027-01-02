use super::{
    callback_request_target, check_login_cancel, parse_callback, validate_authorization_response,
    write_callback_response,
};
use std::io::{ErrorKind, Read};
use std::net::TcpListener;
use std::sync::{atomic::AtomicBool, Arc};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_millis(25);

fn remaining(deadline: Instant, cancel: Option<&AtomicBool>) -> anyhow::Result<Duration> {
    check_login_cancel(cancel)?;
    let left = deadline.saturating_duration_since(Instant::now());
    anyhow::ensure!(!left.is_zero(), "timed out waiting for OAuth callback");
    Ok(left)
}

fn read_headers(
    stream: &mut impl Read,
    buf: &mut [u8],
    deadline: Instant,
    cancel: Option<&AtomicBool>,
) -> anyhow::Result<Option<usize>> {
    let request_deadline = Instant::now() + Duration::from_secs(2);
    let mut n = 0;
    loop {
        let left = remaining(deadline, cancel)?
            .min(request_deadline.saturating_duration_since(Instant::now()));
        if left.is_zero() {
            return Ok(None);
        }
        match stream.read(&mut buf[n..]) {
            Ok(0) => return Ok(Some(n)),
            Ok(count) => {
                n += count;
                if n == buf.len() || buf[..n].windows(4).any(|end| end == b"\r\n\r\n") {
                    return Ok(Some(n));
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(_) => return Ok(None),
        }
    }
}

pub(super) fn wait_for_oauth_callback_until(
    listener: TcpListener,
    expected_callback_path: String,
    expected_state: String,
    expected_issuer: String,
    issuer_parameter_advertised: bool,
    cancel: Option<Arc<AtomicBool>>,
    deadline: Instant,
) -> anyhow::Result<String> {
    listener.set_nonblocking(true)?;
    loop {
        let left = remaining(deadline, cancel.as_deref())?;
        let (mut stream, _) = match listener.accept() {
            Ok(connection) => connection,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(POLL_INTERVAL.min(left));
                continue;
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(POLL_INTERVAL.min(left)))?;
        stream.set_write_timeout(Some(POLL_INTERVAL.min(left)))?;
        let mut buf = [0u8; 8192];
        let Some(n) = read_headers(&mut stream, &mut buf, deadline, cancel.as_deref())? else {
            write_callback_response(&mut stream, "408 Request Timeout", b"Invalid callback");
            continue;
        };
        let request = match std::str::from_utf8(&buf[..n]) {
            Ok(request) if request.contains("\r\n\r\n") => request,
            _ => {
                write_callback_response(&mut stream, "400 Bad Request", b"Invalid callback");
                continue;
            }
        };
        let target = match callback_request_target(request) {
            Ok(target) => target,
            Err(_) => {
                write_callback_response(&mut stream, "400 Bad Request", b"Invalid callback");
                continue;
            }
        };
        let returned_path = target.split_once('?').map_or(target, |(path, _)| path);
        if returned_path != expected_callback_path {
            write_callback_response(&mut stream, "404 Not Found", b"Unknown callback path");
            continue;
        }
        remaining(deadline, cancel.as_deref())?;
        let callback = parse_callback(target);
        match validate_authorization_response(
            &callback,
            &expected_state,
            &expected_issuer,
            issuer_parameter_advertised,
        ) {
            Ok(code) => {
                write_callback_response(
                        &mut stream,
                        "200 OK",
                        newt_core::build_info::name_the_agent("<html><body><h2>Authorization successful</h2><p>You can close this tab and return to {agent}.</p></body></html>").as_bytes(),
                    );
                return Ok(code);
            }
            Err(error)
                if callback.state.as_deref() == Some(expected_state.as_str())
                    && callback.error.is_some() =>
            {
                write_callback_response(&mut stream, "400 Bad Request", b"Authorization rejected");
                return Err(error);
            }
            Err(_) => {
                write_callback_response(&mut stream, "400 Bad Request", b"Invalid callback");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn cancellation_during_an_incomplete_request_stops_before_the_next_read() {
        struct PartialRequest<'a>(&'a AtomicBool);
        impl Read for PartialRequest<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                assert!(!self.0.swap(true, Ordering::Release));
                buf[..3].copy_from_slice(b"GET");
                Ok(3)
            }
        }

        let cancel = AtomicBool::new(false);
        let err = read_headers(
            &mut PartialRequest(&cancel),
            &mut [0; 64],
            Instant::now() + Duration::from_secs(300),
            Some(&cancel),
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "MCP login cancelled");
    }

    #[test]
    #[ignore = "expensive: real loopback callback socket"]
    fn expired_deadline_rejects_even_a_queued_valid_callback_and_releases_the_port() {
        assert_eq!(
            late_callback(None, Instant::now()),
            "timed out waiting for OAuth callback"
        );
    }

    #[test]
    #[ignore = "expensive: real loopback callback socket"]
    fn explicit_cancel_rejects_a_late_valid_callback_and_releases_the_port() {
        let signal = Arc::new(AtomicBool::new(false));
        assert_eq!(
            late_callback(Some(signal), Instant::now() + Duration::from_secs(300)),
            "MCP login cancelled"
        );
    }

    fn late_callback(cancel: Option<Arc<AtomicBool>>, deadline: Instant) -> String {
        use std::io::Write;
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        if let Some(flag) = &cancel {
            flag.store(true, Ordering::Release);
        }
        let mut browser = std::net::TcpStream::connect(address).unwrap();
        browser
            .write_all(b"GET /callback?code=fixture&state=known HTTP/1.0\r\n\r\n")
            .unwrap();
        let err = wait_for_oauth_callback_until(
            listener,
            "/callback".into(),
            "known".into(),
            "https://192.0.2.1".into(),
            false,
            cancel,
            deadline,
        )
        .unwrap_err();
        assert!(TcpListener::bind(address).is_ok());
        err.to_string()
    }
}

// Model: gpt-6.2-astra | Harness: Codex | Operator: S Hartsock | Time: 20:13 EST | Date: 2026-12-09
