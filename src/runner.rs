use crate::{App, Reply, Status, quote, token};
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::{Pid, setsid};
use serde_json::Value;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};
use tempfile::NamedTempFile;

struct Deadline<'a> {
    app: &'a App,
    start: Instant,
    exited: OnceLock<Instant>,
}

impl Deadline<'_> {
    fn expired(&self) -> bool {
        self.app.canceled.load(Ordering::Relaxed)
            || (!self.app.timeout.is_zero() && self.start.elapsed() >= self.app.timeout)
            || self
                .exited
                .get()
                .is_some_and(|at| at.elapsed() >= Duration::from_secs(2))
    }

    fn ready(&self, stream: &impl AsFd, events: PollFlags) -> io::Result<()> {
        let mut descriptors = [PollFd::new(stream.as_fd(), events)];
        while !self.expired() {
            match poll(&mut descriptors, 20u16) {
                Ok(0) | Err(nix::errno::Errno::EINTR) => continue,
                Ok(_) => return Ok(()),
                Err(error) => return Err(error.into()),
            }
        }
        Err(io::ErrorKind::TimedOut.into())
    }

    fn send(&self, mut pipe: impl Write + AsFd, mut bytes: &[u8]) -> io::Result<()> {
        fcntl(&pipe, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        while !bytes.is_empty() {
            self.ready(&pipe, PollFlags::POLLOUT)?;
            match pipe.write(bytes) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(count) => bytes = &bytes[count..],
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Capture {
    prefix: Vec<u8>,
    tail: Vec<u8>,
    total: usize,
    interrupted: bool,
}

impl Capture {
    fn read(
        stream: Option<impl Read + AsFd>,
        limit: usize,
        deadline: Option<&Deadline>,
    ) -> io::Result<Self> {
        let mut capture = Self::default();
        let Some(mut reader) = stream else {
            return Ok(capture);
        };
        let mut block = [0; 16384];
        loop {
            if let Some(deadline) = deadline
                && let Err(error) = deadline.ready(&reader, PollFlags::POLLIN)
            {
                if error.kind() != io::ErrorKind::TimedOut {
                    return Err(error);
                }
                capture.interrupted = true;
                return Ok(capture);
            }
            let count = match reader.read(&mut block) {
                Ok(0) => return Ok(capture),
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            capture.total += count;
            capture
                .prefix
                .extend_from_slice(&block[..count.min(limit - capture.prefix.len())]);
            capture
                .tail
                .extend_from_slice(&block[count.saturating_sub(256)..count]);
            capture.tail.drain(..capture.tail.len().saturating_sub(256));
        }
    }

    fn completion(&mut self, marker: &str) -> Option<i32> {
        let tail = String::from_utf8_lossy(&self.tail);
        let (_, suffix) = tail.rsplit_once(marker)?;
        let code = suffix.strip_suffix('\n')?.parse::<u8>().ok()?;
        self.total -= marker.len() + suffix.len();
        self.prefix.truncate(self.total);
        Some(i32::from(code))
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.prefix).into_owned()
    }
}

fn unknown(reason: &str) -> Reply {
    let mut reply = Reply::failure("OUTCOME_UNKNOWN", reason);
    reply.status = Status::Unknown;
    reply
}

fn connection_failure(log: &Capture) -> Reply {
    let text = format!("{}\n{}", log.text(), String::from_utf8_lossy(&log.tail));
    if text.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
        || text.contains("Host key verification failed")
    {
        Reply::failure(
            "HOST_KEY_REJECTED",
            "verify the fingerprint independently and provision known_hosts",
        )
    } else if [
        "Permission denied (",
        "Too many authentication failures",
        "UNPROTECTED PRIVATE KEY FILE",
    ]
    .iter()
    .any(|message| text.contains(message))
    {
        Reply::failure(
            "AUTH_FAILED",
            "configure a key or unlock it in ssh-agent; passwords are disabled",
        )
    } else if [
        "Could not resolve hostname",
        "Connection refused",
        "No route to host",
        "Connection timed out",
        "Operation timed out",
        "Network is unreachable",
        "No address associated with hostname",
    ]
    .iter()
    .any(|message| text.contains(message))
    {
        Reply::failure("CONNECT_FAILED", "SSH could not establish the connection")
    } else {
        unknown("connection lost; remote work may have started")
    }
}

impl App {
    pub fn ssh_options(&self) -> Vec<String> {
        let mut options = vec!["-T".to_owned()];
        for setting in [
            "BatchMode=yes",
            "PasswordAuthentication=no",
            "KbdInteractiveAuthentication=no",
            "PreferredAuthentications=publickey",
            "StrictHostKeyChecking=yes",
            "ConnectTimeout=15",
            "ConnectionAttempts=1",
            "ServerAliveInterval=15",
            "ServerAliveCountMax=3",
            "ForwardAgent=no",
            "PermitLocalCommand=no",
            "ClearAllForwardings=yes",
            "RequestTTY=no",
        ] {
            options.extend(["-o".to_owned(), setting.to_owned()]);
        }
        if !self.config.is_empty() {
            options.extend(["-F".to_owned(), self.config.clone()]);
        }
        options
    }

    pub fn local(&self, name: &str, args: &[String]) -> Reply {
        let mut command = Command::new(name);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        self.run_process(command, None, None)
    }

    pub fn ssh_direct(&self, args: &[String]) -> Reply {
        let log = match NamedTempFile::new() {
            Ok(log) => log,
            Err(error) => return Reply::failure("LOCAL_IO", error),
        };
        let mut command = Command::new("ssh");
        command
            .arg("-E")
            .arg(log.path())
            .args(["-o", "LogLevel=ERROR"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        self.run_process(command, Some(log), None)
    }

    fn ssh(
        &self,
        host: &str,
        remote: &str,
        input: Stdio,
        output: Stdio,
        script: Option<(&str, &str)>,
    ) -> Reply {
        let log = match NamedTempFile::new() {
            Ok(log) => log,
            Err(error) => return Reply::failure("LOCAL_IO", error),
        };
        let mut command = Command::new("ssh");
        command
            .arg("-E")
            .arg(log.path())
            .args(["-o", "LogLevel=ERROR"])
            .args(self.ssh_options())
            .args([host, remote])
            .stdin(input)
            .stdout(output);
        self.run_process(command, Some(log), script)
    }

    pub fn stream(&self, host: &str, remote: &str, input: Stdio, output: Stdio) -> Reply {
        self.ssh(host, remote, input, output, None)
    }

    pub fn script(&self, host: &str, script: &str) -> Reply {
        let marker = match token() {
            Ok(random) => format!("\nVPSCTL_{random}:"),
            Err(error) => return Reply::failure("LOCAL_IO", error),
        };
        let loader = format!(
            r#"mask=$(umask)
umask 077
tmp=$(mktemp "${{TMPDIR:-/tmp}}/vpsctl-script.XXXXXXXX") || exit $?
trap 'rm -f -- "$tmp"' 0
trap 'exit 130' 1 2 15
cat > "$tmp" || exit $?
[ "$(wc -c < "$tmp")" -eq {} ] || exit 1
umask "$mask"
sh "$tmp" < /dev/null"#,
            script.len()
        );
        let remote = format!(
            "sh -c {}; rc=$?; printf '{marker}%s\\n' \"$rc\" >&2; exit 0",
            quote(&loader)
        );
        self.ssh(
            host,
            &remote,
            Stdio::piped(),
            Stdio::piped(),
            Some((script, &marker)),
        )
    }

    fn wait(child: &mut Child, deadline: &Deadline) -> Option<i32> {
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.code(),
                Ok(None) if !deadline.expired() => thread::sleep(Duration::from_millis(5)),
                _ => {
                    let _ = killpg(Pid::from_raw(child.id() as i32), Signal::SIGKILL);
                    let _ = child.wait();
                    return None;
                }
            }
        }
    }

    fn run_process(
        &self,
        mut command: Command,
        log: Option<NamedTempFile>,
        script: Option<(&str, &str)>,
    ) -> Reply {
        if self.canceled.load(Ordering::Relaxed) {
            return Reply::failure("CANCELED", "canceled before launch");
        }
        command
            .env("LC_ALL", "C")
            .env("SSH_ASKPASS_REQUIRE", "never")
            .stderr(Stdio::piped());
        unsafe {
            command.pre_exec(|| setsid().map(|_| ()).map_err(io::Error::from));
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                let code = if error.kind() == io::ErrorKind::NotFound {
                    "DEPENDENCY_MISSING"
                } else {
                    "DEPENDENCY_ERROR"
                };
                return Reply::failure(
                    code,
                    format!("{}: {error}", command.get_program().to_string_lossy()),
                );
            }
        };
        drop(command);
        let limit = self.max_output;
        let deadline = Deadline {
            app: self,
            start: Instant::now(),
            exited: OnceLock::new(),
        };
        let (exit, output, errors, sent) = thread::scope(|scope| {
            let deadline = &deadline;
            let input = child.stdin.take();
            let output = child.stdout.take();
            let errors = child.stderr.take();
            let writer = input
                .zip(script)
                .map(|(pipe, (text, _))| scope.spawn(move || deadline.send(pipe, text.as_bytes())));
            let reader = scope.spawn(move || Capture::read(output, limit, Some(deadline)));
            let diagnostics = scope.spawn(move || Capture::read(errors, limit, Some(deadline)));
            let exit = Self::wait(&mut child, deadline);
            deadline.exited.get_or_init(Instant::now);
            (
                exit,
                reader.join().unwrap(),
                diagnostics.join().unwrap(),
                writer.is_none_or(|handle| handle.join().unwrap().is_ok()),
            )
        });
        let (Ok(output), Ok(mut errors)) = (output, errors) else {
            return unknown("failed to capture process output");
        };
        let ssh = log.is_some();
        let log = Capture::read(log, limit, None).unwrap_or_default();
        let exit = exit.filter(|_| !output.interrupted && !errors.interrupted);
        let mut reply = match (exit, script) {
            (None, _) => {
                unknown("local wait canceled, timed out or interrupted; remote work may continue")
            }
            (Some(0), _) if !sent => unknown("script delivery was interrupted"),
            (Some(0), Some((_, marker))) => match errors.completion(marker) {
                Some(code) => {
                    let mut result = Reply::success(Value::Null);
                    result.exit_code = Some(code);
                    result
                }
                None => unknown("SSH returned without a valid remote completion marker"),
            },
            (Some(code), _) if ssh && (code == 255 || script.is_some()) => connection_failure(&log),
            (Some(code), _) => {
                let mut result = if code != 0 && !ssh {
                    Reply::failure("COMMAND_FAILED", "local command failed")
                } else {
                    Reply::success(Value::Null)
                };
                result.exit_code = Some(code);
                result
            }
        };
        reply.truncated = output.total > limit || errors.total + log.total > limit;
        reply.stdout = output.text();
        let count = log.prefix.len().min(limit - errors.prefix.len());
        errors.prefix.extend_from_slice(&log.prefix[..count]);
        reply.stderr = errors.text();
        reply
    }
}
