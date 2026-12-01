use std::time::Duration;

use regex::Regex;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::net::TcpStream;
use tokio::process::Child;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::events::{Event, ProcessSignal};
use crate::output::StreamKind;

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
pub(super) struct OutputReader {
    pub(super) id: usize,
    pub(super) generation: u64,
    pub(super) prefix: &'static str,
    pub(super) output: mpsc::Sender<Event>,
    pub(super) events: mpsc::Sender<Event>,
    pub(super) readiness_regex: Option<Regex>,
    pub(super) lossy: bool,
}

pub(super) async fn read_stream<R: AsyncRead + Unpin>(
    stream: StreamKind,
    reader: R,
    mut options: OutputReader,
) {
    let mut lines = BufReader::new(reader).lines();
    let mut dropped: u64 = 0;
    let id = options.id;
    let dropped_notice = |count| Event::ProcessOutput {
        id,
        line: format!("[piperack] dropped {count} lines (output overflow)"),
        stream: StreamKind::Stderr,
    };

    while let Ok(Some(line)) = lines.next_line().await {
        if options
            .readiness_regex
            .as_ref()
            .is_some_and(|regex| regex.is_match(&line))
        {
            options.readiness_regex = None;
            let _ = options
                .events
                .send(Event::ReadinessPassed {
                    id,
                    generation: options.generation,
                })
                .await;
        }

        let line = if options.prefix.is_empty() {
            line
        } else {
            format!("{}{}", options.prefix, line)
        };
        let event = Event::ProcessOutput { id, line, stream };
        if options.lossy {
            if dropped > 0 && options.output.try_send(dropped_notice(dropped)).is_ok() {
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
        let _ = options.output.send(dropped_notice(dropped)).await;
    }
}

pub(super) async fn check_tcp_readiness(
    id: usize,
    generation: u64,
    port: u16,
    tx: mpsc::Sender<Event>,
) {
    let addr = (std::net::Ipv4Addr::LOCALHOST, port);
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end {
        if TcpStream::connect(addr).await.is_ok() {
            let _ = tx.send(Event::ReadinessPassed { id, generation }).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}
