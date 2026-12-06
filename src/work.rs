// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Shared concurrency and cancellation primitives for `yt-dlp` work.
//!
//! * [`CancelToken`] - cooperative cancellation shared by a workflow.
//! * [`WorkLimiter`] - one process limit across lookup and download, plus per-key
//!   serialization so two jobs never target the same output at once.
//! * [`CommandRunner`] / [`SystemCommandRunner`] - run an external command in its
//!   own process group with a timeout and prompt terminate/kill cancellation.
//! * [`run_bounded`] - process items with at most N in flight, delivering every
//!   callback on the calling thread.

use std::collections::HashSet;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Smallest shared limit.
pub const MIN_PARALLEL_WORK: usize = 1;
/// Largest shared limit.
pub const MAX_PARALLEL_WORK: usize = 5;
/// Poll interval while waiting for capacity or a process.
pub const PROCESS_POLL: Duration = Duration::from_millis(50);
/// Grace period between SIGTERM and SIGKILL.
pub const PROCESS_TERMINATE: Duration = Duration::from_secs(2);

/// Cooperative cancellation flag.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// A fresh, not cancelled token.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Request cancellation.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Whether cancellation was requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Default)]
struct LimiterState {
    active: usize,
    limit: usize,
    keys: HashSet<String>,
}

/// Enforces one process limit across lookup and download operations.
#[derive(Debug)]
pub struct WorkLimiter {
    state: Mutex<LimiterState>,
    changed: Condvar,
}

impl Default for WorkLimiter {
    fn default() -> Self {
        Self::new(MAX_PARALLEL_WORK)
    }
}

/// A held limiter slot; released on drop.
#[derive(Debug)]
pub struct WorkSlot<'a> {
    limiter: &'a WorkLimiter,
    key: Option<String>,
}

impl Drop for WorkSlot<'_> {
    fn drop(&mut self) {
        let mut state = self.limiter.lock();
        state.active -= 1;
        if let Some(key) = &self.key {
            state.keys.remove(key);
        }
        self.limiter.changed.notify_all();
    }
}

impl WorkLimiter {
    /// A limiter with `limit` slots (clamped to 1..=5).
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new(LimiterState {
                limit: clamp_limit(limit),
                ..LimiterState::default()
            }),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LimiterState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Current limit.
    #[must_use]
    pub fn limit(&self) -> usize {
        self.lock().limit
    }

    /// Slots in use.
    #[must_use]
    pub fn active(&self) -> usize {
        self.lock().active
    }

    /// Apply a new limit to work that has not acquired a slot yet.
    pub fn configure(&self, limit: usize) {
        self.lock().limit = clamp_limit(limit);
        self.changed.notify_all();
    }

    /// Wait for capacity (and for `key` to be free); `None` when cancelled first.
    #[must_use]
    pub fn acquire(&self, cancel: &CancelToken, key: Option<&str>) -> Option<WorkSlot<'_>> {
        let mut state = self.lock();
        loop {
            if cancel.is_cancelled() {
                return None;
            }
            let busy_key = key.is_some_and(|key| state.keys.contains(key));
            if state.active < state.limit && !busy_key {
                break;
            }
            state = self
                .changed
                .wait_timeout(state, PROCESS_POLL)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        state.active += 1;
        if let Some(key) = key {
            state.keys.insert(key.to_owned());
        }
        Some(WorkSlot {
            limiter: self,
            key: key.map(str::to_owned),
        })
    }
}

fn clamp_limit(limit: usize) -> usize {
    limit.clamp(MIN_PARALLEL_WORK, MAX_PARALLEL_WORK)
}

/// Captured result of a finished command.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandOutput {
    /// Exit code (`-1` when killed by a signal).
    pub status: i32,
    /// Standard output (UTF-8, lossy).
    pub stdout: String,
    /// Standard error (UTF-8, lossy).
    pub stderr: String,
}

