//! Owns child processes and schedules their startup and shutdown.

mod graph;
mod health;
mod io;

use std::collections::VecDeque;
use std::process::{ExitStatus, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, ChildStdin};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::config::ReadinessCheck;
use crate::events::{Event, ProcessSignal};
use crate::output::StreamKind;
use crate::process::ProcessSpec;

use graph::Dependencies;
use health::HealthPlan;
use io::{check_tcp_readiness, force_kill, group_has_live_processes, read_stream, send_os_signal};

pub struct Supervisor {
    processes: Vec<ManagedProcess>,
    dependencies: Dependencies,
    notices: VecDeque<Event>,
    event_tx: mpsc::Sender<Event>,
    output_tx: mpsc::Sender<Event>,
    shutdown: ShutdownConfig,
    shutting_down: bool,
    force_shutdown: bool,
    lossy_output: bool,
}

struct ManagedProcess {
    spec: ProcessSpec,
    run: Option<Run>,
    generation: u64,
    ready: bool,
    pending: bool,
    pre_completed: bool,
    retry_at: Option<Instant>,
    waiting_on: Vec<usize>,
    ignored_on_restart: Vec<usize>,
    failures: u64,
    dependency_failures: Option<Vec<Option<u64>>>,
    log_readiness: Option<io::LogReadiness>,
    port_checked: bool,
    port_probe_generation: u64,
    port_probe: Option<JoinHandle<()>>,
    health_plan: Option<HealthPlan>,
    stop: Option<StopRequest>,
}

struct Run {
    phase: Phase,
    child: Child,
    pid: u32,
    stdin: Option<ChildStdin>,
    readiness_task: Option<JoinHandle<()>>,
    log_matched: Arc<AtomicBool>,
    finished: watch::Sender<bool>,
    readers: Vec<JoinHandle<()>>,
    readiness_deadline: Option<Instant>,
    health_task: Option<JoinHandle<()>>,
    health_failures: u32,
    fault: Option<String>,
    shutdown: Option<ShutdownStage>,
    exit: Option<std::io::Result<ExitStatus>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    PreCommand,
    Main,
}

