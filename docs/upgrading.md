# Upgrading from 0.2.4

- Piperack validates `depends_on` before launch. Correct any unknown process names or dependency cycles.
- Restarts wait for dependencies. Set `restart_ignores_deps = true` per process if manual and watch-triggered restarts need to run with an unavailable dependency.
- Quitting or restarting a group waits for dependents before stopping their dependencies.
- `fail_on_zero = true` marks a natural exit with code zero as a failure. Existing configurations retain successful exits as the default.
