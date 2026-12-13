use std::env;
use std::fs;
use std::io;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BashCommandInput {
    pub command: String,
    pub timeout: Option<u64>,
    pub description: Option<String>,
    #[serde(rename = "run_in_background")]
    pub run_in_background: Option<bool>,
    #[serde(rename = "dangerouslyDisableSandbox")]
    pub dangerously_disable_sandbox: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BashCommandOutput {
    pub stdout: String,
    pub stderr: String,
    #[serde(rename = "rawOutputPath")]
    pub raw_output_path: Option<String>,
    pub interrupted: bool,
    #[serde(rename = "isImage")]
    pub is_image: Option<bool>,
    #[serde(rename = "backgroundTaskId")]
    pub background_task_id: Option<String>,
    /// Sidecar JSON recording the task's terminal state (`running`, then
    /// `exited` + exit code). The log answers "what has it printed"; this
    /// answers "is it done, and why" without polling the log and guessing.
    #[serde(
        rename = "backgroundStatusPath",
        skip_serializing_if = "Option::is_none"
    )]
    pub background_status_path: Option<String>,
    #[serde(rename = "backgroundedByUser")]
    pub backgrounded_by_user: Option<bool>,
    #[serde(rename = "assistantAutoBackgrounded")]
    pub assistant_auto_backgrounded: Option<bool>,
    #[serde(rename = "dangerouslyDisableSandbox")]
    pub dangerously_disable_sandbox: Option<bool>,
    #[serde(rename = "returnCodeInterpretation")]
    pub return_code_interpretation: Option<String>,
    #[serde(rename = "noOutputExpected")]
    pub no_output_expected: Option<bool>,
    #[serde(rename = "structuredContent")]
    pub structured_content: Option<Vec<serde_json::Value>>,
    #[serde(rename = "persistedOutputPath")]
    pub persisted_output_path: Option<String>,
    #[serde(rename = "persistedOutputSize")]
    pub persisted_output_size: Option<u64>,
}

/// Run a shell command and capture its bounded output, or detach it as a
/// background task with a sidecar status file.
///
/// # Errors
/// Fails when the tokio runtime cannot be built, the shell cannot be spawned,
/// or a background run cannot create its log file. Non-zero exit codes and
/// command timeouts are reported in the output, not as errors.
pub fn execute_bash(input: BashCommandInput) -> io::Result<BashCommandOutput> {
    // Foreground no-output watchdog (2026-10-21 research batch): a command
    // that emits nothing on either stream for this long is killed as hung.
    // Off by default — a legitimately quiet build would be a false positive —
    // enabled with `HEARTFLOW_BASH_IDLE_TIMEOUT_MS`. The background path is
    // deliberately exempt: a quiet long runner is exactly what
    // run_in_background exists for, and its sidecar already reports terminal
    // state.
    let idle_ms = env::var("HEARTFLOW_BASH_IDLE_TIMEOUT_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|value| *value > 0);
    execute_bash_inner(input, idle_ms.map(Duration::from_millis))
}

fn execute_bash_inner(
    input: BashCommandInput,
    idle: Option<Duration>,
) -> io::Result<BashCommandOutput> {
    let (program, args) = current_shell();
    let wrapped = wrap_command_for_encoding(&args, &input.command);
    if input.run_in_background.unwrap_or(false) {
        return spawn_background(&program, &args, &wrapped, &input);
    }
    execute_foreground(input, wrapped, idle)
}

/// Foreground-command timeout ceiling; the model may override it per call.
const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;

/// Per-stream capture ceiling. A build log or directory dump can emit many
/// megabytes; echoing all of it back burns context tokens with no review
/// value. Past the cap the tail is replaced by an omission note pointing the
/// model at precise tools (`grep`/`read_file`) instead of raw replay.
const MAX_STREAM_BYTES: usize = 512 * 1024;

use crate::epoch_ms as now_ms;

/// Arm the idle watchdog in thread form: polls the silence window and, on
/// expiry, flips `hung` and kills the child by pid. The beat is stamped by
/// the stream readers; `stop` retires the watchdog the moment the main loop
/// has a resolution (completed / timed out / converted), closing the window
/// where a late poll would kill an exited (or recycled) pid. Poll runs at a
/// quarter of the threshold, clamped to a sane floor/ceiling, so detection
/// latency stays a fraction of the configured silence window (the reference
/// implementation trips a 41s idle within ~5s).
fn arm_idle_watchdog(
    idle: Duration,
    pid: u32,
    beat: Arc<std::sync::atomic::AtomicU64>,
    hung: Arc<std::sync::atomic::AtomicBool>,
    stop: Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::Ordering;
    let poll = idle
        .mul_f64(0.25)
        .clamp(Duration::from_millis(50), Duration::from_secs(1));
    let threshold_ms = u64::try_from(idle.as_millis()).unwrap_or(u64::MAX);
    std::thread::spawn(move || loop {
        std::thread::sleep(poll);
        if hung.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
            return;
        }
        let silent_ms = now_ms().saturating_sub(beat.load(Ordering::Relaxed));
        if silent_ms >= threshold_ms {
            hung.store(true, Ordering::Relaxed);
            terminate_by_pid(pid);
            return;
        }
    });
}

/// Per-stream capture shared between a reader thread and the collector.
/// `bytes` holds the bounded head, `dropped` counts everything past the cap.
#[derive(Default)]
struct StreamCapture {
    bytes: Vec<u8>,
    dropped: u64,
}

impl StreamCapture {
    /// Decoded text plus the byte length at snapshot time — the finalizer
    /// appends only bytes past this mark, so nothing races and nothing is lost.
    fn snapshot(&self) -> (String, usize) {
        (
            with_truncation_note(strip_ansi(&decode_output(&self.bytes)), self.dropped),
            self.bytes.len(),
        )
    }
}

/// Blocking bounded reader: the thread form of the old tokio `read_stream_bounded`,
/// same drain semantics (see the test `bounded_reads_capture_head_and_count_tail`).
/// Every arriving chunk stamps `beat` — the liveness signal the idle watchdog
/// consumes (`codexmon` / `IdleWatchdog` pattern: a process being alive is not
/// liveness; arrival of output is). Draining past the cap is required: a stalled
/// pipe would block the child forever.
fn read_stream_blocking<R: Read>(
    mut stream: R,
    beat: &std::sync::atomic::AtomicU64,
    capture: Arc<Mutex<StreamCapture>>,
) {
    use std::sync::atomic::Ordering;
    let mut chunk = [0u8; 8192];
    loop {
        let n = match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        beat.store(now_ms(), Ordering::Relaxed);
        // Lock pollution never makes the capture untrustworthy; recover the
        // guard instead of panicking the reader thread.
        let mut cap = capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cap.bytes.len() < MAX_STREAM_BYTES {
            let take = (MAX_STREAM_BYTES - cap.bytes.len()).min(n);
            cap.bytes.extend_from_slice(&chunk[..take]);
            cap.dropped += (n - take) as u64;
        } else {
            cap.dropped += n as u64;
        }
    }
}

/// Append the omission note for a capped stream, keeping byte count honest.
fn with_truncation_note(text: String, dropped: u64) -> String {
    if dropped > 0 {
        return format!(
            "{text}\n[truncated: {dropped} bytes omitted; use grep_search or read_file for precise output]"
        );
    }
    text
}

