use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use regex::Regex;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};

use crate::events::{Event, ProcessSignal};
use crate::output::StreamKind;
use crate::process::ProcessSpec;

/// Tokenizes a literal command line from the local project manifest.
pub(super) fn parse_command_line(line: &str) -> anyhow::Result<Vec<String>> {
    let parts = shell_words::split(line)?;
    if parts.first().is_some_and(String::is_empty) || parts.iter().any(|part| part.contains('\0')) {
        anyhow::bail!("command contains an empty executable or a NUL byte");
    }
    Ok(parts)
}

/// Builds a command from the same trusted local project configuration used by `cmd`.
/// Program and arguments are passed directly to the OS. This never inserts a shell.
pub(super) fn configured_command(spec: &ProcessSpec, program: &str, args: &[String]) -> Command {
    let mut command = Command::new(program);
    command.args(args).envs(&spec.env).kill_on_drop(true);
    if let Some(cwd) = &spec.cwd {
        command.current_dir(cwd);
    }
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(0x00000200); // CREATE_NEW_PROCESS_GROUP
    command
}

#[cfg(unix)]
pub(super) fn send_os_signal(pid: u32, signal: ProcessSignal) {
    let signal = match signal {
        ProcessSignal::SigInt => libc::SIGINT,
        ProcessSignal::SigTerm => libc::SIGTERM,
    };
    unsafe { libc::kill(-(pid as i32), signal) };
}

#[cfg(windows)]
pub(super) fn send_os_signal(pid: u32, _signal: ProcessSignal) {
    use windows_sys::Win32::System::Console::{GenerateConsoleCtrlEvent, CTRL_BREAK_EVENT};
    unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) };
}

#[cfg(not(any(unix, windows)))]
pub(super) fn send_os_signal(_pid: u32, _signal: ProcessSignal) {}

pub(super) fn force_kill(child: &mut Child, _pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(_pid as i32), libc::SIGKILL);
    }
    let _ = child.start_kill();
}

/// A reaped leader does not imply that its process group has stopped.
pub(super) fn group_has_live_processes(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let exists = unsafe { libc::kill(-(pid as i32), 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        exists && has_live_members(pid)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

// A group containing only zombies has already stopped, even if their adopter has not reaped them.
#[cfg(target_os = "linux")]
fn has_live_members(group: u32) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return true;
    };
    let group = group.to_string();
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        if !name.as_encoded_bytes().iter().all(u8::is_ascii_digit) {
            return false;
        }
        let Ok(stat) = std::fs::read(entry.path().join("stat")) else {
            return false;
        };
        let Some(end_of_name) = stat.iter().rposition(|&byte| byte == b')') else {
            return false;
        };
        let mut fields = stat[end_of_name + 1..]
            .split(|byte| byte.is_ascii_whitespace())
            .filter(|field| !field.is_empty());
        let state = fields.next();
        let process_group = fields.nth(1);
        !matches!(state, Some(b"Z" | b"X")) && process_group == Some(group.as_bytes())
    })
}

