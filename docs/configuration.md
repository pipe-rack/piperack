# Configuration

Piperack is configured via a `piperack.toml` file in your project root. If no configuration file is found, you can pass commands via CLI arguments.

## Automated Configuration (AI Skill)

You can use the official Piperack skill to automatically generate a configuration file based on your project structure. This works with **Gemini, Claude, Cursor, and other agents** that support the `skills` protocol.

1.  **Install the skill**:
    ```bash
    npx skills add pipe-rack/skills
    ```

2.  **Ask your Agent**:
    ```text
    Help me configure piperack for this repo
    ```

The skill will analyze your project (detecting `package.json`, `Cargo.toml`, `docker-compose.yml`, etc.) and propose a complete `piperack.toml` with appropriate ready checks and dependencies.

## Global Options

These options control the overall behavior of Piperack.

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `max_lines` | `integer` | `10000` | Maximum number of log lines to keep in memory per process. |
| `symbols` | `boolean` | `true` | Use Unicode symbols in the TUI. |
| `raw` | `boolean` | `false` | Print unprefixed output with `--no-ui`. |
| `prefix` | `string` | `[{name}]` | Template for log prefixes in non-TUI mode. |
| `prefix_colors` | `boolean` | `false` | Colorize prefixes in non-TUI mode. |
| `timestamp` | `boolean` | `false` | Add timestamps to logs in non-TUI mode. |
| `output` | `string` | `"combined"` | Output mode for non-TUI runs: `combined`, `grouped`, `raw`. |
| `success` | `string` | `"last"` | Exit policy: `first` (exit on first success), `last` (wait for all, fail if last fails), `all` (wait for all). |
| `kill_others` | `boolean` | `false` | If one process exits, stop the others and return its success or failure. |
| `kill_others_on_fail` | `boolean` | `false` | If one process fails (non-zero exit), kill all others. |
| `restart_tries` | `integer` | - | Maximum number of restart attempts (default: infinite). |
| `restart_delay_ms` | `integer` | - | Delay in milliseconds before restarting a process. |
| `shutdown_sigint_ms` | `integer` | `800` | Time to wait after sending SIGINT before escalating. |
| `shutdown_sigterm_ms` | `integer` | `800` | Time to wait after sending SIGTERM before force-killing. |
| `handle_input` | `boolean` | `true` | Enable stdin forwarding. |
| `log_file` | `string` | - | Template for writing logs to files (e.g., `logs/{name}.log`). |
| `watch_ignore` | `list` | `[]` | Watch exclusions for every service, relative to the config directory. |

## Process Configuration

Define processes in the `[[process]]` array. Unknown options are ignored with a warning. Piperack suggests a matching option for common typos.

```toml
[[process]]
name = "api"
cmd = "cargo run"
```

| Option | Type | Description |
| :--- | :--- | :--- |
| `name` | `string` | **Required.** Unique identifier for the process. |
| `cmd` | `string` | **Required.** Command to execute. |
| `cwd` | `string` | Working directory for the process. |
| `env` | `map` | Environment variables (e.g., `{ PORT = "3000" }`). |
| `color` | `string` | Color for the process name (e.g., "blue", "red"). |
| `restart_on_fail` | `boolean` | Restart the process if it exits with a non-zero code. |
| `fail_on_zero` | `boolean` | `false` | Count a natural exit with code zero as a failure. |
| `restart_ignores_deps` | `boolean` | `false` | Allow manual and watch-triggered restarts with unavailable dependencies outside the restart group. |
| `restart_with_deps` | `boolean` | `false` | Restart this service once its failed dependencies are ready again. |
| `follow` | `boolean` | Automatically follow logs when selected (default: `true`). |
| `pre_cmd` | `string` | Command to run *before* starting the main command. |
| `depends_on` | `list` | List of process names that must be ready before this one starts. |
| `tags` | `list` | List of string tags for grouping processes in the UI. |

### Watch Mode

Piperack can restart processes when files change.

```toml
[[process]]
name = "server"
cmd = "go run main.go"
watch = ["**/*.go", "templates/", "!**/*_test.go"]
watch_ignore = ["tmp/"]
watch_ignore_gitignore = true
watch_debounce_ms = 500
```