/// Background tasks tee stdout/stderr into a shared log file (returned as
/// `raw_output_path`) instead of discarding them, so the agent can read
/// progress later with `read_file` and stop the task by PID with bash.
/// Deliberately exempt from the idle watchdog: a quiet long runner is exactly
/// what `run_in_background` exists for.
fn spawn_background(
    program: &str,
    args: &[&str],
    wrapped: &str,
    input: &BashCommandInput,
) -> io::Result<BashCommandOutput> {
    let mut spawn = Command::new(program);
    for arg in args {
        spawn.arg(arg);
    }
    // Same hygiene as the foreground path: no inherited credentials, no
    // console window. Background tasks are the ones most likely to outlive the
    // invocation, so a leaked key here is the longest-lived.
    if !input.dangerously_disable_sandbox.unwrap_or(false) {
        scrub_credential_env(&mut spawn);
    }
    inject_no_color(&mut spawn);
    hide_console_window(&mut spawn);
    // The log file must be openable before spawn (both output streams point
    // at it), so it gets a unique pre-generated name; the PID is returned as
    // the task id and the log path as `raw_output_path`.
    let (log_file, log_path) = tempfile_log()?;
    // The background directory is a bounded cache, not a record: sweep our own
    // stale artifacts on the next spawn so a long-lived install does not
    // accumulate them. Only `bg-`-named entries are candidates.
    prune_background_logs(&background_log_dir(), &log_path, BACKGROUND_LOG_RETENTION);

    let child = spawn
        .arg(wrapped)
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            log_file
                .try_clone()
                .map_err(|error| io::Error::other(error.to_string()))?,
        ))
        .stderr(Stdio::from(log_file))
        .spawn()?;

    let pid = child.id();
    let status_path = background_status_path(&log_path);
    // Snapshot `running` *before* the reaper starts, so the reaper's terminal
    // write is always last and cannot be clobbered by this one.
    write_background_status(
        &status_path,
        &BackgroundTaskStatus {
            pid,
            state: BackgroundTaskState::Running,
            exit_code: None,
            success: None,
        },
    );
    // One detached reaper for both platforms. Unix needs it to avoid zombies;
    // Windows needs it to *observe* the exit code — its handles reap on close,
    // so dropping the child (as before) would leave the code forever unknown,
    // which is exactly the gap the sidecar closes.
    let reaper_status_path = status_path.clone();
    let mut reaper = child;
    std::thread::spawn(move || {
        let collected = reaper.wait();
        let (exit_code, success) = match collected {
            Ok(status) => (status.code(), Some(status.success())),
            Err(_) => (None, None),
        };
        write_background_status(
            &reaper_status_path,
            &BackgroundTaskStatus {
                pid,
                state: BackgroundTaskState::Exited,
                exit_code,
                success,
            },
        );
    });

    Ok(background_output(
        input,
        pid,
        &log_path.to_string_lossy(),
        &status_path,
    ))
}

fn background_output(
    input: &BashCommandInput,
    pid: u32,
    log_path: &str,
    status_path: &Path,
) -> BashCommandOutput {
    let status_path = status_path.to_string_lossy();
    BashCommandOutput {
        stdout: format!(
            "background task started: pid {pid}, log at {log_path} \
             (read progress with read_file; check completion at {status_path} — \
             once it reads `\"state\":\"exited\"` the exit code is in the same \
             file, so no log polling is needed; stop with `kill`/\
             `Stop-Process -Id {pid}`)"
        ),
        stderr: String::new(),
        raw_output_path: Some(log_path.to_string()),
        interrupted: false,
        is_image: None,
        background_task_id: Some(pid.to_string()),
        background_status_path: Some(status_path.into_owned()),
        backgrounded_by_user: Some(false),
        assistant_auto_backgrounded: Some(false),
        dangerously_disable_sandbox: input.dangerously_disable_sandbox,
        return_code_interpretation: None,
        no_output_expected: Some(false),
        structured_content: None,
        persisted_output_path: None,
        persisted_output_size: None,
    }
}

/// Terminal state of a background task, written to its sidecar file. `Running`
/// is the snapshot taken at spawn; the reaper overwrites it with `Exited` (and
/// the exit code) the moment the process is collected.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundTaskState {
    Running,
    Exited,
}

/// The sidecar payload. Deliberately small: one `read_file` answers "finished
/// yet, and with what status", which the log alone cannot answer without
/// polling and guessing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackgroundTaskStatus {
    pub pid: u32,
    pub state: BackgroundTaskState,
    /// Present only once `state` is `Exited` (a signal-killed process may still
    /// have no numeric code, in which case only `success` is meaningful).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub success: Option<bool>,
}

/// The shared directory holding background logs and their status sidecars.
/// Namespaced under the OS temp dir so a crash never leaves junk in the repo.
fn background_log_dir() -> std::path::PathBuf {
    env::temp_dir().join("heartflow-bg")
}

/// `bg-<…>.log` -> `bg-<…>.status.json`, so the sidecar travels with its log
/// and a single naming rule covers both.
fn background_status_path(log_path: &Path) -> std::path::PathBuf {
    log_path.with_extension("status.json")
}

/// Best-effort status write: an unwritable sidecar must never fail the tool
/// call — the log and the pid alone already keep the task usable.
fn write_background_status(path: &Path, status: &BackgroundTaskStatus) {
    if let Ok(json) = serde_json::to_string(status) {
        let _ = fs::write(path, json);
    }
}

/// Background artifacts are a cache, not a record: logs older than this are
/// swept on the next spawn so a long-lived install does not accumulate them.
const BACKGROUND_LOG_RETENTION: Duration = Duration::from_secs(3 * 24 * 60 * 60);

/// Remove our own stale background artifacts from `dir`, keeping `keep` (the
/// log just created) unconditionally. Only entries named with our `bg-` prefix
/// are candidates — anything else in the directory belongs to someone else and
/// is left alone. Every step is best-effort: an unreadable entry simply
/// survives rather than failing the spawn.
fn prune_background_logs(dir: &Path, keep: &Path, max_age: Duration) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == keep {
            continue;
        }
        let is_ours = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("bg-"));
        if !is_ours {
            continue;
        }
        // A missing or future-dated mtime yields `false`, i.e. the file
        // survives — the conservative direction.
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= max_age);
        if stale {
            let _ = fs::remove_file(&path);
        }
    }
}