#[cfg(target_os = "macos")]
fn has_live_members(group: u32) -> bool {
    const PROC_PGRP_ONLY: u32 = 2;
    let bytes = unsafe { libc::proc_listpids(PROC_PGRP_ONLY, group, std::ptr::null_mut(), 0) };
    if bytes <= 0 {
        return false;
    }
    let mut pids = vec![0_i32; bytes as usize / std::mem::size_of::<i32>() + 16];
    let bytes = unsafe {
        libc::proc_listpids(
            PROC_PGRP_ONLY,
            group,
            pids.as_mut_ptr().cast(),
            std::mem::size_of_val(pids.as_slice()) as i32,
        )
    };
    pids.truncate(bytes.max(0) as usize / std::mem::size_of::<i32>());
    pids.into_iter().filter(|&pid| pid > 0).any(|pid| {
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        let bytes = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        bytes == size && unsafe { info.assume_init() }.pbi_status != libc::SZOMB
    })
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn has_live_members(_group: u32) -> bool {
    true
}

#[derive(Clone)]
pub(super) struct LogReadiness {
    regex: Regex,
    partial: bool,
}

impl LogReadiness {
    pub(super) fn new(pattern: &str) -> anyhow::Result<Self> {
        use regex_syntax::hir::Look;

        let regex = Regex::new(pattern)?;
        let properties = regex_syntax::Parser::new().parse(pattern)?;
        let assertions = properties.properties().look_set();
        // Only inspect an incomplete line when adding bytes cannot invalidate a match.
        let partial = ![
            Look::End,
            Look::EndLF,
            Look::EndCRLF,
            Look::WordAscii,
            Look::WordAsciiNegate,
            Look::WordUnicode,
            Look::WordUnicodeNegate,
            Look::WordStartAscii,
            Look::WordEndAscii,
            Look::WordStartUnicode,
            Look::WordEndUnicode,
            Look::WordEndHalfAscii,
            Look::WordEndHalfUnicode,
            Look::StartCRLF,
        ]
        .into_iter()
        .any(|assertion| assertions.contains(assertion));
        Ok(Self { regex, partial })
    }
}

#[derive(Clone)]
pub(super) struct OutputReader {
    pub(super) id: usize,
    pub(super) generation: u64,
    pub(super) prefix: &'static str,
    pub(super) output: mpsc::Sender<Event>,
    pub(super) events: mpsc::Sender<Event>,
    pub(super) log_readiness: Option<LogReadiness>,
    pub(super) log_matched: Arc<AtomicBool>,
    pub(super) finished: watch::Receiver<bool>,
    pub(super) lossy: bool,
}

impl OutputReader {
    async fn check_log(&mut self, line: &[u8], complete: bool) {
        let Some(check) = &self.log_readiness else {
            return;
        };
        if !complete && !check.partial {
            return;
        }
        let clean = strip_ansi_escapes::strip(line);
        let mut text = clean.as_slice();
        if !complete {
            if let Err(error) = std::str::from_utf8(text) {
                if error.error_len().is_none() {
                    text = &text[..error.valid_up_to()];
                }
            }
        }
        if check.regex.is_match(&String::from_utf8_lossy(text)) {
            self.log_readiness = None;
            self.log_matched.store(true, Ordering::Release);
            let _ = self
                .events
                .send(Event::ReadinessPassed {
                    id: self.id,
                    generation: self.generation,
                })
                .await;
        }
    }

    fn dropped_notice(&self, count: u64) -> Event {
        Event::ProcessOutput {
            id: self.id,
            line: format!("[piperack] dropped {count} lines (output overflow)"),
            stream: StreamKind::Stderr,
        }
    }
}

pub(super) async fn read_stream<R: AsyncRead + Unpin>(
    stream: StreamKind,
    reader: R,
    mut options: OutputReader,
) {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let mut dropped = 0_u64;
    loop {
        // After the group stops, consume available bytes and stop at EOF or an empty
        // pipe. An unrelated process that inherited the writer cannot hold this run open.
        let chunk = tokio::select! {
            biased;
            chunk = reader.fill_buf() => chunk,
            _ = options.finished.wait_for(|finished| *finished) => Ok(&[][..]),
        };
        let Ok(chunk) = chunk else { break };
        let end_of_stream = chunk.is_empty();
        if end_of_stream && line.is_empty() {
            break;
        }
        let newline = chunk.iter().position(|&byte| byte == b'\n');
        let end = newline.unwrap_or(chunk.len());
        line.extend_from_slice(&chunk[..end]);
        reader.consume(end + usize::from(newline.is_some()));
        let complete = newline.is_some() || end_of_stream;
        if newline.is_some() && line.last() == Some(&b'\r') {
            line.pop();
        }
        options.check_log(&line, complete).await;
        if !complete {
            continue;
        }

        let text = String::from_utf8_lossy(&line);
        let text = if options.prefix.is_empty() {
            text.into_owned()
        } else {
            format!("{}{text}", options.prefix)
        };
        line.clear();
        let event = Event::ProcessOutput {
            id: options.id,
            line: text,
            stream,
        };
        if options.lossy {
            if dropped > 0
                && options
                    .output
                    .try_send(options.dropped_notice(dropped))
                    .is_ok()
            {
                dropped = 0;
            }
            match options.output.try_send(event) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => dropped = dropped.saturating_add(1),
                Err(mpsc::error::TrySendError::Closed(_)) => return,
            }
        } else if options.output.send(event).await.is_err() {
            return;
        }
    }
    if dropped > 0 {
        let _ = options.output.send(options.dropped_notice(dropped)).await;
    }
}

pub(super) async fn tcp_connects(port: u16) -> bool {
    let v4 = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port));
    let v6 = TcpStream::connect((std::net::Ipv6Addr::LOCALHOST, port));
    let (v4, v6) = tokio::join!(v4, v6);
    [v4, v6].into_iter().filter_map(Result::ok).any(|stream| {
        // A loopback connect can rarely choose its destination as its own source.
        match (stream.local_addr(), stream.peer_addr()) {
            (Ok(local), Ok(peer)) => local != peer,
            _ => false,
        }
    })
}

pub(super) async fn check_tcp_readiness(
    id: usize,
    generation: u64,
    port: u16,
    tx: mpsc::Sender<Event>,
) {
    loop {
        if tcp_connects(port).await {
            let _ = tx.send(Event::ReadinessPassed { id, generation }).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
