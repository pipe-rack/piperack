//! Debounced file watching with literal paths and shell-style globs.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use globset::{GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use notify::{Event as NotifyEvent, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

use crate::events::Event;
use crate::output::StreamKind;
use crate::process::{ProcessSpec, ProcessState};

pub fn spawn_watchers(
    processes: &[ProcessState],
    directory: Option<&Path>,
    exclusions: &[String],
    tx: mpsc::Sender<Event>,
) {
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(error) => {
            eprintln!("warning: could not resolve the watch directory: {error}");
            return;
        }
    };
    let project = directory.map_or_else(|| cwd.clone(), |directory| cwd.join(directory));
    let project = project.canonicalize().unwrap_or(project);
    let project_ignores = match build_ignores(exclusions, |message| eprintln!("warning: {message}"))
    {
        Ok(ignores) => ignores,
        Err(error) => {
            eprintln!("warning: could not configure project watch exclusions: {error}");
            GlobSet::empty()
        }
    };
    for (id, process) in processes.iter().enumerate() {
        if process.spec.watch_paths.is_empty() {
            continue;
        }
        let spec = process.spec.clone();
        let tx = tx.clone();
        let cwd = cwd.clone();
        let project = project.clone();
        let project_ignores = project_ignores.clone();
        std::thread::spawn(move || {
            if let Err(error) = watch_process(id, &spec, &cwd, project, project_ignores, &tx) {
                warn(&tx, id, error);
            }
        });
    }
}

fn warn(tx: &mpsc::Sender<Event>, id: usize, error: impl std::fmt::Display) {
    let _ = tx.blocking_send(Event::ProcessOutput {
        id,
        line: format!("[piperack] watch: {error:#}"),
        stream: StreamKind::Stderr,
    });
}