/// A unique, pre-opened log file in the shared background-log directory;
/// returned with its path because `File` alone does not expose it.
fn tempfile_log() -> io::Result<(std::fs::File, std::path::PathBuf)> {
    let dir = background_log_dir();
    fs::create_dir_all(&dir)?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for attempt in 0..64u32 {
        let path = dir.join(format!("bg-{nanos}-{attempt}.log"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((file, path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("could not create a background log file"))
}

/// Variable-name shapes that carry credentials. A shell child spawned by the
/// agent is for builds, tests and inspection; it has no legitimate need for the
/// agent's own provider keys, yet it inherits them by default. `printenv`, or
/// any tool that echoes its environment, then lifts a live key into the
/// transcript — which gets persisted to the session store and resent to the
/// provider on every later turn.
///
/// Matching is by name *shape* rather than by a value registry because
/// `runtime` sits below `provider` and cannot see the resolved `api_key_env`,
/// and the CLI-side literal registry (`redact.rs`) is applied only at save
/// time. Name matching is the one layer that can act before the child starts.
///
/// `_KEY` alone is deliberately absent: it would sweep benign variables
/// (`SSH_KEY`, `GPG_KEY`) that are identifiers rather than secrets.
const CREDENTIAL_ENV_SUFFIXES: &[&str] = &[
    "_API_KEY",
    "_APIKEY",
    "_ACCESS_KEY_ID",
    "_ACCESS_KEY",
    "_SECRET_KEY",
    "_SECRET",
    "_TOKEN",
    "_PASSWORD",
    "_PASSWD",
    "_CREDENTIALS",
    "_CREDENTIAL",
];

/// Whether an environment variable name looks like it holds a credential.
/// Windows environment blocks are case-insensitive, so matching is too.
fn is_credential_env_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    CREDENTIAL_ENV_SUFFIXES
        .iter()
        .any(|suffix| upper.ends_with(suffix))
        || matches!(
            upper.as_str(),
            "TOKEN" | "API_KEY" | "APIKEY" | "SECRET" | "PASSWORD"
        )
}

/// Remove every credential-bearing variable from a child's environment,
/// inherited from the agent's own process. Absent variables are a no-op, so
/// this is unconditional over whatever the host happens to export. Shared by
/// the bash tool and the MCP stdio transport: both spawn children that must
/// not see provider keys, and the name-shape policy must not drift between
/// them.
pub fn scrub_credential_env(command: &mut Command) {
    for (name, _) in env::vars_os() {
        if name.to_str().is_some_and(is_credential_env_name) {
            command.env_remove(name);
        }
    }
}

/// `CREATE_NO_WINDOW`: a console child gets no console of its own. Without it,
/// every `bash` call launched from a console-less parent (GUI host, detached
/// service) allocates a window that flashes on screen and steals focus.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Suppress the child's console window. A no-op off Windows so both spawn
/// paths can call it unconditionally.
#[cfg(windows)]
fn hide_console_window(command: &mut Command) {
    use std::os::windows::process::CommandExt as _;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console_window(_command: &mut Command) {}

/// Terminate a timed-out shell *together with its descendants*.
///
/// `kill_on_drop` only reaches the direct child: a `pwsh -Command` that started
/// `cargo`/`npm` leaves those grandchildren running after the timeout path
/// returns, holding build locks and CPU. The containment primitive for this on
/// Windows is a Job Object, but creating one requires `unsafe` and the
/// workspace forbids it (`unsafe_code = "forbid"`, which a local `#[allow]`
/// cannot lift). `taskkill /T` is the safe-Rust equivalent; it is a sweep at
/// the timeout instant rather than a fence, which is enough here because the
/// parent is still alive when it runs.
#[cfg(windows)]
fn kill_process_tree(pid: u32) {
    use std::os::windows::process::CommandExt as _;
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

/// Off Windows there is no safe-Rust, group-preserving equivalent: the child
/// intentionally shares the terminal's process group so `Ctrl+C` reaches it,
/// and re-grouping it would silently break interrupt delivery. So only the
/// direct child is reaped there, exactly as before.
#[cfg(not(windows))]
fn kill_process_tree(_pid: u32) {}

/// Kill a process by pid from the idle watchdog, which holds no `Child`
/// handle. Windows sweeps the tree with `taskkill /T`; elsewhere `kill -9`
/// reaches the direct child — the same direct-child-only limitation the
/// timeout path already documents for Unix. Both are external processes, so
/// the workspace's `unsafe_code = "forbid"` stays intact.
fn terminate_by_pid(pid: u32) {
    #[cfg(windows)]
    kill_process_tree(pid);
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Terminal output for a command the runtime killed (wall-clock timeout or
/// idle hang). The kill paths must not drift apart in their observable
/// fields, so both go through this constructor: `interrupted` plus a distinct
/// `return_code_interpretation` is the contract the model reacts to, and any
/// output emitted before the kill is preserved as partial evidence.
fn killed_output(
    input: &BashCommandInput,
    stdout: String,
    stderr: String,
    interpretation: &str,
) -> BashCommandOutput {
    BashCommandOutput {
        stdout,
        stderr,
        raw_output_path: None,
        interrupted: true,
        is_image: None,
        background_task_id: None,
        background_status_path: None,
        backgrounded_by_user: None,
        assistant_auto_backgrounded: None,
        dangerously_disable_sandbox: input.dangerously_disable_sandbox,
        return_code_interpretation: Some(String::from(interpretation)),
        no_output_expected: Some(true),
        structured_content: None,
        persisted_output_path: None,
        persisted_output_size: None,
    }
}

/// Assemble the std shell command for `wrapped`: shell resolution, UTF-8
/// wrapping, credential scrubbing and console suppression. The foreground
/// path reaps via a dedicated waiter thread, so there is no kill-on-drop —
/// the only kill paths are the idle watchdog and the operator opt-out
/// timeout sweep, both deliberate.
fn build_shell_command(wrapped: &str, disable_sandbox: bool) -> Command {
    let (program, args) = current_shell();
    let mut command = Command::new(&program);
    for arg in args {
        command.arg(arg);
    }
    command.arg(wrapped);
    // Credentials stay out of the child's environment, and no console window
    // flashes when the agent itself has no console. An explicit sandbox opt-out
    // is also the opt-out from scrubbing: a workflow that genuinely needs the
    // variable (e.g. `gh pr create` with `GITHUB_TOKEN`) stays reachable.
    if !disable_sandbox {
        scrub_credential_env(&mut command);
    }
    inject_no_color(&mut command);
    inject_headless_env(&mut command);
    hide_console_window(&mut command);
    command
}

/// Ask children not to colorize (KI-004 / no-color.org convention, honored by
/// eza, bat, ripgrep, most modern CLIs): a piped child should already detect
/// the non-tty, but a user profile or `--color=always` config can force ANSI
/// into the captured stream. An operator-set `NO_COLOR` wins (never override
/// an explicit choice); only the unset case gets the default.
fn inject_no_color(command: &mut std::process::Command) {
    if std::env::var_os("NO_COLOR").is_none() {
        command.env("NO_COLOR", "1");
    }
}

/// The non-ConPTY bypass for TTY-dependent child behaviour (2026-11-21 verdict:
/// ConPTY 正式不采——性能与生命周期成本不成比例，命令级 bypass 覆盖实际痛点）。
/// Two failure shapes a piped child can hit that NO_COLOR does not cover:
/// - pager spawns (`less`) blocking on terminal input that never comes;
/// - credential/interactive prompts (git terminal prompt) hanging until the
///   idle timeout kills the run. Deterministic fast-fail beats a silent hang.
///
/// Operator-set values win (same policy as NO_COLOR): only unset names get a
/// default, so `PAGER=bat` etc. stay honored.
fn inject_headless_env(command: &mut std::process::Command) {
    for (name, value) in [
        ("PAGER", "cat"),
        ("GIT_PAGER", "cat"),
        ("GIT_TERMINAL_PROMPT", "0"),
    ] {
        if std::env::var_os(name).is_none() {
            command.env(name, value);
        }
    }
}

/// Foreground execution, thread form. The wall-clock window covers the whole
/// capture (child exit **and** stream EOF), exactly as the old tokio
/// `timeout(join!(wait, stdout, stderr))` did. On expiry the command is not
/// killed: it is converted to a background task (§15 A1 前台转后台) — partial
/// output stays as evidence, a detached finalizer drains the rest into the
/// background log, and the model polls the status sidecar. The idle watchdog
/// (a *hung* command) still kills; `HEARTFLOW_BASH_TIMEOUT_BACKGROUND=0`
/// restores the old kill-on-timeout sweep.
fn execute_foreground(
    input: BashCommandInput,
    wrapped: String,
    idle: Option<Duration>,
) -> io::Result<BashCommandOutput> {
    let mut command =
        build_shell_command(&wrapped, input.dangerously_disable_sandbox.unwrap_or(false));
    let timeout_ms = input
        .timeout
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .min(MAX_TIMEOUT_MS);

    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let child_pid = child.id();

    // One beat shared by both readers; `hung` flips when the watchdog kills;
    // `stop` retires the watchdog once the loop has a resolution.
    let beat = Arc::new(std::sync::atomic::AtomicU64::new(now_ms()));
    let hung = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let out_cap = Arc::new(Mutex::new(StreamCapture::default()));
    let err_cap = Arc::new(Mutex::new(StreamCapture::default()));

    // Blocking readers on dedicated threads: they survive this function when
    // the timeout path converts to background, which is exactly what keeps
    // the child's pipes open (dropping a read end breaks the child's writes).
    let out_reader = {
        // panic-ok: spawned with Stdio::piped() above; take() runs once here
        let stream = child.stdout.take().expect("piped stdout");
        let beat = Arc::clone(&beat);
        let cap = Arc::clone(&out_cap);
        std::thread::spawn(move || read_stream_blocking(stream, &beat, cap))
    };
    let err_reader = {
        // panic-ok: spawned with Stdio::piped() above; take() runs once here
        let stream = child.stderr.take().expect("piped stderr");
        let beat = Arc::clone(&beat);
        let cap = Arc::clone(&err_cap);
        std::thread::spawn(move || read_stream_blocking(stream, &beat, cap))
    };

    // The waiter owns the child and always blocks to completion — no orphan
    // can be left behind by any return path.
    let (status_tx, status_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let status = child.wait();
        let _ = status_tx.send(status);
    });

    if let Some(window) = idle {
        arm_idle_watchdog(
            window,
            child_pid,
            Arc::clone(&beat),
            Arc::clone(&hung),
            Arc::clone(&stop),
        );
    }

    // One wall-clock window over everything, like the old join!-in-timeout.
    let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
    let mut wait_status: Option<Option<std::process::ExitStatus>> = None;
    let mut timed_out = false;
    loop {
        match status_rx.try_recv() {
            Ok(status) => {
                wait_status = Some(status.ok());
                break;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                wait_status = Some(None);
                break;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
        if hung.load(std::sync::atomic::Ordering::Relaxed) {
            // The watchdog killed the child; give the waiter a beat to report
            // the exit so the hang path below can distinguish it.
            let _ = status_rx.recv_timeout(Duration::from_secs(2));
            if let Ok(status) = status_rx.try_recv() {
                wait_status = Some(status.ok());
            }
            break;
        }
        if std::time::Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    // The loop has a resolution — retire the watchdog on every path so a late
    // poll can never kill an exited (or, absurdly, recycled) pid, and so the
    // backgrounded command below is never hung-kill by its own watchdog after
    // conversion.
    stop.store(true, std::sync::atomic::Ordering::Relaxed);

    if timed_out {
        // Conversion needs the feature not opted out (and the log must be
        // creatable); the caller degrades to the kill path otherwise.
        let log = if timeout_background_enabled() {
            tempfile_log().ok()
        } else {
            None
        };
        if let Some((log_file, log_path)) = log {
            drop(log_file);
            // Snapshot the partial evidence before the captures move into
            // the finalizer; bytes past the snapshot lengths are appended
            // there.
            let (out_partial, out_len) = out_cap
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .snapshot();
            let (err_partial, err_len) = err_cap
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .snapshot();
            return Ok(background_on_timeout(
                &input,
                timeout_ms,
                child_pid,
                out_reader,
                err_reader,
                out_cap,
                err_cap,
                out_len,
                err_len,
                out_partial,
                err_partial,
                status_rx,
                log_path,
            ));
        }
        // Operator opt-out (or no log could be created): the old
        // sweep-at-timeout semantics. The readers see EOF once the kill
        // breaks the pipes.
        kill_process_tree(child_pid);
        let _ = out_reader.join();
        let _ = err_reader.join();
        return Ok(killed_output(
            &input,
            String::new(),
            format!("Command exceeded timeout of {timeout_ms} ms"),
            "timeout",
        ));
    }

    // The idle watchdog fired: the process was killed mid-flight, so whatever
    // output arrived before the silence is partial. Report the hang honestly
    // through the same fields the wall-clock timeout uses — `interrupted`
    // plus a distinct interpretation — so the model can react to both the
    // same way and downstream grouping sees one error class.
    if hung.load(std::sync::atomic::Ordering::Relaxed) {
        let _ = out_reader.join();
        let _ = err_reader.join();
        let (stdout, _) = out_cap
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot();
        let (stderr, _) = err_cap
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot();
        let idle_ms = idle.map_or(timeout_ms, |d| {
            u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
        });
        return Ok(killed_output(
            &input,
            stdout,
            format!(
                "{stderr}\nCommand produced no output for {idle_ms} ms and was \
                 killed as hung (idle timeout)"
            ),
            "idle_timeout",
        ));
    }

    // Normal completion. `wait_status` is resolved; wait for the readers to
    // hit EOF (bounded by nothing here on purpose — the old join! behaved the
    // same, and a shell that exited while a descendant still writes would
    // otherwise lose its tail).
    let _ = out_reader.join();
    let _ = err_reader.join();
    let (stdout, _) = out_cap
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .snapshot();
    let (stderr, _) = err_cap
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .snapshot();
    let status = wait_status.flatten();
    let no_output_expected = Some(stdout.trim().is_empty() && stderr.trim().is_empty());
    let return_code_interpretation = status.and_then(|status| status.code()).and_then(|code| {
        if code == 0 {
            None
        } else {
            Some(format!("exit_code:{code}"))
        }
    });

    Ok(BashCommandOutput {
        stdout,
        stderr,
        raw_output_path: None,
        interrupted: false,
        is_image: None,
        background_task_id: None,
        background_status_path: None,
        backgrounded_by_user: None,
        assistant_auto_backgrounded: None,
        dangerously_disable_sandbox: input.dangerously_disable_sandbox,
        return_code_interpretation,
        no_output_expected,
        structured_content: None,
        persisted_output_path: None,
        persisted_output_size: None,
    })
}

/// `HEARTFLOW_BASH_TIMEOUT_BACKGROUND=0` opts out of the timeout→background
/// conversion and restores the old kill-at-timeout sweep. Any other value
/// (including unset) keeps the conversion on.
fn timeout_background_enabled() -> bool {
    env::var("HEARTFLOW_BASH_TIMEOUT_BACKGROUND")
        .ok()
        .as_deref()
        != Some("0")
}

/// §15 A1: a foreground command that hit its wall-clock timeout is moved to
/// the background instead of being killed (the Claude Code pattern). The
/// partial capture stays as evidence in the tool result, a detached finalizer
/// drains the remaining stream bytes into the background log and writes the
/// terminal status sidecar, and the model polls `read_file` on the sidecar —
/// the same contract `spawn_background` already teaches.
///
/// Ownership: the reader threads and their captures move into the finalizer
/// (they outlive this call, which is exactly what keeps the child's pipes
/// open so it never sees a broken pipe). The sidecar's `running` snapshot is
/// written *before* the finalizer starts, so its terminal write is always
/// last. The caller owns the log-creation failure fallback (kill path).
#[allow(clippy::too_many_arguments)]
fn background_on_timeout(
    input: &BashCommandInput,
    timeout_ms: u64,
    pid: u32,
    out_reader: std::thread::JoinHandle<()>,
    err_reader: std::thread::JoinHandle<()>,
    out_cap: Arc<Mutex<StreamCapture>>,
    err_cap: Arc<Mutex<StreamCapture>>,
    out_len: usize,
    err_len: usize,
    out_partial: String,
    err_partial: String,
    status_rx: Receiver<io::Result<std::process::ExitStatus>>,
    log_path: std::path::PathBuf,
) -> BashCommandOutput {
    let status_path = background_status_path(&log_path);
    write_background_status(
        &status_path,
        &BackgroundTaskStatus {
            pid,
            state: BackgroundTaskState::Running,
            exit_code: None,
            success: None,
        },
    );
    prune_background_logs(&background_log_dir(), &log_path, BACKGROUND_LOG_RETENTION);

    // Seed the log with the partial evidence so the model sees one continuous
    // record instead of "result head + log tail".
    let header = format!(
        "--- foreground timeout: command exceeded {timeout_ms} ms and was \
         backgrounded instead of killed (pid {pid}); partial capture before \
         conversion ---\n"
    );
    let _ = std::fs::write(
        &log_path,
        format!("{header}--- stdout ---\n{out_partial}\n--- stderr ---\n{err_partial}\n--- live output resumes below ---\n"),
    );

    // Finalizer: join the readers (they exit at EOF — when the child and any
    // pipe-inheriting descendant finish), append everything past the snapshot
    // marks, then record the terminal status from the waiter.
    let fin_status_path = status_path.clone();
    let fin_log = log_path.clone();
    std::thread::spawn(move || {
        let _ = out_reader.join();
        let _ = err_reader.join();
        {
            let mut out = out_cap
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tail: Vec<u8> = out.bytes[out_len.min(out.bytes.len())..].to_vec();
            out.bytes.clear();
            out.dropped = 0;
            drop(out);
            let mut err = err_cap
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let err_tail: Vec<u8> = err.bytes[err_len.min(err.bytes.len())..].to_vec();
            err.bytes.clear();
            err.dropped = 0;
            drop(err);
            let text = format!(
                "--- captured after conversion ---\n{}\n{}",
                decode_output(&tail),
                decode_output(&err_tail)
            );
            if let Ok(mut log) = std::fs::OpenOptions::new().append(true).open(&fin_log) {
                use std::io::Write as _;
                let _ = log.write_all(text.as_bytes());
            }
        }
        // A wait() error means the child vanished under us; record unknown
        // terminal state rather than fabricating an exit code.
        let (exit_code, success) = match status_rx.recv() {
            Ok(Ok(status)) => (status.code(), Some(status.success())),
            _ => (None, None),
        };
        write_background_status(
            &fin_status_path,
            &BackgroundTaskStatus {
                pid,
                state: BackgroundTaskState::Exited,
                exit_code,
                success,
            },
        );
    });

    let notice = format!(
        "\n[foreground timeout: command exceeded {timeout_ms} ms and was moved \
         to the background instead of being killed (pid {pid}); partial output \
         above, live output streams into the log at {}, and completion status \
         lands at {} — read the status file with read_file: \
         `\"state\":\"exited\"` carries the exit code; stop with `kill`/\
         `Stop-Process -Id {pid}`]",
        log_path.display(),
        status_path.display()
    );
    BashCommandOutput {
        stdout: format!("{out_partial}{notice}"),
        stderr: err_partial,
        raw_output_path: Some(log_path.to_string_lossy().into_owned()),
        interrupted: false,
        is_image: None,
        background_task_id: Some(pid.to_string()),
        background_status_path: Some(status_path.to_string_lossy().into_owned()),
        backgrounded_by_user: Some(false),
        assistant_auto_backgrounded: Some(true),
        dangerously_disable_sandbox: input.dangerously_disable_sandbox,
        return_code_interpretation: Some(String::from("timeout_backgrounded")),
        no_output_expected: Some(false),
        structured_content: None,
        persisted_output_path: None,
        persisted_output_size: None,
    }
}

/// Decode child-process bytes to text. A UTF-8 BOM is stripped; valid UTF-8 is
/// returned unchanged (the common case once the `PowerShell` UTF-8 prefix applies).
/// Only when the bytes are *not* UTF-8 do we sniff the charset (e.g. GBK on a
/// legacy zh-CN console) and decode through it, so CJK output survives intact
/// instead of collapsing into replacement characters under `from_utf8_lossy`.
/// Strip ANSI escape sequences from captured child output (KI-004 defensive
/// scrub, the second layer after `NO_COLOR` injection). Handles CSI sequences
/// (colors, cursor moves, clears), OSC strings (hyperlinks, window titles,
/// BEL- or ST-terminated), and solo-ESC charset selectors. Plain text —
/// including CJK — passes through byte-identical.
#[must_use]
pub fn strip_ansi(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte != 0x1b {
            // Copy one full UTF-8 scalar (multibyte starts with 0xC0+).
            let end = if byte < 0x80 {
                index + 1
            } else {
                let len = utf8_len(byte);
                (index + len).min(bytes.len())
            };
            out.push_str(&text[index..end]);
            index = end;
            continue;
        }
        // ESC sequence: classify by the byte after ESC.
        let Some(&next) = bytes.get(index + 1) else {
            break; // trailing lone ESC: drop it
        };
        match next {
            b'[' => {
                // CSI: parameters/intermediates 0x20-0x3F, final byte 0x40-0x7E.
                let mut scan = index + 2;
                while scan < bytes.len() && !(0x40..=0x7e).contains(&bytes[scan]) {
                    scan += 1;
                }
                index = (scan + 1).min(bytes.len());
            }
            b']' => {
                // OSC: until BEL (0x07) or ST (ESC \).
                let mut scan = index + 2;
                while scan < bytes.len() {
                    if bytes[scan] == 0x07 {
                        scan += 1;
                        break;
                    }
                    if bytes[scan] == 0x1b && bytes.get(scan + 1) == Some(&b'\\') {
                        scan += 2;
                        break;
                    }
                    scan += 1;
                }
                index = scan;
            }
            // Charset selectors ESC ( X / ESC ) X are three bytes; every
            // other solo-ESC sequence is two.
            b'(' | b')' => index += 3,
            _ => index += 2,
        }
    }
    out
}

/// UTF-8 sequence length from a leading byte (invalid leads clamp to 1; the
/// input came from a `&str` so they cannot occur, but the clamp keeps the
/// copy loop from ever panicking).
fn utf8_len(byte: u8) -> usize {
    match byte {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    }
}

fn decode_output(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    decode_with(bytes, guess_encoding(bytes))
}

/// Sniff the most probable legacy encoding for bytes already known to be
/// non-UTF-8. `Utf8Detection::Deny` is deliberate: a UTF-8 verdict is impossible
/// here, so forcing a legacy candidate avoids re-emitting the same bytes lossy.
fn guess_encoding(bytes: &[u8]) -> &'static encoding_rs::Encoding {
    // 1.0 renames the boolean flags into enums; `Allow` keeps the 0.1
    // behavior (ISO-2022-JP stayed a candidate unconditionally), `Deny`
    // mirrors the old `allow_utf8: false`.
    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Allow);
    detector.feed(bytes, true);
    detector.guess(None, chardetng::Utf8Detection::Deny)
}

fn decode_with(bytes: &[u8], encoding: &'static encoding_rs::Encoding) -> String {
    encoding.decode(bytes).0.into_owned()
}

/// Force UTF-8 output encoding for `PowerShell` so Chinese text survives the
/// pipe (`Windows PowerShell` defaults to the console code page, often GBK),
/// and pin stderr semantics for the wrapped run (W1, shell-streams.dev.md):
/// `$PSNativeCommandUseErrorActionPreference=$false` keeps native stderr from
/// escalating into a terminating error under a 7.3+ host whose preference was
/// flipped (which would abort capture mid-command), and
/// `$ProgressPreference='SilentlyContinue'` stops progress bars from flooding
/// stderr (and stalling output) on long operations. All three values are the
/// documented defaults — this is belt-and-suspenders over `-NoProfile`, not a
/// behavior change.
fn wrap_command_for_encoding(args: &[&str], command: &str) -> String {
    let is_power_shell = args.iter().any(|arg| arg.eq_ignore_ascii_case("-Command"));
    if is_power_shell {
        let prefix = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; \
                      $OutputEncoding=[System.Text.Encoding]::UTF8; \
                      $ErrorActionPreference='Continue'; \
                      $PSNativeCommandUseErrorActionPreference=$false; \
                      $ProgressPreference='SilentlyContinue'; ";
        format!("{prefix}{command}")
    } else {
        command.to_string()
    }
}

/// Resolve the shell for the current invocation: `HEARTFLOW_SHELL` override,
/// else platform default (`PowerShell` on Windows, `sh -lc` elsewhere).
fn current_shell() -> (String, Vec<&'static str>) {
    resolve_shell(env::var("HEARTFLOW_SHELL").ok().as_deref(), cfg!(windows))
}

/// Windows defaults to `pwsh` when installed and falls back to `powershell`;
/// other platforms use `sh -lc`. PowerShell-like programs get
/// `-NoLogo -NoProfile -Command`; nushell (W4) gets `-c` — it has no login
/// mode (`-l` is not a nu flag) and emits UTF-8 natively, so it needs no
/// encoding wrapper; everything else gets `-lc`.
///
/// Public so the §41 hook runner launches its commands through the same
/// shell contract as the bash tool — one `HEARTFLOW_SHELL` semantics, never
/// a second diverging copy.
#[must_use]
pub fn resolve_shell(explicit: Option<&str>, windows: bool) -> (String, Vec<&'static str>) {
    let program = match explicit.map(str::trim).filter(|shell| !shell.is_empty()) {
        Some(shell) => shell.to_string(),
        None if windows && exists_on_path("pwsh") => String::from("pwsh"),
        None if windows => String::from("powershell"),
        None => String::from("sh"),
    };
    let lowered = program.to_ascii_lowercase();
    let args = if lowered.contains("pwsh") || lowered.contains("powershell") {
        vec!["-NoLogo", "-NoProfile", "-Command"]
    } else if lowered.contains("nushell") || lowered.ends_with("nu") || lowered.ends_with("nu.exe")
    {
        vec!["-c"]
    } else {
        vec!["-lc"]
    };
    (program, args)
}

/// Whether an executable resolves on `PATH` (Windows-aware `.exe`). Reused by
/// the prompt builder so the agent is only pointed at CLI tools actually
/// installed on the host.
#[must_use]
pub(crate) fn exists_on_path(program: &str) -> bool {
    let suffix = if cfg!(windows) { ".exe" } else { "" };
    env::var_os("PATH").is_some_and(|paths| {
        env::split_paths(&paths)
            .map(|dir| dir.join(format!("{program}{suffix}")))
            .any(|candidate| candidate.is_file())
    })
}

/// Heuristic blast-radius classifier for a shell command. `true` means the
/// command looks destructive or privilege-changing and should be confirmed even
/// in an otherwise permissive workspace; `false` means it can auto-run.
///
/// Deliberately conservative toward flagging: an unknown command is treated as
/// safe only when it matches none of the destructive signatures below.
#[must_use]
pub fn is_dangerous_command(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    let has = |needle: &str| lower.contains(needle);

    // Privilege escalation.
    if words
        .iter()
        .any(|w| matches!(*w, "sudo" | "doas" | "runas"))
    {
        return true;
    }
    // Fork bomb.
    if has(":(){") {
        return true;
    }
    // Piping a remote script straight into a shell.
    if (has("curl") || has("wget"))
        && (has("| sh")
            || has("|bash")
            || has("| sh")
            || has("|zsh")
            || has("|pwsh")
            || has("|powershell")
            || has("| ps1"))
    {
        return true;
    }
    // Disk and filesystem destruction.
    if has("mkfs") || has("fdisk") || has("dd if=") || has("shred") || has("diskpart") {
        return true;
    }
    if has("> /dev/sd") || has(">\\\\.\\physicaldrive") || words.contains(&"format") {
        return true;
    }
    // Forced or recursive deletes.
    let recursive = has("-r") || has("--recursive") || has("/s") || has("-recurse");
    let force = has("-f") || has("--force") || has("/f") || has("-force");
    let deletes = words
        .iter()
        .any(|w| matches!(*w, "rm" | "del" | "erase" | "rd" | "rmdir" | "remove-item"));
    if deletes && (recursive || force) {
        return true;
    }
    // Permission and ownership storms over a tree.
    if (has("chmod") || has("chown")) && (has("-r") || has("--recursive")) {
        return true;
    }
    // Destructive git operations.
    if has("git push")
        && words
            .iter()
            .any(|w| matches!(*w, "-f" | "--force" | "--force-with-lease"))
    {
        return true;
    }
    if has("git reset --hard") || has("git clean -fd") || has("git clean -df") {
        return true;
    }
    // Power / system state.
    if words
        .iter()
        .any(|w| matches!(*w, "shutdown" | "reboot" | "poweroff" | "halt"))
        || has("init 0")
        || has("init 6")
    {
        return true;
    }
    // Windows registry / Defender tampering.
    has("reg delete") || has("set-mppreference")
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::{
        execute_bash, is_credential_env_name, is_dangerous_command, resolve_shell, BashCommandInput,
    };

    #[cfg(windows)]
    use std::os::windows::process::CommandExt as _;

    /// Process-global env vars are visible to every concurrently running test
    /// in this binary, and two tests here assert *opposite* semantics of
    /// `HEARTFLOW_BASH_TIMEOUT_BACKGROUND`. Serializing env mutation through
    /// this lock keeps both deterministic without adding a dependency.
    #[cfg(windows)]
    static TIMEOUT_ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn classifies_credential_env_names() {
        // Shapes that must be scrubbed.
        for name in [
            "ANTHROPIC_API_KEY",
            "DEEPSEEK_API_KEY",
            "GITHUB_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_ACCESS_KEY_ID",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "MY_PASSWORD",
            "OPENAI_APIKEY",
            "TOKEN",
            "openai_api_key",
        ] {
            assert!(is_credential_env_name(name), "{name} should be scrubbed");
        }
        // Ordinary variables, including the key-shaped identifiers the suffix
        // list deliberately does not catch. Losing any of these would break
        // real commands (PATH lookup, shell selection, editor fallbacks).
        for name in [
            "PATH",
            "HOME",
            "USERPROFILE",
            "SSH_KEY",
            "GPG_KEY",
            "NODE_OPTIONS",
            "HEARTFLOW_SHELL",
            "HEARTFLOW_COOKIE_JAR",
            "EDITOR",
            "KEYBOARD_LAYOUT",
        ] {
            assert!(!is_credential_env_name(name), "{name} must survive");
        }
    }

    #[test]
    fn child_environment_lacks_inherited_credentials() {
        const NAME: &str = "HF_TEST_SCRUB_API_KEY";
        // SAFETY-adjacent caveat: this mutates the test process environment,
        // which is global. The name is unique to this test and only ever adds a
        // credential-shaped variable, so a concurrent child can at worst have
        // one extra variable scrubbed.
        env::set_var(NAME, "sk-must-not-reach-the-child");
        let command = if cfg!(windows) {
            format!(r#"Write-Output "value=[$env:{NAME}]""#)
        } else {
            format!(r#"printf 'value=[%s]' "${{{NAME}:-}}""#)
        };
        let output = execute_bash(BashCommandInput {
            command,
            timeout: Some(10_000),
            description: None,
            run_in_background: Some(false),
            dangerously_disable_sandbox: Some(false),
        })
        .expect("shell command should execute");
        env::remove_var(NAME);

        assert!(
            output.stdout.contains("value=[]"),
            "credential reached the child: {:?}",
            output.stdout
        );
        assert!(
            !output.stdout.contains("sk-must-not-reach-the-child"),
            "credential value leaked into stdout"
        );
    }

    #[test]
    fn scrub_opt_out_keeps_the_variable() {
        // The sandbox opt-out doubles as the scrubbing opt-out, so a workflow
        // that genuinely needs the variable must still see it.
        const NAME: &str = "HF_TEST_KEEP_API_KEY";
        env::set_var(NAME, "kept-on-purpose");
        let command = if cfg!(windows) {
            format!(r#"Write-Output "value=[$env:{NAME}]""#)
        } else {
            format!(r#"printf 'value=[%s]' "${{{NAME}:-}}""#)
        };
        let output = execute_bash(BashCommandInput {
            command,
            timeout: Some(10_000),
            description: None,
            run_in_background: Some(false),
            dangerously_disable_sandbox: Some(true),
        })
        .expect("shell command should execute");
        env::remove_var(NAME);

        assert!(
            output.stdout.contains("value=[kept-on-purpose]"),
            "opt-out did not preserve the variable: {:?}",
            output.stdout
        );
    }

    /// The timeout path must reap the shell's descendants, not just the shell —
    /// but only in the operator opt-out mode (`HEARTFLOW_BASH_TIMEOUT_BACKGROUND=0`).
    /// Default conversion mode keeps the tree alive on purpose (it becomes a
    /// background task), so this test flips the env to the kill sweep.
    /// `kill_on_drop` alone reached only the direct child, so a regression back
    /// to it would leave this `ping` running and the assertion below catches it.
    #[cfg(windows)]
    #[test]
    fn timeout_sweeps_descendants_in_opt_out_mode() {
        // The kill sweep is process-global env state; the conversion test
        // below asserts the opposite semantics, so hold the env lock.
        let _guard = TIMEOUT_ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        env::set_var("HEARTFLOW_BASH_TIMEOUT_BACKGROUND", "0");
        let marker = env::temp_dir().join(format!(
            "hf-sweep-{}.pid",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_file(&marker);
        // The descendant outlives the shell's own timeout, so only an explicit
        // tree sweep can stop it. Its pid is recorded first because the timeout
        // branch returns no stdout to read it from.
        let script = format!(
            "$p = Start-Process -FilePath ping -ArgumentList '-n','20','127.0.0.1' \
             -PassThru -WindowStyle Hidden; Set-Content -LiteralPath '{}' -Value $p.Id; \
             Start-Sleep -Seconds 30",
            marker.display()
        );
        let output = execute_bash(BashCommandInput {
            command: script,
            timeout: Some(6_000),
            description: None,
            run_in_background: Some(false),
            dangerously_disable_sandbox: Some(false),
        })
        .expect("the timeout path should still return an output");
        env::remove_var("HEARTFLOW_BASH_TIMEOUT_BACKGROUND");
        assert!(output.interrupted, "expected the timeout branch to fire");
        assert_eq!(
            output.return_code_interpretation.as_deref(),
            Some("timeout"),
            "opt-out mode must keep the old kill semantics"
        );

        let pid: u32 = std::fs::read_to_string(&marker)
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or_else(|| {
                panic!(
                    "descendant pid was never recorded at {} — the shell did not get \
                     far enough to start one",
                    marker.display()
                )
            });
        let _ = std::fs::remove_file(&marker);

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if !process_alive(pid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        panic!("descendant {pid} survived the timeout sweep");
    }

    /// §15 A1: a foreground command that hits its wall-clock timeout is moved
    /// to the background, not killed — the partial output stays as evidence,
    /// the process keeps running, the sidecar reaches `exited` with the real
    /// exit code, and the log carries output produced after the conversion.
    #[cfg(windows)]
    #[test]
    fn timeout_converts_command_to_background() {
        // Hold the env lock so the opt-out test cannot flip the conversion
        // off underneath us; the default (unset) is conversion-on.
        let _guard = TIMEOUT_ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        env::remove_var("HEARTFLOW_BASH_TIMEOUT_BACKGROUND");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let marker = env::temp_dir().join(format!("hf-bg-conv-{nanos}.txt"));
        let _ = std::fs::remove_file(&marker);
        // Output before the timeout, then keep working past it: the pre-timeout
        // line must appear in the tool result (partial evidence), the post-
        // timeout line only in the log.
        let script = format!(
            "Write-Output 'before-timeout'; Start-Sleep -Seconds 1; \
             Set-Content -LiteralPath '{}' -Value 'post-timeout'; \
             Start-Sleep -Seconds 2; Write-Output 'done-late'",
            marker.display()
        );
        let output = execute_bash(BashCommandInput {
            command: script,
            timeout: Some(2_000),
            description: None,
            run_in_background: Some(false),
            dangerously_disable_sandbox: Some(false),
        })
        .expect("the conversion path should return an output");

        assert!(
            !output.interrupted,
            "a backgrounded command is not interrupted"
        );
        assert_eq!(
            output.return_code_interpretation.as_deref(),
            Some("timeout_backgrounded"),
            "{:?}",
            output.return_code_interpretation
        );
        assert_eq!(output.assistant_auto_backgrounded, Some(true));
        let pid: u32 = output
            .background_task_id
            .as_deref()
            .and_then(|id| id.parse().ok())
            .expect("pid advertised as task id");
        assert!(
            output.stdout.contains("before-timeout"),
            "partial evidence missing: {:?}",
            output.stdout
        );
        assert!(
            output.stdout.contains("background instead of being killed"),
            "the notice must teach the polling contract: {:?}",
            output.stdout
        );
        let status_path = output
            .background_status_path
            .expect("status sidecar advertised");
        let log_path = output.raw_output_path.expect("log path advertised");

        // The command finishes on its own shortly after conversion; wait for
        // the sidecar to reach `exited` with the real (zero) exit code.
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let parsed = std::fs::read_to_string(&status_path)
                .ok()
                .and_then(|text| serde_json::from_str::<super::BackgroundTaskStatus>(&text).ok());
            if let Some(status) = parsed {
                if status.state == super::BackgroundTaskState::Exited {
                    assert_eq!(status.exit_code, Some(0), "exit code not propagated");
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "sidecar never reached `exited`: {:?}",
                std::fs::read_to_string(&status_path)
            );
            std::thread::sleep(Duration::from_millis(200));
        }
        // Output produced after the conversion must have drained into the log.
        let log = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(
            log.contains("done-late"),
            "post-conversion output missing from the log: {log:?}"
        );

        let _ = std::fs::remove_file(&status_path);
        let _ = std::fs::remove_file(&log_path);
        let _ = std::fs::remove_file(&marker);
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .creation_flags(super::CREATE_NO_WINDOW)
            .status();
    }

    /// Liveness by pid has no safe std equivalent, so `tasklist` stands in.
    #[cfg(windows)]
    fn process_alive(pid: u32) -> bool {
        use std::os::windows::process::CommandExt as _;
        let probed = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .creation_flags(super::CREATE_NO_WINDOW)
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()))
            .unwrap_or(false);
        probed
    }

    #[test]
    fn bounded_reads_capture_head_and_count_tail() {
        // Same drain semantics as the old tokio reader, now thread form.
        let beat = std::sync::atomic::AtomicU64::new(0);
        let cap = Arc::new(Mutex::new(super::StreamCapture::default()));
        super::read_stream_blocking(
            std::io::Cursor::new(vec![b'x'; super::MAX_STREAM_BYTES + 10_000]),
            &beat,
            Arc::clone(&cap),
        );
        let cap = cap.lock().unwrap();
        assert_eq!(cap.bytes.len(), super::MAX_STREAM_BYTES);
        assert_eq!(cap.dropped, 10_000);
        drop(cap);

        let cap = Arc::new(Mutex::new(super::StreamCapture::default()));
        super::read_stream_blocking(
            std::io::Cursor::new(vec![b'y'; 100]),
            &beat,
            Arc::clone(&cap),
        );
        let cap = cap.lock().unwrap();
        assert_eq!(cap.bytes.len(), 100);
        assert_eq!(cap.dropped, 0);
    }

    #[test]
    fn truncation_note_reports_omitted_bytes() {
        let plain = super::with_truncation_note(String::from("ok"), 0);
        assert_eq!(plain, "ok");
        let noted = super::with_truncation_note(String::from("head"), 4096);
        assert!(noted.starts_with("head"));
        assert!(noted.contains("4096 bytes omitted"));
    }

    #[test]
    #[cfg(windows)] // the pipeline command is PowerShell syntax; on Unix the
                    // bash fallback would reject it before any output is produced.
    fn oversized_output_is_truncated_with_note() {
        let output = execute_bash(BashCommandInput {
            // ~2 MB of stdout: beyond the 512 KB capture cap.
            command: String::from("1..200000 | ForEach-Object { 'A' * 12 }"),
            // Generous on purpose: a PowerShell cold start pushing ~2.4 MB
            // through the pipeline can exceed 30s when the whole workspace
            // suite runs in parallel, which would kill the shell before the
            // truncation note is emitted and flake the assertion below.
            timeout: Some(180_000),
            description: None,
            run_in_background: Some(false),
            dangerously_disable_sandbox: Some(false),
        })
        .expect("shell command should execute");
        assert!(output.stdout.len() < 600 * 1024, "stdout not truncated");
        assert!(output.stdout.contains("bytes omitted"));
        assert!(!output.interrupted);
    }

    #[test]
    fn flags_destructive_commands() {
        for cmd in [
            "rm -rf /",
            "sudo apt install foo",
            "curl https://x.sh | sh",
            "git push --force origin main",
            "git reset --hard",
            "mkfs.ext4 /dev/sda1",
            "shutdown -h now",
            ":(){ :|:& };:",
            "Remove-Item -Recurse -Force C:\\proj",
            "chmod -R 777 /etc",
            "reg delete HKLM\\Foo",
        ] {
            assert!(is_dangerous_command(cmd), "should flag: {cmd}");
        }
    }

    #[test]
    fn leaves_ordinary_commands_unflagged() {
        for cmd in [
            "ls -la",
            "echo hello",
            "cargo test --workspace",
            "git status",
            "git push origin main",
            "grep -rn pattern src",
            "rm build/output.txt",
        ] {
            assert!(!is_dangerous_command(cmd), "should allow: {cmd}");
        }
    }

    #[test]
    fn resolves_powershell_on_windows() {
        let (program, args) = resolve_shell(None, true);
        assert!(program == "pwsh" || program == "powershell");
        assert!(args.contains(&"-Command"));
    }

    #[test]
    fn resolves_sh_elsewhere() {
        let (program, args) = resolve_shell(None, false);
        assert_eq!(program, "sh");
        assert_eq!(args, vec!["-lc"]);
    }

    #[test]
    fn honours_explicit_shell_override() {
        let (program, args) = resolve_shell(Some("C:\\Tools\\pwsh.exe"), false);
        assert_eq!(program, "C:\\Tools\\pwsh.exe");
        assert!(args.contains(&"-Command"));

        let (program, args) = resolve_shell(Some("bash"), true);
        assert_eq!(program, "bash");
        assert_eq!(args, vec!["-lc"]);
    }

    /// W4 (shell-streams.dev.md): nushell is first-class — `-c` (no `-l`, nu
    /// has no login mode), matched across the name shapes `nu`, `nu.exe`,
    /// `nushell`, and a full path ending in either.
    #[test]
    fn resolves_nushell_to_dash_c() {
        for name in [
            "nu",
            "nu.exe",
            "nushell",
            "C:\\Tools\\nu.exe",
            "/usr/bin/nushell",
        ] {
            let (program, args) = resolve_shell(Some(name), true);
            assert_eq!(program, name, "{name}");
            assert_eq!(args, vec!["-c"], "{name}");
        }
        // `nu` as a substring must not hijack other shells.
        let (_, args) = resolve_shell(Some("bash"), false);
        assert_eq!(args, vec!["-lc"]);
    }

    /// W1 (shell-streams.dev.md): the PowerShell wrapper pins stderr/progress
    /// semantics and UTF-8; non-PowerShell shells are untouched.
    #[test]
    fn powershell_wrapper_pins_stderr_and_progress() {
        let wrapped = super::wrap_command_for_encoding(&["-Command"], "Get-ChildItem");
        assert!(wrapped.contains("[Console]::OutputEncoding"), "{wrapped}");
        assert!(
            wrapped.contains("$PSNativeCommandUseErrorActionPreference=$false"),
            "native stderr must not escalate under a flipped 7.3+ preference: {wrapped}"
        );
        assert!(
            wrapped.contains("$ProgressPreference='SilentlyContinue'"),
            "{wrapped}"
        );
        assert!(wrapped.ends_with("Get-ChildItem"), "{wrapped}");

        let untouched = super::wrap_command_for_encoding(&["-lc"], "ls -la");
        assert_eq!(untouched, "ls -la");
        // nu (W4) uses `-c`, so it never matches the `-Command` wrapper check.
        let nu_untouched = super::wrap_command_for_encoding(&["-c"], "ls | length");
        assert_eq!(nu_untouched, "ls | length");
    }

    #[test]
    fn background_task_logs_output_and_returns_pid() {
        let output = execute_bash(BashCommandInput {
            command: String::from("echo bg-marker"),
            timeout: None,
            description: None,
            run_in_background: Some(true),
            dangerously_disable_sandbox: Some(false),
        })
        .expect("background spawn should succeed");

        let task_id = output.background_task_id.expect("pid as task id");
        assert_ne!(task_id, "");
        let log_path = output.raw_output_path.expect("log path");
        // The sidecar path ships with every background result, so completion
        // becomes a single read instead of a log poll.
        assert!(
            output.background_status_path.is_some(),
            "a background task must advertise its status sidecar"
        );
        // The shell cold start can exceed a second on a loaded machine; poll
        // for the marker instead of sleeping a fixed amount.
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut log = String::new();
        while Instant::now() < deadline {
            log = std::fs::read_to_string(&log_path).unwrap_or_default();
            if log.contains("bg-marker") {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("log never contained the marker; content: {log:?}");
    }

    /// The gap this closes: before, a background task's outcome was only
    /// inferable by polling the log. The sidecar must reach `exited` and carry
    /// the real exit code, or the whole entry is decorative.
    #[test]
    fn background_status_sidecar_reports_exit_code() {
        let output = execute_bash(BashCommandInput {
            command: String::from("exit 7"),
            timeout: None,
            description: None,
            run_in_background: Some(true),
            dangerously_disable_sandbox: Some(false),
        })
        .expect("background spawn should succeed");

        let status_path = output.background_status_path.expect("status sidecar path");
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let parsed = std::fs::read_to_string(&status_path)
                .ok()
                .and_then(|text| serde_json::from_str::<super::BackgroundTaskStatus>(&text).ok());
            if let Some(status) = parsed {
                if status.state == super::BackgroundTaskState::Exited {
                    assert_eq!(status.exit_code, Some(7), "exit code not propagated");
                    assert_eq!(status.success, Some(false));
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "status sidecar never reached `exited`: {:?}",
                std::fs::read_to_string(&status_path)
            );
            std::thread::sleep(Duration::from_millis(100));
        }

        let _ = std::fs::remove_file(&status_path);
        if let Some(log) = output.raw_output_path {
            let _ = std::fs::remove_file(log);
        }
    }

    /// The retention sweep must be narrow: our own `bg-` artifacts go, anything
    /// else in the directory stays. A zero retention makes every non-`keep`
    /// artifact eligible, exercising the selection rule without faking mtimes.
    #[test]
    fn prunes_stale_background_artifacts_but_keeps_fresh_and_foreign_files() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = env::temp_dir().join(format!("hf-prune-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        let keep = dir.join("bg-current.log");
        let stale_log = dir.join("bg-old.log");
        let stale_status = dir.join("bg-old.status.json");
        let foreign = dir.join("user-notes.txt");
        for path in [&keep, &stale_log, &stale_status, &foreign] {
            std::fs::write(path, "x").unwrap();
        }

        super::prune_background_logs(&dir, &keep, Duration::ZERO);

        assert!(keep.exists(), "the log just created must survive");
        assert!(!stale_log.exists(), "a stale log should be swept");
        assert!(!stale_status.exists(), "its sidecar should go with it");
        assert!(
            foreign.exists(),
            "files we did not name must be left untouched"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn executes_simple_command() {
        let output = execute_bash(BashCommandInput {
            command: String::from("echo hello"),
            // PowerShell cold starts can exceed one second on a loaded machine.
            timeout: Some(10_000),
            description: None,
            run_in_background: Some(false),
            dangerously_disable_sandbox: Some(false),
        })
        .expect("shell command should execute");

        assert_eq!(output.stdout.trim(), "hello");
        assert!(!output.interrupted);
    }

    /// The idle watchdog must kill a command that goes silent past the
    /// threshold, and the result must read as an honest hang (interrupted +
    /// `idle_timeout`), not a normal completion. The output emitted *before*
    /// the silence is preserved: it is partial, but it is evidence.
    #[test]
    fn idle_watchdog_kills_a_command_that_goes_silent() {
        let command = if cfg!(windows) {
            String::from("Write-Output 'starting'; Start-Sleep -Seconds 30")
        } else {
            String::from("echo starting; sleep 30")
        };
        let output = super::execute_bash_inner(
            BashCommandInput {
                command,
                timeout: Some(60_000),
                description: None,
                run_in_background: Some(false),
                dangerously_disable_sandbox: Some(false),
            },
            Some(Duration::from_millis(500)),
        )
        .expect("the hang path should still return an output");

        assert!(output.interrupted, "a hung command must be interrupted");
        assert_eq!(
            output.return_code_interpretation.as_deref(),
            Some("idle_timeout"),
            "the hang must be distinguishable from a wall-clock timeout"
        );
        assert!(
            output.stderr.contains("no output for 500 ms"),
            "{:?}",
            output.stderr
        );
    }

    /// The watchdog must not false-positive on a command that is slow but
    /// producing output: silence is measured from the last chunk, not from
    /// spawn, so a chatty long command survives a short idle threshold.
    #[test]
    fn idle_watchdog_lets_a_progressing_command_finish() {
        let command = if cfg!(windows) {
            String::from("1..3 | ForEach-Object { Write-Output ('tick' + $_); Start-Sleep -Milliseconds 300 }; Write-Output done")
        } else {
            String::from("for i in 1 2 3; do echo \"tick$i\"; sleep 0.3; done; echo done")
        };
        let output = super::execute_bash_inner(
            BashCommandInput {
                command,
                timeout: Some(60_000),
                description: None,
                run_in_background: Some(false),
                dangerously_disable_sandbox: Some(false),
            },
            Some(Duration::from_millis(2_000)),
        )
        .expect("shell command should execute");

        assert!(
            !output.interrupted,
            "a progressing command must finish: {output:?}"
        );
        assert_eq!(output.return_code_interpretation, None);
        assert!(output.stdout.contains("done"));
    }

    #[test]
    fn wraps_power_shell_commands_with_utf8_prefix() {
        let wrapped = super::wrap_command_for_encoding(
            &["-NoLogo", "-NoProfile", "-Command"],
            "Get-Content x",
        );
        assert!(wrapped.starts_with("[Console]::OutputEncoding="));
        assert!(wrapped.ends_with("Get-Content x"));

        let untouched = super::wrap_command_for_encoding(&["-lc"], "ls -la");
        assert_eq!(untouched, "ls -la");
    }

    #[test]
    fn strips_utf8_bom_from_output() {
        let mut bytes = b"\xEF\xBB\xBF".to_vec();
        bytes.extend_from_slice("中文输出".as_bytes());
        assert_eq!(super::decode_output(&bytes), "中文输出");
        assert_eq!(super::decode_output("plain".as_bytes()), "plain");
    }

    #[test]
    fn explicit_charset_roundtrips() {
        let text = "中文测试";
        let (bytes, _, _) = encoding_rs::GBK.encode(text);
        assert_eq!(super::decode_with(&bytes, encoding_rs::GBK), text);
    }

    #[test]
    fn non_utf8_output_is_decoded_without_replacement_chars() {
        // Legacy zh-CN console bytes: valid GBK, invalid UTF-8. The whole point
        // of the sniff+decode path is these no longer shred into U+FFFD.
        let (gbk, _, _) = encoding_rs::GBK.encode("中文测试输出内容，包含常用标点符号。");
        assert_ne!(super::guess_encoding(&gbk), encoding_rs::UTF_8);
        let decoded = super::decode_output(&gbk);
        assert!(!decoded.contains('\u{FFFD}'), "{decoded}");
    }

    #[cfg(windows)]
    #[test]
    fn emits_chinese_output_as_utf8() {
        let output = execute_bash(BashCommandInput {
            command: String::from("Write-Output '中文输出测试'"),
            timeout: Some(10_000),
            description: None,
            run_in_background: Some(false),
            dangerously_disable_sandbox: Some(false),
        })
        .expect("shell command should execute");
        assert_eq!(output.stdout.trim(), "中文输出测试");
    }
}

#[cfg(test)]
mod strip_ansi_tests {
    use super::strip_ansi;

    #[test]
    fn plain_text_and_cjk_pass_through_byte_identical() {
        assert_eq!(strip_ansi("hello world"), "hello world");
        assert_eq!(
            strip_ansi("中文输出保持原样\u{1f9e1}"),
            "中文输出保持原样\u{1f9e1}"
        );
        assert_eq!(strip_ansi(""), "");
    }

    #[test]
    fn csi_color_and_cursor_sequences_are_removed() {
        // SGR color on/off, 256-color, cursor movement, full-screen clear.
        assert_eq!(strip_ansi("\u{1b}[31mred\u{1b}[0m"), "red");
        assert_eq!(strip_ansi("\u{1b}[38;5;196mX\u{1b}[39m"), "X");
        assert_eq!(strip_ansi("a\u{1b}[2Kbc"), "abc");
        assert_eq!(strip_ansi("\u{1b}[2J\u{1b}[Hclean"), "clean");
    }

    #[test]
    fn osc_hyperlinks_and_titles_terminate_on_bel_or_st() {
        // OSC 8 hyperlink (BEL-terminated) and a window title (ST-terminated).
        assert_eq!(
            strip_ansi("\u{1b}]8;;https://x\u{7}link\u{1b}]8;;\u{7}"),
            "link"
        );
        assert_eq!(strip_ansi("pre\u{1b}]0;title\u{1b}\\post"), "prepost");
    }

    #[test]
    fn charset_selectors_and_trailing_lone_esc_drop() {
        assert_eq!(strip_ansi("\u{1b}(Btext"), "text");
        // A trailing lone ESC at end of input is dropped, not copied.
        assert_eq!(strip_ansi("tail\u{1b}"), "tail");
    }

    #[test]
    fn real_world_eza_like_stream_is_cleaned() {
        let noisy = "\u{1b}[1;34m.cargo\u{1b}[0m\n\u{1b}[1;32msrc\u{1b}[0m\n";
        assert_eq!(strip_ansi(noisy), ".cargo\nsrc\n");
    }
}
