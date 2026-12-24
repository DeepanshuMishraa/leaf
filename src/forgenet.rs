//! How leaf reaches a self-hosted forge: its CLI, run with a time and size
//! limit, and an HTTP agent that trusts the system's certificates.
//! `forgejo` and `gitlab` build their requests on it.

use std::process::{Command, Output, Stdio};
use std::sync::LazyLock;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use ureq::tls::{Certificate, RootCerts, TlsConfig};

pub(crate) const MAX_JSON_BYTES: u64 = 8 * 1024 * 1024;
pub(crate) const DIAGNOSTIC_BYTES: u64 = 64 * 1024;

/// Trusts the system's certificates: a self-hosted instance can use a CA
/// installed on the local system.
pub(crate) static SYSTEM_TLS: LazyLock<TlsConfig> = LazyLock::new(|| {
    let native = rustls_native_certs::load_native_certs().certs;
    if native.is_empty() {
        TlsConfig::default()
    } else {
        let roots = native
            .iter()
            .map(|cert| Certificate::from_der(cert.as_ref()).to_owned());
        TlsConfig::builder()
            .root_certs(RootCerts::from(roots))
            .build()
    }
});

pub(crate) static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .tls_config(SYSTEM_TLS.clone())
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(12)))
        .build()
        .into()
});

/// How long to wait before each new try in [`past_renewal`].
const RENEWAL_WAITS: [Duration; 3] = [
    Duration::from_millis(300),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

/// Asks `glab`, and asks again if it lost a race to renew its sign-in. An
/// expired sign-in can be renewed once, so of several `glab`s started
/// together one renews it and the rest fail with `invalid_grant`, until the
/// first has saved the new one.
pub(crate) fn past_renewal<T, E>(
    mut ask: impl FnMut() -> Result<T, E>,
    cause: impl Fn(&E) -> String,
) -> Result<T, E> {
    let mut answer = ask();
    for wait in RENEWAL_WAITS {
        match &answer {
            Err(failed) if cause(failed).contains("invalid_grant") => std::thread::sleep(wait),
            _ => break,
        }
        answer = ask();
    }
    answer
}

pub(crate) fn run_cli(command: Command, timeout: Duration, limit: u64) -> Result<Output, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        use futures_util::future::try_join;
        let mut child = tokio::process::Command::from(command)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| e.to_string())?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // Drain both pipes while waiting. Dropping the timed-out future also
        // drops its pipes, even if a wrapper left them open in a subprocess.
        let done = async {
            let read = try_join(
                read_cli(stdout, limit, "stdout"),
                read_cli(stderr, DIAGNOSTIC_BYTES, "stderr"),
            );
            let wait = async { child.wait().await.map_err(|e| e.to_string()) };
            let ((stdout, stderr), status) = try_join(read, wait).await?;
            Ok(Output {
                status,
                stdout,
                stderr,
            })
        };
        let failure = match tokio::time::timeout(timeout, done).await {
            Ok(Ok(output)) => return Ok(output),
            Ok(Err(cause)) => cause,
            Err(_) => format!("timed out after {} seconds", timeout.as_secs_f64()),
        };
        let _ = child.start_kill();
        let _ = child.wait().await;
        Err(failure)
    })
}

async fn read_cli(
    pipe: Option<impl AsyncRead + Unpin>,
    limit: u64,
    name: &str,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let pipe = pipe.ok_or_else(|| format!("could not capture {name}"))?;
    pipe.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > limit {
        return Err(format!("{name} exceeded the {limit}-byte limit"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_sign_in_renewal_is_asked_again_and_other_failures_are_not() {
        let run = |answers: &[Result<u8, &'static str>]| {
            let mut asked = 0;
            let answer = past_renewal(
                || {
                    asked += 1;
                    answers[asked - 1]
                },
                |failed| (*failed).to_owned(),
            );
            (answer, asked)
        };
        let lost = Err("oauth2: \"invalid_grant\".");
        assert_eq!(run(&[lost, Ok(1)]), (Ok(1), 2));
        assert_eq!(run(&[Err("no such project")]), (Err("no such project"), 1));
        // A sign-in that is really over still ends.
        assert_eq!(run(&[lost, lost, lost, lost]), (lost, 4));
    }

    #[test]
    #[cfg(unix)]
    fn the_cli_deadline_stops_a_stalled_process() {
        let mut command = Command::new("sh");
        command.args(["-c", "exec sleep 30"]);
        let err = run_cli(command, Duration::from_millis(50), 100).unwrap_err();
        assert!(err.contains("timed out"), "{err}");
    }

    #[test]
    #[cfg(unix)]
    fn the_cli_stops_when_either_pipe_exceeds_its_limit() {
        for (script, stream) in [
            ("while :; do printf '1234567890'; done", "stdout"),
            ("while :; do printf '1234567890' >&2; done", "stderr"),
        ] {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            let err = run_cli(command, Duration::from_secs(5), 64).unwrap_err();
            assert!(err.starts_with(stream), "{err}");
        }
    }
}
