use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tokio::process::Child;
use tokio::sync::mpsc;

use crate::config::{HealthCheck, HealthSettings};
use crate::events::Event;
use crate::process::ProcessSpec;

use super::io::{configured_command, force_kill, parse_command_line, tcp_connects};

#[derive(Clone)]
pub(super) struct HealthPlan {
    check: Check,
    interval: Duration,
    timeout: Duration,
    pub(super) retries: u32,
}

#[derive(Clone)]
enum Check {
    Tcp(u16),
    Http(reqwest::Client, reqwest::Url),
    Command(Vec<String>),
}

impl HealthPlan {
    pub(super) fn new(settings: &HealthSettings) -> Result<Self> {
        if settings.interval_ms == 0 || settings.timeout_ms == 0 || settings.retries == 0 {
            bail!("health_interval_ms, health_timeout_ms, and health_retries must be greater than zero");
        }
        let check = match &settings.check {
            HealthCheck::Tcp(0) => bail!("TCP health port must be greater than zero"),
            HealthCheck::Tcp(port) => Check::Tcp(*port),
            HealthCheck::Http(url) => {
                let url = reqwest::Url::parse(url).context("invalid HTTP health URL")?;
                if !matches!(url.scheme(), "http" | "https") {
                    bail!("HTTP health URL must use http or https");
                }
                let client = reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .context("could not initialize HTTP health check")?;
                Check::Http(client, url)
            }
            HealthCheck::Cmd(command) => {
                let parts = parse_command_line(command).context("invalid health command")?;
                if parts.is_empty() {
                    bail!("health command is empty");
                }
                Check::Command(parts)
            }
        };
        Ok(Self {
            check,
            interval: Duration::from_millis(settings.interval_ms),
            timeout: Duration::from_millis(settings.timeout_ms),
            retries: settings.retries,
        })
    }

    pub(super) async fn watch(
        self,
        spec: ProcessSpec,
        id: usize,
        generation: u64,
        events: mpsc::Sender<Event>,
    ) {
        loop {
            tokio::time::sleep(self.interval).await;
            let result = match tokio::time::timeout(self.timeout, self.run(&spec)).await {
                Ok(result) => result.map_err(|error| error.to_string()),
                Err(_) => Err(format!("no result within {:?}", self.timeout)),
            };
            if events
                .send(Event::HealthResult {
                    id,
                    generation,
                    result,
                })
                .await
                .is_err()
            {
                return;
            }
        }
    }

    async fn run(&self, spec: &ProcessSpec) -> Result<()> {
        match &self.check {
            Check::Tcp(port) => {
                if !tcp_connects(*port).await {
                    bail!("nothing listened on port {port}");
                }
            }
            Check::Http(client, url) => {
                let response = client
                    .get(url.clone())
                    .send()
                    .await
                    .map_err(reqwest::Error::without_url)?;
                if !response.status().is_success() {
                    bail!("HTTP {}", response.status());
                }
            }
            Check::Command(parts) => {
                // Command checks are opted into by the local project, just like its
                // main and pre-commands, and use the same direct argument handling.
                let mut command = configured_command(spec, &parts[0], &parts[1..]);
                command
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                let child = command
                    .spawn()
                    .context("could not start the health command")?;
                let pid = child.id().context("health command has no process ID")?;
                let mut probe = CheckChild { child, pid };
                let status = probe
                    .child
                    .wait()
                    .await
                    .context("could not wait for the health command")?;
                if !status.success() {
                    bail!("health command exited with {status}");
                }
            }
        }
        Ok(())
    }
}

struct CheckChild {
    child: Child,
    pid: u32,
}

impl Drop for CheckChild {
    fn drop(&mut self) {
        force_kill(&mut self.child, self.pid);
    }
}
