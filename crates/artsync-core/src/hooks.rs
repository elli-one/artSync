//! Commands that a job runs before and after the run (`hooks.pre`, `hooks.post`).
//!
//! They are run by `/bin/sh` in a session of their own: without a terminal, so they can
//! never wait for input, and so that everything they started can be ended together.

use std::collections::VecDeque;
use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process_group};
use serde::Serialize;

use crate::names::visible;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HookPhase {
    /// Before source and target are scanned.
    Pre,
    /// After the run, whatever its result.
    Post,
}

impl HookPhase {
    pub fn name(self) -> &'static str {
        match self {
            Self::Pre => "pre",
            Self::Post => "post",
        }
    }
}

/// What the commands are told in environment variables (`ARTSYNC_…`).
#[derive(Debug, Clone)]
pub struct HookContext {
    pub job_id: String,
    pub job_file: PathBuf,
    pub source: PathBuf,
    pub target: PathBuf,
    /// Replaces `{date}` in the command.
    pub started: jiff::Timestamp,
    /// Only for `post`: status of the run, or `not_started`.
    pub status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    Exit(i32),
    Signal(i32),
    TimedOut,
    Cancelled,
    Error(String),
}

impl std::fmt::Display for HookOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exit(0) => f.write_str("ok"),
            Self::Exit(code) => write!(f, "exit code {code}"),
            Self::Signal(n) => write!(f, "ended by signal {n}"),
            Self::TimedOut => f.write_str("stopped, because it took too long (hooks.timeout_s)"),
            Self::Cancelled => f.write_str("cancelled by the user"),
            Self::Error(e) => write!(f, "could not be started: {e}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct HookResult {
    pub phase: HookPhase,
    pub command: String,
    /// Standard output and errors, control characters made visible.
    pub output: String,
    /// Only the end of the output was kept.
    pub shortened: bool,
    pub outcome: HookOutcome,
    pub duration: Duration,
}

impl HookResult {
    pub fn is_ok(&self) -> bool {
        self.outcome == HookOutcome::Exit(0)
    }
}

/// As much of the output is kept for the log.
const MAX_OUTPUT: usize = 64 << 10;
/// Longer lines are divided.
const MAX_LINE: usize = 4 << 10;
/// Between the request to end and the forced end.
const GRACE: Duration = Duration::from_secs(5);

/// Runs a command and waits for it, at most `timeout`. `on_line` receives the output as
/// it arrives.
pub fn run_hook(
    phase: HookPhase,
    command: &str,
    context: &HookContext,
    timeout: Option<Duration>,
    cancel: &AtomicBool,
    on_line: &mut dyn FnMut(&str),
) -> HookResult {
    let clock = Instant::now();
    let mut output = Output::default();
    let outcome = match start(phase, command, context) {
        Ok(child) => wait(child, clock, timeout, cancel, &mut |line| {
            on_line(line);
            output.push(line);
        }),
        Err(e) => HookOutcome::Error(e.to_string()),
    };
    HookResult {
        phase,
        command: command.to_owned(),
        output: output.lines.into_iter().collect::<Vec<_>>().join("\n"),
        shortened: output.shortened,
        outcome,
        duration: clock.elapsed(),
    }
}

#[derive(Default)]
struct Output {
    lines: VecDeque<String>,
    size: usize,
    shortened: bool,
}

impl Output {
    fn push(&mut self, line: &str) {
        self.size += line.len() + 1;
        self.lines.push_back(line.to_owned());
        while self.size > MAX_OUTPUT
            && let Some(first) = self.lines.pop_front()
        {
            self.size -= first.len() + 1;
            self.shortened = true;
        }
    }
}

fn start(phase: HookPhase, command: &str, c: &HookContext) -> std::io::Result<Child> {
    let date = c
        .started
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d_%H%M%S")
        .to_string();
    let script = command.replace("{date}", &date);
    let prepare = |mut cmd: Command| {
        cmd.arg("-c")
            .arg(&script)
            // The target must not be in use when it is to be unmounted.
            .current_dir("/")
            .env("ARTSYNC_HOOK", phase.name())
            .env("ARTSYNC_JOB", &c.job_id)
            .env("ARTSYNC_JOB_FILE", &c.job_file)
            .env("ARTSYNC_SOURCE", &c.source)
            .env("ARTSYNC_TARGET", &c.target)
            .env_remove("ARTSYNC_STATUS")
            .envs(c.status.iter().map(|s| ("ARTSYNC_STATUS", s)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    };
    let mut cmd = Command::new("setsid");
    cmd.arg("/bin/sh");
    match prepare(cmd).spawn() {
        // Part of util-linux, so hardly ever missing. A process group is almost as good.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut cmd = prepare(Command::new("/bin/sh"));
            cmd.process_group(0).spawn()
        }
        r => r,
    }
}

fn wait(
    mut child: Child,
    clock: Instant,
    timeout: Option<Duration>,
    cancel: &AtomicBool,
    on_line: &mut dyn FnMut(&str),
) -> HookOutcome {
    let (send, receive) = channel();
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|p| Box::new(p) as _),
        child.stderr.take().map(|p| Box::new(p) as _),
    ];
    for mut pipe in pipes.into_iter().flatten() {
        let send = send.clone();
        // Not joined: a process left in the background may keep the pipe open.
        std::thread::spawn(move || {
            let mut rest = Vec::new();
            let mut buffer = [0; 4096];
            loop {
                let n = match pipe.read(&mut buffer) {
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Ok(n) if n > 0 => n,
                    _ => break,
                };
                rest.extend_from_slice(&buffer[..n]);
                while let Some(end) = rest
                    .iter()
                    .position(|&b| b == b'\n')
                    .or((rest.len() > MAX_LINE).then_some(MAX_LINE))
                {
                    let mut line: Vec<u8> = rest.drain(..=end).collect();
                    if line.last() == Some(&b'\n') {
                        line.pop();
                    }
                    if send.send(line).is_err() {
                        return;
                    }
                }
            }
            if !rest.is_empty() {
                let _ = send.send(rest);
            }
        });
    }
    drop(send);

    let mut show = |line: Vec<u8>| on_line(&visible(&String::from_utf8_lossy(&line)));
    let mut stopped: Option<(HookOutcome, Instant)> = None;
    let mut killed = false;
    let status = loop {
        next_line(&receive, &mut show);
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {}
            Err(e) => return HookOutcome::Error(e.to_string()),
        }
        if let Some((_, since)) = &stopped {
            if since.elapsed() > GRACE && !killed {
                kill(&child, Signal::KILL);
                killed = true;
            }
        } else {
            let why = if cancel.load(Ordering::Relaxed) {
                HookOutcome::Cancelled
            } else if timeout.is_some_and(|t| clock.elapsed() > t) {
                HookOutcome::TimedOut
            } else {
                continue;
            };
            kill(&child, Signal::TERM);
            stopped = Some((why, Instant::now()));
        }
    };
    // What was written last; but do not wait for processes in the background.
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end && next_line(&receive, &mut show) {}
    if let Some((why, _)) = stopped {
        // Whatever ignored the request.
        kill(&child, Signal::KILL);
        return why;
    }
    match (status.code(), status.signal()) {
        (Some(c), _) => HookOutcome::Exit(c),
        (None, s) => HookOutcome::Signal(s.unwrap_or(0)),
    }
}