/// Why a command produced no output.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CommandError {
    /// The cancel token fired; the process group was terminated.
    #[error("work cancelled")]
    Cancelled,
    /// The timeout elapsed; the process group was terminated.
    #[error("timed out after {0}s")]
    TimedOut(u64),
    /// The command could not be started.
    #[error("{0}")]
    Spawn(String),
}

/// Waiting for a started process can fail when the system loses track of it.
impl From<std::io::Error> for CommandError {
    fn from(error: std::io::Error) -> Self {
        Self::Spawn(error.to_string())
    }
}

/// Runs external commands; replaced by scripted fakes in tests.
pub trait CommandRunner: Send + Sync {
    /// Run `command` (program plus arguments, never through a shell).
    ///
    /// # Errors
    /// Cancellation, timeout or spawn failure.
    fn run(
        &self,
        command: &[String],
        cancel: &CancelToken,
        timeout: Duration,
    ) -> Result<CommandOutput, CommandError>;
}

/// Runs real processes in their own process group.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(
        &self,
        command: &[String],
        cancel: &CancelToken,
        timeout: Duration,
    ) -> Result<CommandOutput, CommandError> {
        let (program, args) = command
            .split_first()
            .ok_or_else(|| CommandError::Spawn("empty command".into()))?;
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|error| CommandError::Spawn(format!("Could not run {program}: {error}")))?;
        let stdout = drain(child.stdout.take().expect("stdout is piped"));
        let stderr = drain(child.stderr.take().expect("stderr is piped"));
        let started = Instant::now();
        let status = loop {
            if cancel.is_cancelled() {
                terminate(&mut child);
                return Err(CommandError::Cancelled);
            }
            if started.elapsed() >= timeout {
                terminate(&mut child);
                return Err(CommandError::TimedOut(timeout.as_secs()));
            }
            if let Some(status) = child.try_wait()? {
                break status;
            }
            std::thread::sleep(PROCESS_POLL.min(timeout));
        };
        // A grandchild can keep the pipes open after the leader exited; reading
        // stays bounded by the same timeout and cancellation, then the rest of
        // the process group is killed so the readers see end of file.
        while !(stdout.is_finished() && stderr.is_finished()) {
            if cancel.is_cancelled() || started.elapsed() >= timeout {
                signal_group(&child, libc::SIGKILL);
                break;
            }
            std::thread::sleep(PROCESS_POLL.min(timeout));
        }
        Ok(CommandOutput {
            status: status.code().unwrap_or(-1),
            stdout: stdout.join().unwrap_or_default(),
            stderr: stderr.join().unwrap_or_default(),
        })
    }
}

fn drain(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        // A broken pipe only truncates diagnostics; the exit code still counts.
        let _ = pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

fn signal_group(child: &Child, signal: i32) {
    // Linux process ids are at most 2^22 (`pid_max`), so they fit an `i32`.
    let pid = child.id().cast_signed();
    // SAFETY: `killpg` only sends a signal; `pid` is the group leader we spawned with
    // `process_group(0)`, so the call cannot touch unrelated memory or processes.
    unsafe {
        libc::killpg(pid, signal);
    }
}

fn terminate(child: &mut Child) {
    signal_group(child, libc::SIGTERM);
    let deadline = Instant::now() + PROCESS_TERMINATE;
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(PROCESS_POLL);
    }
    signal_group(child, libc::SIGKILL);
    let _ = child.wait();
}