Watch entries can be literal paths or shell-style globs. For example, `*.go` matches Go files directly in the working directory, while `src/**/*.{ts,tsx}` matches both extensions anywhere under `src`. Prefer a named directory for recursive globs in large projects. A watch entry that cannot be registered produces a warning for that process. Other entries continue watching. A literal path can be absent at startup. Piperack starts watching for changes when the file or directory appears.

Add `watch_ignore` before the first `[[process]]` to exclude paths for the whole project. You can also use a per-process `watch_ignore` list or prefix a watch glob with `!`, such as `!**/*_test.go`. Per-process entries resolve from that service’s working directory. Project-wide entries resolve from the directory containing the config file.

Piperack honors Git ignore rules by default. Set `watch_ignore_gitignore = false` on a process if it needs changes to Git-ignored files. Explicit exclusions still apply.

### Dependency Order

Use `depends_on` to name the services that must be ready before a process starts, including before its `pre_cmd` runs. Each name must match a configured process. Piperack reports unknown names and dependency cycles before starting any commands.

If a process has no readiness check, it is ready when it starts. A process that reaches readiness and exits successfully can still satisfy its dependents. This lets a one-off command such as a database migration use a readiness check and then exit. A failed dependency blocks new starts that require it. Unrelated processes can still start, unless a global exit policy calls for shutdown. When no process can make further progress, `--no-ui` reports a process that could not start and exits with an error.

See [Shutdown and restarts](usage.md#shutdown-and-restarts) for stop ordering.

### Readiness Checks

Define how Piperack knows a process is ready for `depends_on`.

Set `ready_timeout_ms` per service to change the default of 60,000 milliseconds. A value of `0` waits indefinitely. On timeout, Piperack logs the missing condition, stops the service, and applies the configured failure policy. Increase the timeout for services that compile or initialize during startup. Piperack rejects an invalid log regex or a TCP port of zero before launch.

TCP checks accept servers bound to IPv4 or IPv6 loopback. Piperack probes the port before running `pre_cmd` and gives an existing listener up to two seconds to release it. An occupied port produces a warning. If another configured service depends on this process, the occupied port is a startup failure because the check could match the existing listener. Use a log readiness check when a separately managed container is intentionally already listening. Log checks ignore ANSI escapes. Patterns that need an end-of-line assertion wait until the line ends.

**TCP Port:**
```toml
ready_check = { tcp = 8080 }
```

**Log Message (Regex):**
```toml
ready_check = { log = "Listening on port .*" }
```

**Fixed Delay:**
```toml
ready_check = { delay = 5000 } # milliseconds
```

### Health Checks

Health checks are optional and start after readiness. Configure one check per process:

```toml
health_check = { http = "http://localhost:8080/health" }
health_interval_ms = 10000
health_timeout_ms = 5000
health_retries = 3
```

| Check | Healthy when |
| :--- | :--- |
| `{ http = "http://localhost:8080/health" }` | The URL returns a 2xx HTTP status. |
| `{ cmd = "pg_isready" }` | The command exits successfully in the service's working directory and environment. |
| `{ tcp = 8080 }` | A TCP connection reaches the local port. |

The numbers shown above are the defaults. Command checks use the same local project configuration and direct argument handling as `cmd` and `pre_cmd`. Piperack logs failed checks and recoveries. Once a service reaches the configured number of consecutive failures, Piperack stops it and applies the failure and restart policies. A successful check resets the count. HTTP or command checks can detect problems that a TCP connect may miss.

## Example Configuration

```toml
# piperack.toml
prefix_colors = true
kill_others_on_fail = true

[[process]]
name = "db"
cmd = "docker-compose up db"
ready_check = { tcp = 5432 }
tags = ["backend"]

[[process]]
name = "api"
cmd = "npm start"
depends_on = ["db"]
tags = ["backend"]
env = { NODE_ENV = "development" }

[[process]]
name = "web"
cmd = "npm run dev"
tags = ["frontend"]
```