fn watch_process(
    id: usize,
    spec: &ProcessSpec,
    cwd: &Path,
    project: PathBuf,
    project_ignores: GlobSet,
    tx: &mpsc::Sender<Event>,
) -> Result<()> {
    let base = spec
        .cwd
        .as_ref()
        .map_or_else(|| cwd.to_path_buf(), |cwd_arg| cwd.join(cwd_arg));
    let base = base.canonicalize().unwrap_or(base);
    let (raw_tx, raw_rx) = std::sync::mpsc::channel();
    let mut watcher = RecommendedWatcher::new(
        move |event| {
            let _ = raw_tx.send(event);
        },
        notify::Config::default(),
    )
    .context("failed to create watcher")?;

    let mut rules = Vec::new();
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut exclusions = spec.watch_ignore.clone();
    for entry in &spec.watch_paths {
        if let Some(pattern) = entry.strip_prefix('!') {
            if pattern.is_empty() {
                warn(tx, id, "empty watch exclusion");
            } else {
                exclusions.push(pattern.to_string());
            }
            continue;
        }
        match WatchRule::parse(&base, entry) {
            Ok((rule, root)) => {
                rules.push(rule);
                roots.push(root);
            }
            Err(error) => warn(tx, id, error),
        }
    }
    if rules.is_empty() {
        return Ok(());
    }

    let ignore = build_ignores(&exclusions, |error| warn(tx, id, error))?;
    let mut filters = Filters {
        base,
        rules,
        ignore,
        project,
        project_ignores,
        respect_gitignore: spec.watch_ignore_gitignore,
        gitignore: HashMap::new(),
    };

    let mut registered: Vec<PathBuf> = Vec::new();
    roots.sort_by_key(|path| path.components().count());
    for root in roots {
        if registered.iter().any(|parent| root.starts_with(parent)) {
            continue;
        }
        match watcher.watch(&root, RecursiveMode::Recursive) {
            Ok(()) => registered.push(root),
            Err(error) => warn(
                tx,
                id,
                format!("could not watch {}: {error}", root.display()),
            ),
        }
    }
    if registered.is_empty() {
        return Ok(());
    }

    let debounce = Duration::from_millis(spec.watch_debounce_ms.max(50));
    let mut deadline: Option<Instant> = None;
    loop {
        let event = if let Some(end) = deadline {
            match raw_rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => {
                    if tx.blocking_send(Event::Restart { id }).is_err() {
                        break;
                    }
                    deadline = None;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            let Ok(event) = raw_rx.recv() else { break };
            event
        };
        match event {
            Ok(event) if filters.relevant(&event) => deadline = Some(Instant::now() + debounce),
            Ok(_) => {}
            Err(error) => warn(tx, id, error),
        }
    }
    Ok(())
}

enum WatchRule {
    Literal {
        target: PathBuf,
        present: bool,
    },
    Pattern {
        matcher: GlobMatcher,
        absolute: bool,
    },
}

impl WatchRule {
    fn parse(base: &Path, entry: &str) -> Result<(Self, PathBuf)> {
        let path = Path::new(entry);
        let absolute = path.is_absolute();
        let separator = |component: &str| component.contains(['*', '?', '[', '{']);
        if entry.is_empty() {
            bail!("empty watch path");
        }
        if !separator(entry) {
            let target = base.join(path);
            // Keep watching the nearest existing parent while a literal path is absent.
            let anchor = if target == base {
                target.as_path()
            } else {
                target.parent().unwrap_or(&target)
            };
            let root = anchor
                .ancestors()
                .find(|path| path.is_dir())
                .with_context(|| format!("no watch directory for {}", target.display()))?
                .to_path_buf();
            let present = target.exists();
            return Ok((Self::Literal { target, present }, root));
        }

        let prefix: PathBuf = path
            .components()
            .take_while(|component| !separator(&component.as_os_str().to_string_lossy()))
            .collect();
        let anchor = base.join(prefix);
        let root = anchor
            .ancestors()
            .find(|candidate| candidate.is_dir())
            .with_context(|| format!("no watch directory for {entry:?}"))?;
        let root = if root == anchor && root != base {
            root.parent().unwrap_or(root)
        } else {
            root
        };
        let pattern: PathBuf = path
            .components()
            .filter(|part| *part != Component::CurDir)
            .collect();
        let matcher = GlobBuilder::new(&pattern.to_string_lossy())
            .literal_separator(true)
            .build()
            .with_context(|| format!("invalid watch pattern {entry:?}"))?
            .compile_matcher();
        Ok((Self::Pattern { matcher, absolute }, root.to_path_buf()))
    }

    fn matches(&mut self, path: &Path, relative: Option<&Path>) -> bool {
        match self {
            Self::Literal { target, present } => {
                let direct = path.starts_with(&*target);
                if !direct && !target.starts_with(path) {
                    return false;
                }
                let exists = target.exists();
                let appeared = exists && !*present;
                let disappeared = !exists && *present;
                *present = exists;
                direct || appeared || disappeared
            }
            Self::Pattern {
                matcher,
                absolute: true,
            } => matcher.is_match(path),
            Self::Pattern {
                matcher,
                absolute: false,
            } => relative.is_some_and(|path| matcher.is_match(path)),
        }
    }
}

struct Filters {
    base: PathBuf,
    rules: Vec<WatchRule>,
    ignore: GlobSet,
    project: PathBuf,
    project_ignores: GlobSet,
    respect_gitignore: bool,
    gitignore: HashMap<PathBuf, Gitignore>,
}

impl Filters {
    fn relevant(&mut self, event: &NotifyEvent) -> bool {
        if matches!(event.kind, EventKind::Access(_)) {
            return false;
        }
        if event.paths.iter().any(|path| {
            path.file_name().is_some_and(|name| name == ".gitignore")
                || path.ends_with(".git/info/exclude")
        }) {
            self.gitignore.clear();
        }
        event.paths.iter().any(|path| self.matches(path, event))
    }

    fn matches(&mut self, path: &Path, event: &NotifyEvent) -> bool {
        let relative = path.strip_prefix(&self.base).ok();
        let mut included = false;
        for rule in &mut self.rules {
            included |= rule.matches(path, relative);
        }
        if !included
            || self.ignore.is_match(path)
            || relative.is_some_and(|path| self.ignore.is_match(path))
            || self.project_ignores.is_match(path)
            || path
                .strip_prefix(&self.project)
                .is_ok_and(|path| self.project_ignores.is_match(path))
        {
            return false;
        }

        let git_dir = path
            .ancestors()
            .find(|path| path.file_name().is_some_and(|name| name == ".git"));
        if let Some(git_dir) = git_dir {
            return self.rules.iter().any(
                |rule| matches!(rule, WatchRule::Literal { target, .. } if target.starts_with(git_dir)),
            );
        }
        if !self.respect_gitignore {
            return true;
        }

        let directory = path.is_dir()
            || matches!(
                event.kind,
                EventKind::Remove(notify::event::RemoveKind::Folder)
            );
        let parents: Vec<_> = path
            .parent()
            .into_iter()
            .flat_map(Path::ancestors)
            .collect();
        let Some(root) = parents
            .iter()
            .copied()
            .find(|dir| dir.join(".git").exists())
            .or_else(|| relative.map(|_| self.base.as_path()))
        else {
            return true;
        };
        let mut ignored = false;
        for dir in parents
            .into_iter()
            .rev()
            .filter(|dir| dir.starts_with(root))
        {
            let matcher = self.gitignore.entry(dir.to_path_buf()).or_insert_with(|| {
                let mut builder = GitignoreBuilder::new(dir);
                if dir == root {
                    let exclude = dir.join(".git/info/exclude");
                    if exclude.is_file() {
                        builder.add(exclude);
                    }
                }
                let file = dir.join(".gitignore");
                if file.is_file() {
                    builder.add(file);
                }
                builder.build().unwrap_or_else(|_| Gitignore::empty())
            });
            let state = matcher.matched_path_or_any_parents(path, directory);
            if state.is_ignore() {
                ignored = true;
            } else if state.is_whitelist() {
                ignored = false;
            }
        }
        !ignored
    }
}

fn build_ignores(patterns: &[String], mut warn: impl FnMut(String)) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let trimmed = pattern.trim_end_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        let descendants = format!("{trimmed}/**");
        for candidate in [trimmed, &descendants] {
            match GlobBuilder::new(candidate).literal_separator(true).build() {
                Ok(glob) => {
                    builder.add(glob);
                }
                Err(error) => {
                    warn(format!("invalid ignore pattern {pattern:?}: {error}"));
                    break;
                }
            }
        }
    }
    Ok(builder.build()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_distinguish_recursive_and_single_directory_matches() {
        let base = std::env::current_dir().unwrap();
        let (mut recursive, _) = WatchRule::parse(&base, "**/*.{rs,toml}").unwrap();
        let (mut shallow, _) = WatchRule::parse(&base, "*.rs").unwrap();
        let nested = Path::new("src/main.rs");
        assert!(recursive.matches(&base.join(nested), Some(nested)));
        assert!(!shallow.matches(&base.join(nested), Some(nested)));
        assert!(shallow.matches(&base.join("test.rs"), Some(Path::new("test.rs"))));
    }

    #[test]
    fn ignore_matches_directories_and_descendants() {
        let ignore = build_ignores(&["target".to_string()], |_| panic!("invalid ignore")).unwrap();
        assert!(ignore.is_match("target"));
        assert!(ignore.is_match("target/debug/piperack"));
        assert!(!ignore.is_match("src"));
    }
}