/// Returns whether more may follow.
fn next_line(receive: &Receiver<Vec<u8>>, show: &mut impl FnMut(Vec<u8>)) -> bool {
    const TICK: Duration = Duration::from_millis(50);
    match receive.recv_timeout(TICK) {
        Ok(line) => show(line),
        Err(RecvTimeoutError::Timeout) => {}
        Err(RecvTimeoutError::Disconnected) => {
            std::thread::sleep(TICK);
            return false;
        }
    }
    true
}

/// Ends the command and everything it started.
fn kill(child: &Child, signal: Signal) {
    let _ = kill_process_group(Pid::from_child(child), signal);
}

/// The commands as they are shown to the user, one per line.
pub fn list(commands: &[String]) -> String {
    let shown: Vec<_> = commands.iter().map(|c| visible(c)).collect();
    shown.join("; ")
}

impl HookContext {
    pub fn new(job_id: &str, job_file: &Path, job: &artsync_config::Job) -> Self {
        Self {
            job_id: job_id.to_owned(),
            job_file: job_file.to_owned(),
            source: job.source.clone(),
            target: job.target.clone(),
            started: jiff::Timestamp::now(),
            status: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(command: &str, timeout: u64, cancel: bool) -> HookResult {
        let job = artsync_config::Job::new("J", "/s/a b", "/t");
        let mut context = HookContext::new("g/j", Path::new("/j.json"), &job);
        context.status = Some("warnings".into());
        run_hook(
            HookPhase::Post,
            command,
            &context,
            Some(Duration::from_millis(timeout)),
            &AtomicBool::new(cancel),
            &mut |_| {},
        )
    }

    #[test]
    fn results_and_output() {
        let r = run(
            r#"echo "$ARTSYNC_JOB|$ARTSYNC_SOURCE|$ARTSYNC_STATUS|$PWD"; printf 'a\033[31m' >&2"#,
            10_000,
            false,
        );
        assert!(r.is_ok(), "{r:?}");
        assert!(r.output.contains("g/j|/s/a b|warnings|/"), "{r:?}");
        assert!(r.output.contains(r"a\u{1b}[31m"), "{r:?}");
        assert_eq!(run("exit 3", 10_000, false).outcome, HookOutcome::Exit(3));
        assert_eq!(
            run("kill -9 $$", 10_000, false).outcome,
            HookOutcome::Signal(9)
        );
        let r = run("echo {date}", 10_000, false);
        assert_eq!(r.output.len(), "2026-12-21_153000".len(), "{r:?}");
        // Never waits for input, not even from the terminal.
        let r = run("cat; read x < /dev/tty || echo none", 10_000, false);
        assert!(r.output.contains("none"), "{r:?}");
        let r = run("seq 100000", 10_000, false);
        assert!(r.shortened && r.output.len() <= MAX_OUTPUT && r.output.ends_with("100000"));
    }

    #[test]
    fn ending_everything_that_was_started() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("late");
        let command = format!("(sleep 1; touch {}) & sleep 30", file.display());
        let r = run(&command, 200, false);
        assert_eq!(r.outcome, HookOutcome::TimedOut);
        assert!(r.duration < Duration::from_secs(3), "{r:?}");
        assert_eq!(
            run("sleep 30", 60_000, true).outcome,
            HookOutcome::Cancelled
        );
        std::thread::sleep(Duration::from_millis(1200));
        assert!(!file.exists());
    }

    #[test]
    fn a_background_process_does_not_block() {
        let r = run("sleep 5 & echo done", 10_000, false);
        assert!(r.is_ok() && r.duration < Duration::from_secs(3), "{r:?}");
        assert_eq!(r.output, "done");
    }
}
