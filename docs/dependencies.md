# Process dependencies

Use `depends_on` to start services after their prerequisites are ready. For example, `web` can wait for `api`, and `api` can wait for `db`. Piperack rejects unknown process names and cycles before launch.

- **Starting.** Piperack waits before running either `pre_cmd` or the main command. A process without a readiness check is ready as soon as it spawns.
- **Successful exit.** A process that reached readiness and then exits with code zero can still satisfy its dependents. This works for one-off tasks such as migrations.
- **Failure.** A process that fails blocks new starts that require it. A running dependent continues unless an exit policy shuts the group down. Set `restart_with_deps = true` to restart the dependent once all of its dependencies are ready again. Piperack will bring back a dependent that failed in the meantime. A manually stopped service stays stopped.
- **Restarting.** Manual, watch-triggered, and automatic restarts wait for dependencies by default. Set `restart_ignores_deps = true` to bypass unavailable dependencies on manual and watch-triggered restarts. Group restarts still wait for dependencies within the selected group. Automatic retries always wait.
- **Stopping.** When multiple processes stop together, each dependency waits for its selected dependents to stop. Independent branches can stop in parallel.

Set `fail_on_zero = true` for a service that should keep running. A natural exit with code zero will then count as a failure and can trigger retries or your exit policy. A requested stop and a successful `pre_cmd` are unaffected.

In the logs, `waiting for db` means the process cannot start until `db` is ready. `not waiting for db` means an explicit restart used `restart_ignores_deps`. See the [example](../examples/dependencies.toml).
