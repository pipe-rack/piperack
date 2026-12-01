# Upgrading from 0.2.4

- Piperack validates `depends_on` before launch. Correct any unknown process names or dependency cycles.
- Restarts wait for dependencies. Set `restart_ignores_deps = true` per process if manual and watch-triggered restarts need to run with an unavailable dependency.
- Quitting or restarting a group waits for dependents before stopping their dependencies.
- `fail_on_zero = true` marks a natural exit with code zero as a failure. Existing configurations retain successful exits as the default.
- Inline commands accept `piperack --name api -- cargo run`. The earlier form with an extra `--` still works.
- `--kill-others-on-fail` returns an error when a failure triggers shutdown.
- Set `restart_with_deps = true` to restart a service after its dependencies recover.
- Watch entries now support globs, such as `*.go` and `src/**/*.ts`.
- `--kill-others` returns an error when the process that triggered shutdown failed.
- Unknown configuration options now produce warnings and are ignored.
- Readiness checks now time out after 60 seconds by default. Increase `ready_timeout_ms` for slow starts, or set it to `0` to wait indefinitely. Invalid log patterns and port zero fail validation before launch.
- TCP readiness checks warn about occupied ports. If a configured dependent requires the service, Piperack fails the startup instead of using the existing listener as proof of readiness.
- Health checks can monitor running services when configured with `health_check`.
- The watch flag now matches its name. `watch_ignore_gitignore = true` skips Git-ignored paths, and that is the default. If you previously set `true` to see ignored files, change it to `false`.
- Watch entries can name paths that appear after startup. To exclude paths, use project-wide `watch_ignore` or negative watch globs such as `!**/*_test.go`.
- A second Ctrl+C during shutdown force-stops the remaining processes after a one-second grace period. In the TUI, a second `q` also works.