/// Process `items` with at most `concurrency` running at once.
///
/// For each item `on_start(index)` runs on the calling thread right before `work`
/// starts on a worker thread; `on_done(index, result)` runs on the calling thread
/// when it finishes. No new item starts once `cancel` fired, but running ones are
/// awaited. Returns how many items were started.
pub fn run_bounded<I, R, W, S, D>(
    items: Vec<I>,
    concurrency: usize,
    cancel: &CancelToken,
    mut on_start: S,
    work: W,
    mut on_done: D,
) -> usize
where
    I: Send,
    R: Send,
    W: Fn(I) -> R + Sync,
    S: FnMut(usize),
    D: FnMut(usize, R),
{
    let concurrency = concurrency.max(1);
    let (sender, receiver) = mpsc::channel::<(usize, Option<R>)>();
    let mut pending = items.into_iter().enumerate();
    let mut in_flight = 0;
    let mut started = 0;
    std::thread::scope(|scope| {
        loop {
            while in_flight < concurrency && !cancel.is_cancelled() {
                let Some((index, item)) = pending.next() else {
                    break;
                };
                on_start(index);
                let sender = sender.clone();
                let work = &work;
                scope.spawn(move || {
                    // A panicking item must still be accounted for, or the
                    // loop below would wait for its result forever.
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(item))).ok();
                    // The receiver lives until every worker finished.
                    let _ = sender.send((index, result));
                });
                in_flight += 1;
                started += 1;
            }
            if in_flight == 0 {
                break;
            }
            // `sender` lives on in this scope, so receiving cannot fail.
            let (index, result) = receiver.recv().expect("sender is alive");
            in_flight -= 1;
            match result {
                Some(result) => on_done(index, result),
                None => log::error!("Work item {index} panicked; it was skipped"),
            }
        }
    });
    started
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    #[test]
    fn cancel_token_flags() {
        let token = CancelToken::new();
        assert!(!token.is_cancelled());
        token.clone().cancel();
        assert!(token.is_cancelled());
    }

    #[test]
    fn limiter_counts_clamps_and_serializes_keys() {
        let limiter = WorkLimiter::new(9);
        assert_eq!(limiter.limit(), 5);
        limiter.configure(0);
        assert_eq!(limiter.limit(), 1);
        limiter.configure(2);
        let token = CancelToken::new();
        let first = limiter.acquire(&token, Some("k")).unwrap();
        assert_eq!(limiter.active(), 1);
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert!(limiter.acquire(&cancelled, None).is_none());
        // Same key waits until the first slot is released.
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| limiter.acquire(&token, Some("k")).is_some());
            std::thread::sleep(Duration::from_millis(80));
            assert_eq!(limiter.active(), 1);
            drop(first);
            assert!(waiter.join().unwrap());
        });
        assert_eq!(limiter.active(), 0);
        assert_eq!(WorkLimiter::default().limit(), 5);
    }

    #[test]
    fn limiter_wait_is_cancellable() {
        let limiter = WorkLimiter::new(1);
        let token = CancelToken::new();
        let _held = limiter.acquire(&token, None).unwrap();
        let waiting = CancelToken::new();
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| limiter.acquire(&waiting, None).is_none());
            std::thread::sleep(Duration::from_millis(60));
            waiting.cancel();
            assert!(waiter.join().unwrap());
        });
    }

    #[test]
    fn system_runner_captures_output_and_status() {
        let runner = SystemCommandRunner;
        let output = runner
            .run(
                &command(&["sh", "-c", "echo out; echo err >&2; exit 3"]),
                &CancelToken::new(),
                Duration::from_secs(10),
            )
            .unwrap();
        assert_eq!(output.status, 3);
        assert_eq!(output.stdout, "out\n");
        assert_eq!(output.stderr, "err\n");
        assert!(matches!(
            runner.run(&[], &CancelToken::new(), Duration::from_secs(1)),
            Err(CommandError::Spawn(_))
        ));
        let error = runner
            .run(
                &command(&["/nonexistent/tool"]),
                &CancelToken::new(),
                Duration::from_secs(1),
            )
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Could not run /nonexistent/tool")
        );
    }

    #[test]
    fn system_runner_times_out_and_cancels() {
        let runner = SystemCommandRunner;
        let started = Instant::now();
        assert_eq!(
            runner.run(
                &command(&["sleep", "30"]),
                &CancelToken::new(),
                Duration::from_millis(200)
            ),
            Err(CommandError::TimedOut(0))
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        let token = CancelToken::new();
        let canceller = token.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            canceller.cancel();
        });
        assert_eq!(
            runner.run(&command(&["sleep", "30"]), &token, Duration::from_secs(30)),
            Err(CommandError::Cancelled)
        );
        // A process that ignores SIGTERM is killed after the grace period.
        let token = CancelToken::new();
        let canceller = token.clone();
        std::thread::spawn(move || {
            // Give the shell time to install its trap before the stop arrives.
            std::thread::sleep(Duration::from_millis(300));
            canceller.cancel();
        });
        let started = Instant::now();
        assert_eq!(
            runner.run(
                &command(&["sh", "-c", "trap '' TERM; sleep 30"]),
                &token,
                Duration::from_secs(30)
            ),
            Err(CommandError::Cancelled)
        );
        assert!(started.elapsed() >= PROCESS_TERMINATE);
        // The leader exits but a background grandchild keeps stdout open:
        // reading ends with the timeout instead of hanging.
        let started = Instant::now();
        let output = runner
            .run(
                &command(&["sh", "-c", "echo early; sleep 30 & exit 0"]),
                &CancelToken::new(),
                Duration::from_millis(500),
            )
            .unwrap();
        assert_eq!(output.status, 0);
        assert_eq!(output.stdout.trim(), "early");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn system_runner_waits_for_late_output_and_reports_signals() {
        let runner = SystemCommandRunner;
        let run = |script: &str, timeout_ms: u64| {
            runner
                .run(
                    &command(&["sh", "-c", script]),
                    &CancelToken::new(),
                    Duration::from_millis(timeout_ms),
                )
                .unwrap()
        };
        // A grandchild writing after the leader exited is still read in time.
        let late = run("echo early; (sleep 0.3; echo late) & exit 0", 10_000);
        assert_eq!(late.stdout, "early\nlate\n");
        // Only stdout stays open: reading still ends with the timeout.
        let started = Instant::now();
        let held = run("echo early; sleep 8 2>&- & exit 0", 500);
        assert_eq!(held.stdout, "early\n");
        assert!(started.elapsed() < Duration::from_secs(5));
        // A signal death has no exit code.
        assert_eq!(run("kill -9 $$", 10_000).status, -1);
    }

    #[test]
    fn run_bounded_survives_a_panicking_item() {
        let mut done = Vec::new();
        let started = run_bounded(
            vec![1, 2, 3],
            2,
            &CancelToken::new(),
            |_| {},
            |item: i32| {
                assert!(item != 2, "boom");
                item
            },
            |index, result| done.push((index, result)),
        );
        assert_eq!(started, 3);
        done.sort_unstable();
        assert_eq!(done, vec![(0, 1), (2, 3)]);
    }

    #[test]
    fn run_bounded_respects_concurrency_and_cancellation() {
        let running = std::sync::atomic::AtomicUsize::new(0);
        let peak = std::sync::atomic::AtomicUsize::new(0);
        let mut done = Vec::new();
        let mut starts = Vec::new();
        let started = run_bounded(
            (0..6).collect(),
            2,
            &CancelToken::new(),
            |index| starts.push(index),
            |item: i32| {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(20));
                running.fetch_sub(1, Ordering::SeqCst);
                item * 10
            },
            |index, result| done.push((index, result)),
        );
        assert_eq!(started, 6);
        assert_eq!(starts, vec![0, 1, 2, 3, 4, 5]);
        assert!(peak.load(Ordering::SeqCst) <= 2);
        done.sort_unstable();
        assert_eq!(done[5], (5, 50));

        let token = CancelToken::new();
        let started = run_bounded(
            (0..5).collect(),
            0,
            &token,
            |_| {},
            |item: i32| item,
            |_, _| token.cancel(),
        );
        assert_eq!(started, 1);
        let (none, token) = (Vec::<i32>::new(), CancelToken::new());
        assert_eq!(
            run_bounded(none, 3, &token, drop, std::convert::identity, ignore),
            0
        );
        ignore(0, 0);
    }

    fn ignore(_: usize, _: i32) {}

    #[test]
    fn a_failing_wait_is_reported_as_a_spawn_error() {
        let error = CommandError::from(std::io::Error::other("child vanished"));
        assert!(matches!(&error, CommandError::Spawn(message) if message == "child vanished"));
    }
}