#[derive(Clone, Copy)]
struct StopRequest {
    signal: ProcessSignal,
    restart: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct ShutdownConfig {
    sigint: Duration,
    sigterm: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShutdownStage {
    Interrupt(Instant),
    Terminate(Instant),
    Kill,
}

impl ShutdownConfig {
    pub fn new(sigint_ms: u64, sigterm_ms: u64) -> Self {
        Self {
            sigint: Duration::from_millis(sigint_ms),
            sigterm: Duration::from_millis(sigterm_ms),
        }
    }

    fn next_stage(
        self,
        initial: ProcessSignal,
        current: Option<ShutdownStage>,
        now: Instant,
    ) -> Option<ShutdownStage> {
        use ShutdownStage::{Interrupt, Kill, Terminate};

        let stage = match current {
            None if initial == ProcessSignal::SigInt && !self.sigint.is_zero() => {
                Interrupt(now + self.sigint)
            }
            None if !self.sigterm.is_zero() => Terminate(now + self.sigterm),
            None if !self.sigint.is_zero() => Interrupt(now + self.sigint),
            Some(Kill) => return None,
            Some(Interrupt(deadline) | Terminate(deadline)) if now < deadline => return None,
            Some(Interrupt(_)) if initial == ProcessSignal::SigInt && !self.sigterm.is_zero() => {
                Terminate(now + self.sigterm)
            }
            _ => Kill,
        };
        Some(stage)
    }
}

impl ShutdownStage {
    fn signal(self) -> Option<ProcessSignal> {
        match self {
            Self::Interrupt(_) => Some(ProcessSignal::SigInt),
            Self::Terminate(_) => Some(ProcessSignal::SigTerm),
            Self::Kill => None,
        }
    }
}

impl Supervisor {
    pub fn new(
        specs: Vec<ProcessSpec>,
        event_tx: mpsc::Sender<Event>,
        output_tx: mpsc::Sender<Event>,
        shutdown: ShutdownConfig,
        lossy_output: bool,
    ) -> Result<Self> {
        let dependencies = Dependencies::new(&specs)?;
        let processes = specs
            .into_iter()
            .map(|spec| {
                let log_readiness = match &spec.ready_check {
                    Some(ReadinessCheck::Log(pattern)) => {
                        Some(io::LogReadiness::new(pattern).with_context(|| {
                            format!("process {:?} has an invalid readiness regex", spec.name)
                        })?)
                    }
                    Some(ReadinessCheck::Tcp(0)) => {
                        bail!("process {:?} has an invalid readiness port (0)", spec.name)
                    }
                    _ => None,
                };
                let health_plan = spec
                    .health
                    .as_ref()
                    .map(HealthPlan::new)
                    .transpose()
                    .with_context(|| {
                        format!("process {:?} has an invalid health check", spec.name)
                    })?;
                Ok(ManagedProcess {
                    spec,
                    run: None,
                    generation: 0,
                    ready: false,
                    pending: true,
                    pre_completed: false,
                    retry_at: None,
                    waiting_on: Vec::new(),
                    ignored_on_restart: Vec::new(),
                    failures: 0,
                    dependency_failures: None,
                    log_readiness,
                    port_checked: false,
                    port_probe_generation: 0,
                    port_probe: None,
                    health_plan,
                    stop: None,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            processes,
            dependencies,
            notices: VecDeque::new(),
            event_tx,
            output_tx,
            shutdown,
            shutting_down: false,
            force_shutdown: false,
            lossy_output,
        })
    }

    pub fn next_notice(&mut self) -> Option<Event> {
        self.notices.pop_front()
    }

    pub fn has_notices(&self) -> bool {
        !self.notices.is_empty()
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down
    }

    pub fn is_stopped(&self) -> bool {
        self.processes.iter().all(|process| process.run.is_none())
    }

    pub fn is_idle(&self) -> bool {
        self.is_stopped()
            && self
                .processes
                .iter()
                .all(|process| process.retry_at.is_none())
            && !self.processes.iter().enumerate().any(|(id, process)| {
                process.pending
                    && self.dependencies.upstream[id].iter().all(|&dep| {
                        self.processes[dep].ready || process.ignored_on_restart.contains(&dep)
                    })
            })
    }

    pub fn blocked_process(&self) -> Option<&str> {
        self.processes
            .iter()
            .find(|process| process.pending)
            .map(|process| process.spec.name.as_str())
    }

    pub fn poll(&mut self) {
        for id in 0..self.processes.len() {
            self.poll_exit(id);
        }
        self.poll_readiness_deadlines();
        self.advance_shutdowns();

        // Let the application apply its exit policy before scheduling another launch.
        if self.notices.is_empty() && !self.shutting_down {
            self.recover_dependents();
            self.start_pending();
        }
    }

    fn recover_dependents(&mut self) {
        let mut restart = Vec::new();
        for (id, process) in self.processes.iter().enumerate() {
            let Some(previous) = &process.dependency_failures else {
                continue;
            };
            let upstream = &self.dependencies.upstream[id];
            if process.stop.is_none()
                && upstream.iter().all(|&dep| self.processes[dep].ready)
                && upstream
                    .iter()
                    .zip(previous)
                    .any(|(&dep, &failures)| Some(self.processes[dep].failures) != failures)
            {
                restart.push(id);
            }
        }
        for id in restart {
            self.request_stop(id, ProcessSignal::SigInt, true);
            self.notices.push_back(Event::DependenciesRecovered { id });
        }
    }

    fn start_pending(&mut self) {
        if self
            .processes
            .iter()
            .any(|p| p.stop.is_some_and(|stop| stop.restart))
        {
            return;
        }

        for position in 0..self.dependencies.startup_order.len() {
            let id = self.dependencies.startup_order[position];
            let process = &mut self.processes[id];
            if !process.pending
                || process.run.is_some()
                || process.retry_at.is_some_and(|when| Instant::now() < when)
            {
                continue;
            }

            process.retry_at = None;

            // Refresh immediate dependencies before acting on their readiness.
            for index in 0..self.dependencies.upstream[id].len() {
                let dependency = self.dependencies.upstream[id][index];
                let was_active = self.processes[dependency].run.is_some();
                self.poll_exit(dependency);
                if was_active && self.processes[dependency].run.is_none() {
                    return;
                }
            }

            let (ignored, missing): (Vec<_>, Vec<_>) = self.dependencies.upstream[id]
                .iter()
                .copied()
                .filter(|&dep| !self.processes[dep].ready)
                .partition(|dep| self.processes[id].ignored_on_restart.contains(dep));
            let ignored_names: Vec<_> = ignored
                .iter()
                .map(|&dep| self.processes[dep].spec.name.clone())
                .collect();
            if missing.is_empty() && self.needs_port_probe(id) {
                continue;
            }
            let process = &mut self.processes[id];
            if missing.is_empty() {
                process.waiting_on.clear();
                process.retry_at = None;
                process.pending = false;
                if !process.pre_completed {
                    if !ignored_names.is_empty() {
                        self.notices.push_back(Event::RestartIgnoringDependencies {
                            id,
                            deps: ignored_names,
                        });
                    }
                    process.generation += 1;
                    self.notices.push_back(Event::ProcessStarting { id });
                }
                if let Err(error) = self.start(id) {
                    self.fail(id, error.to_string());
                    return;
                }
            } else if process.waiting_on != missing {
                let deps = missing
                    .iter()
                    .map(|&dep| self.processes[dep].spec.name.clone())
                    .collect();
                self.processes[id].waiting_on = missing;
                self.notices.push_back(Event::ProcessWaiting { id, deps });
            }
        }
    }

    fn needs_port_probe(&mut self, id: usize) -> bool {
        let process = &mut self.processes[id];
        let Some(ReadinessCheck::Tcp(port)) = process.spec.ready_check else {
            return false;
        };
        if process.port_checked {
            return false;
        }
        if process.port_probe.is_none() {
            process.port_probe_generation += 1;
            let probe = process.port_probe_generation;
            let tx = self.event_tx.clone();
            process.port_probe = Some(tokio::spawn(async move {
                let deadline = Instant::now() + Duration::from_secs(2);
                let busy = loop {
                    if !io::tcp_connects(port).await {
                        break false;
                    }
                    if Instant::now() >= deadline {
                        break true;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                };
                let _ = tx
                    .send(Event::ReadinessPortProbed { id, probe, busy })
                    .await;
            }));
        }
        true
    }

    pub fn port_probe_completed(&mut self, id: usize, probe: u64, busy: bool) {
        let process = &mut self.processes[id];
        if probe != process.port_probe_generation || process.port_probe.take().is_none() {
            return;
        }
        let Some(ReadinessCheck::Tcp(port)) = process.spec.ready_check else {
            return;
        };
        process.port_checked = true;
        if busy {
            let message = format!("port {port} is already in use before startup");
            if self
                .dependencies
                .upstream
                .iter()
                .any(|deps| deps.contains(&id))
            {
                self.fail(
                    id,
                    format!("{message}; the readiness check could match another process"),
                );
            } else {
                self.notices.push_back(Event::ProcessDiagnostic {
                    id,
                    message: format!("warning: {message}"),
                });
            }
        }
    }

    fn start(&mut self, id: usize) -> Result<()> {
        let process = &self.processes[id];
        let spec = &process.spec;
        let pre = if process.pre_completed {
            None
        } else {
            spec.pre_cmd
                .as_deref()
                .map(io::parse_command_line)
                .transpose()
                .context("failed to parse pre_cmd")?
                .filter(|parts| !parts.is_empty())
        };
        let (phase, mut command) = match pre {
            Some(parts) => {
                let mut command = io::configured_command(spec, &parts[0], &parts[1..]);
                command.stdin(Stdio::null());
                (Phase::PreCommand, command)
            }
            None => {
                let mut command = io::configured_command(spec, &spec.cmd, &spec.args);
                command.stdin(Stdio::piped());
                (Phase::Main, command)
            }
        };
        command.stdout(Stdio::piped()).stderr(Stdio::piped());

        let mut child = command.spawn().with_context(|| {
            if phase == Phase::PreCommand {
                "failed to spawn pre_cmd".to_string()
            } else {
                format!("failed to spawn {}", spec.cmd)
            }
        })?;
        let pid = child.id().expect("spawned child has a pid");
        let generation = process.generation;
        let prefix = if phase == Phase::PreCommand {
            "[pre] "
        } else {
            ""
        };
        let log_readiness = if phase == Phase::Main {
            process.log_readiness.clone()
        } else {
            None
        };
        let log_matched = Arc::new(AtomicBool::new(false));
        let (finished, finished_rx) = watch::channel(false);
        let reader_options = io::OutputReader {
            id,
            generation,
            prefix,
            output: self.output_tx.clone(),
            events: self.event_tx.clone(),
            log_readiness,
            log_matched: log_matched.clone(),
            finished: finished_rx,
            lossy: self.lossy_output,
        };
        let mut readers = Vec::with_capacity(2);
        if let Some(stdout) = child.stdout.take() {
            readers.push(tokio::spawn(read_stream(
                StreamKind::Stdout,
                stdout,
                reader_options.clone(),
            )));
        }
        if let Some(stderr) = child.stderr.take() {
            readers.push(tokio::spawn(read_stream(
                StreamKind::Stderr,
                stderr,
                reader_options,
            )));
        }

        let readiness_task = if phase == Phase::Main {
            self.notices.push_back(Event::ProcessStarted { id, pid });
            let tx = self.event_tx.clone();
            match spec.ready_check {
                Some(ReadinessCheck::Delay(ms)) => Some(tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    let _ = tx.send(Event::ReadinessPassed { id, generation }).await;
                })),
                Some(ReadinessCheck::Tcp(port)) => {
                    Some(tokio::spawn(check_tcp_readiness(id, generation, port, tx)))
                }
                _ => None,
            }
        } else {
            None
        };
        let no_check = phase == Phase::Main && spec.ready_check.is_none();
        let readiness_deadline = if phase == Phase::Main && !no_check && spec.ready_timeout_ms != 0
        {
            Instant::now().checked_add(Duration::from_millis(spec.ready_timeout_ms))
        } else {
            None
        };
        let stdin = child.stdin.take();
        self.processes[id].pre_completed = false;
        if phase == Phase::Main {
            self.processes[id].port_checked = false;
            self.processes[id].ignored_on_restart.clear();
            if self.processes[id].spec.restart_with_deps {
                self.processes[id].dependency_failures = Some(
                    self.dependencies.upstream[id]
                        .iter()
                        .map(|&dep| {
                            let dependency = &self.processes[dep];
                            dependency.ready.then_some(dependency.failures)
                        })
                        .collect(),
                );
            }
        }
        self.processes[id].run = Some(Run {
            phase,
            child,
            pid,
            stdin,
            readiness_task,
            log_matched,
            finished,
            readers,
            readiness_deadline,
            health_task: None,
            health_failures: 0,
            fault: None,
            shutdown: None,
            exit: None,
        });
        if no_check {
            self.set_ready(id);
        }
        Ok(())
    }

    pub fn mark_ready(&mut self, id: usize, generation: u64) {
        let from_log = matches!(
            self.processes[id].spec.ready_check,
            Some(ReadinessCheck::Log(_))
        );
        if !from_log {
            self.poll_exit(id);
        }
        let process = &self.processes[id];
        if process.generation == generation
            && process.stop.is_none()
            && process.run.as_ref().is_some_and(|run| {
                run.phase == Phase::Main && run.exit.is_none() && run.fault.is_none()
            })
        {
            self.set_ready(id);
        }
        // A matching log proves the run reached readiness, even if it just exited cleanly.
        if from_log {
            self.poll_exit(id);
        }
    }

    fn set_ready(&mut self, id: usize) {
        if !self.processes[id].ready {
            self.processes[id].ready = true;
            let process = &mut self.processes[id];
            if let Some(run) = process.run.as_mut() {
                run.readiness_deadline = None;
                if let Some(plan) = process.health_plan.clone() {
                    let task = plan.watch(
                        process.spec.clone(),
                        id,
                        process.generation,
                        self.event_tx.clone(),
                    );
                    run.health_task = Some(tokio::spawn(task));
                }
            }
            self.notices.push_back(Event::ProcessReady { id });
        }
    }

    pub fn health_result(&mut self, id: usize, generation: u64, result: Result<(), String>) {
        self.poll_exit(id);
        let process = &mut self.processes[id];
        if process.generation != generation || !process.ready || process.stop.is_some() {
            return;
        }
        let (Some(run), Some(plan)) = (&mut process.run, &process.health_plan) else {
            return;
        };
        if run.exit.is_some() || run.fault.is_some() {
            return;
        }
        match result {
            Ok(()) if run.health_failures == 0 => {}
            Ok(()) => {
                run.health_failures = 0;
                self.notices.push_back(Event::ProcessDiagnostic {
                    id,
                    message: "health check recovered".to_string(),
                });
            }
            Err(error) => {
                run.health_failures += 1;
                let message = format!(
                    "health check failed ({}/{}): {error}",
                    run.health_failures, plan.retries
                );
                if run.health_failures >= plan.retries {
                    self.flag_fault(id, message);
                } else {
                    self.notices
                        .push_back(Event::ProcessDiagnostic { id, message });
                }
            }
        }
    }

    fn poll_readiness_deadlines(&mut self) {
        let now = Instant::now();
        for id in 0..self.processes.len() {
            let process = &self.processes[id];
            if process.stop.is_some()
                || !process.run.as_ref().is_some_and(|run| {
                    run.exit.is_none()
                        && run.fault.is_none()
                        && run
                            .readiness_deadline
                            .is_some_and(|deadline| now >= deadline)
                })
            {
                continue;
            }
            let timeout = Duration::from_millis(process.spec.ready_timeout_ms);
            let detail = match &process.spec.ready_check {
                Some(ReadinessCheck::Tcp(port)) => format!("nothing listened on port {port}"),
                Some(ReadinessCheck::Log(pattern)) => format!("no log line matched {pattern:?}"),
                Some(ReadinessCheck::Delay(_)) => {
                    "configured readiness delay did not finish".to_string()
                }
                None => continue,
            };
            self.flag_fault(
                id,
                format!("readiness timed out: {detail} within {timeout:?}"),
            );
        }
    }

    fn flag_fault(&mut self, id: usize, reason: String) {
        let process = &mut self.processes[id];
        process.ready = false;
        if let Some(run) = process.run.as_mut() {
            run.fault = Some(reason.clone());
            run.cancel_checks();
        }
        self.notices
            .push_back(Event::ProcessUnhealthy { id, reason });
    }

    pub fn stop_failed(&mut self, id: usize) {
        self.request_stop(id, ProcessSignal::SigInt, false);
    }

    pub fn retry_after(&mut self, id: usize, delay: Duration) {
        let process = &mut self.processes[id];
        process.pending = true;
        process.retry_at = Some(Instant::now() + delay);
        process.ignored_on_restart.clear();
    }

    pub fn restart_if_started(&mut self, id: usize) -> bool {
        if self.shutting_down || self.processes[id].generation == 0 {
            return false;
        }
        self.restart(&[id]);
        true
    }

    pub fn restart(&mut self, ids: &[usize]) {
        if !self.shutting_down {
            for &id in ids {
                self.request_stop(id, ProcessSignal::SigInt, true);
                if self.processes[id].spec.restart_ignores_deps {
                    self.processes[id].ignored_on_restart = self.dependencies.upstream[id]
                        .iter()
                        .copied()
                        .filter(|dep| !ids.contains(dep))
                        .collect();
                }
            }
        }
    }

    pub fn stop(&mut self, id: usize) {
        self.request_stop(id, ProcessSignal::SigInt, false);
    }

    pub fn begin_shutdown(&mut self, signal: ProcessSignal) {
        if !self.shutting_down {
            self.shutting_down = true;
            for id in 0..self.processes.len() {
                self.request_stop(id, signal, false);
            }
        }
    }

    pub fn force_shutdown(&mut self) -> bool {
        if self.shutting_down && !self.force_shutdown {
            self.force_shutdown = true;
            true
        } else {
            false
        }
    }

    fn request_stop(&mut self, id: usize, signal: ProcessSignal, restart: bool) {
        let process = &mut self.processes[id];
        process.ready = false;
        process.retry_at = None;
        process.pre_completed = false;
        process.port_checked = false;
        if let Some(probe) = process.port_probe.take() {
            probe.abort();
        }
        if let Some(run) = process.run.as_mut() {
            run.cancel_checks();
        }
        process.waiting_on.clear();
        process.ignored_on_restart.clear();
        process.dependency_failures = None;
        process.pending = restart && process.run.is_none();
        process.stop = process
            .run
            .as_ref()
            .map(|_| StopRequest { signal, restart });
    }

    fn poll_exit(&mut self, id: usize) {
        let process = &mut self.processes[id];
        let Some(run) = &mut process.run else { return };
        if run.exit.is_none() {
            let status = match run.child.try_wait() {
                Ok(None) => return,
                Ok(Some(status)) => Ok(status),
                Err(error) => Err(error),
            };
            run.cancel_checks();
            // The leader can exit while commands it launched are still in the group.
            force_kill(&mut run.child, run.pid);
            process.ready &=
                !process.spec.fail_on_zero && status.as_ref().is_ok_and(|status| status.success());
            run.exit = Some(status);
        }
        if group_has_live_processes(run.pid) {
            return;
        }
        if !*run.finished.borrow() {
            run.finished.send_replace(true);
        }
        if run.readers.iter().any(|reader| !reader.is_finished()) {
            return;
        }
        let mut run = process.run.take().unwrap();
        let status = run.exit.take().unwrap();

        if let Some(reason) = run.fault.take() {
            process.stop = None;
            self.fail(id, reason);
            return;
        }

        if let Some(stop) = process.stop.take() {
            process.pending = stop.restart;
            self.notices.push_back(Event::ProcessExited {
                id,
                code: status.ok().and_then(|status| status.code()),
                requested: true,
            });
            return;
        }

        match (run.phase, status) {
            (Phase::PreCommand, Ok(status)) if status.success() => {
                process.pending = true;
                process.pre_completed = true;
            }
            (Phase::PreCommand, Ok(status)) => self.fail(id, format!("pre_cmd exited {status}")),
            (Phase::Main, Ok(status)) if status.success() && process.spec.fail_on_zero => {
                self.fail(id, "exited with code 0 (fail_on_zero)".to_string());
            }
            (Phase::Main, Ok(status)) => {
                if status.success() {
                    if run.log_matched.load(Ordering::Acquire) && !process.ready {
                        process.ready = true;
                        self.notices.push_back(Event::ProcessReady { id });
                    }
                    process.dependency_failures = None;
                } else {
                    process.failures += 1;
                }
                self.notices.push_back(Event::ProcessExited {
                    id,
                    code: status.code(),
                    requested: false,
                });
            }
            (_, Err(error)) => self.fail(id, error.to_string()),
        }
    }

    fn fail(&mut self, id: usize, error: String) {
        let process = &mut self.processes[id];
        process.ready = false;
        process.failures += 1;
        process.pending = false;
        process.pre_completed = false;
        process.port_checked = false;
        process.waiting_on.clear();
        self.notices.push_back(Event::ProcessFailed { id, error });
    }

    fn advance_shutdowns(&mut self) {
        let now = Instant::now();
        let mut has_stopping_dependents = vec![false; self.processes.len()];
        for &id in self.dependencies.startup_order.iter().rev() {
            let process = &mut self.processes[id];
            let stopping = process.stop.is_some();
            if has_stopping_dependents[id] || stopping {
                for &dep in &self.dependencies.upstream[id] {
                    has_stopping_dependents[dep] = true;
                }
            }
            let (Some(stop), Some(run)) = (process.stop, &mut process.run) else {
                continue;
            };
            if run.exit.is_some() || has_stopping_dependents[id] {
                continue;
            }

            let stage = if self.force_shutdown && run.shutdown != Some(ShutdownStage::Kill) {
                Some(ShutdownStage::Kill)
            } else {
                self.shutdown.next_stage(stop.signal, run.shutdown, now)
            };
            let Some(stage) = stage else { continue };

            run.shutdown = Some(stage);
            if let Some(signal) = stage.signal() {
                send_os_signal(run.pid, signal);
                self.notices.push_back(Event::ProcessSignal { id, signal });
            } else {
                force_kill(&mut run.child, run.pid);
                self.notices.push_back(Event::ProcessDiagnostic {
                    id,
                    message: if cfg!(unix) {
                        "sent SIGKILL"
                    } else {
                        "force-stopped process"
                    }
                    .to_string(),
                });
            }
        }
    }

    pub async fn shutdown_all(&mut self) {
        self.begin_shutdown(ProcessSignal::SigInt);
        while !self.is_stopped() {
            self.poll();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub async fn send_input_text(&mut self, id: usize, text: String) -> Result<()> {
        self.send_input_bytes(id, text.as_bytes()).await?;
        self.send_input_bytes(id, b"\n").await
    }

    pub async fn send_input_bytes(&mut self, id: usize, bytes: &[u8]) -> Result<()> {
        if let Some(stdin) = self.processes[id]
            .run
            .as_mut()
            .and_then(|run| run.stdin.as_mut())
        {
            stdin.write_all(bytes).await?;
            stdin.flush().await?;
        }
        Ok(())
    }

    pub async fn send_input_bytes_to_all(&mut self, bytes: &[u8]) {
        for id in 0..self.processes.len() {
            let _ = self.send_input_bytes(id, bytes).await;
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        // Emergency cleanup if orderly shutdown itself could not finish.
        for &id in self.dependencies.startup_order.iter().rev() {
            let process = &mut self.processes[id];
            if let Some(probe) = process.port_probe.take() {
                probe.abort();
            }
            if let Some(run) = process.run.as_mut() {
                run.cancel_checks();
                for reader in &run.readers {
                    reader.abort();
                }
                force_kill(&mut run.child, run.pid);
            }
        }
    }
}

impl Run {
    fn cancel_checks(&mut self) {
        for task in [self.readiness_task.take(), self.health_task.take()]
            .into_iter()
            .flatten()
        {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_stage_prefers_sigint_then_sigterm() {
        let config = ShutdownConfig::new(800, 500);
        let now = Instant::now();
        let signal = ProcessSignal::SigInt;
        let interrupt = ShutdownStage::Interrupt(now + Duration::from_millis(800));
        assert_eq!(config.next_stage(signal, None, now), Some(interrupt));
        assert_eq!(config.next_stage(signal, Some(interrupt), now), None);

        let after_interrupt = now + Duration::from_millis(800);
        let terminate = ShutdownStage::Terminate(after_interrupt + Duration::from_millis(500));
        assert_eq!(
            config.next_stage(signal, Some(interrupt), after_interrupt),
            Some(terminate)
        );
        assert_eq!(
            config.next_stage(signal, Some(terminate), now + Duration::from_millis(1300)),
            Some(ShutdownStage::Kill)
        );
    }

    #[test]
    fn shutdown_stage_falls_back_when_sigint_disabled() {
        let config = ShutdownConfig::new(0, 500);
        let now = Instant::now();
        assert_eq!(
            config.next_stage(ProcessSignal::SigInt, None, now),
            Some(ShutdownStage::Terminate(now + Duration::from_millis(500))),
        );
    }

    #[test]
    fn shutdown_stage_handles_all_disabled() {
        let now = Instant::now();
        assert_eq!(
            ShutdownConfig::new(0, 0).next_stage(ProcessSignal::SigInt, None, now),
            Some(ShutdownStage::Kill),
        );
    }
}
