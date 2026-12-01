# Usage

## CLI Arguments

You can run Piperack with a configuration file or by defining processes directly on the command line.

### Using a Config File

```bash
piperack
# or
piperack --config my-config.toml
```

### Inline Commands

You can define processes using the `--name` flag followed by the command after `--`.

```bash
piperack --name api -- cargo run --name web -- npm start
```

**Shorthand Mode:**
If you have a list of commands, you can use `--names`.

```bash
piperack --names "api,web" "cargo run" "npm start"
```

**Additional Flags:**

### Global Configuration

| Flag | Description |
| :--- | :--- |
| `--config <path>` | Path to `piperack.toml` configuration file. |
| `--no-config` | Ignore any `piperack.toml` in the current directory. |
| `--max-lines <n>` | Max log lines per process (default: 10,000). |
| `--no-ui` | Run without the TUI (streams output to stdout). |
| `--raw` | In `--no-ui` mode, output raw lines without prefixes. |
| `--prefix <tpl>` | Prefix template (e.g. `[{name}]`). |
| `--prefix-length <n>` | Pad or truncate prefix to length. |
| `--prefix-colors` | Colorize prefixes in non-TUI output. |
| `--timestamp` | Prepend timestamp to each line. |
| `--output <mode>` | Output mode for `--no-ui`: `combined`, `grouped`, `raw`. |
| `--success <policy>` | Exit policy: `first`, `last`, `all`. |
| `--kill-others` | Stop the other processes and return the triggering process’s success or failure. |
| `--kill-others-on-fail` | Stop the other processes and exit with an error if one fails. |
| `--restart-tries <n>` | Max restart attempts for `restart_on_fail`. |
| `--restart-delay-ms <ms>` | Delay before restarting (ms). |
| `--shutdown-sigint-ms <ms>` | Wait after SIGINT before escalating. |
| `--shutdown-sigterm-ms <ms>` | Wait after SIGTERM before force-killing. |
| `--no-input` | Disable input forwarding. |
| `--log-file <tpl>` | Log file template (e.g. `logs/{name}.log`). |

### Grouped output and log files

With `--no-ui --output grouped`, Piperack prints each run once. It keeps the newest `max_lines` lines per process and reports how many older lines it dropped. The TUI status line also reports lines evicted from its scrollback.

Set `--log-file 'logs/{name}.log'` or `log_file` in the configuration to write every line as it arrives, including lines later evicted from memory. Each Piperack invocation opens a fresh file at the configured path.

### Update Hints

By default, Piperack checks GitHub Releases at most once per day and shows a one-line hint if a newer version is available. To disable the check:

```bash
PIPERACK_NO_UPDATE_CHECK=1 piperack
```

### Inline Process Definition

When defining processes inline with `--name <name> ... -- <cmd>`, you can use these flags **before** the `--` separator:

| Flag | Description |
| :--- | :--- |
| `--cwd <path>` | Working directory for the process. |
| `--env <KEY=VAL>` | Set environment variable. |
| `--color <color>` | Override process color. |
| `--follow` / `--no-follow` | Enable/disable auto-follow. |
| `--restart-on-fail` | Restart if the process fails. |
| `--fail-on-zero` | Treat a natural exit with code zero as a failure. |
| `--restart-ignores-deps` | Allow manual and watch-triggered restarts with unavailable dependencies outside the restart group. |
| `--pre <cmd>` | Command to run before the main process. |
| `--watch <path>` | Watch a path or quoted glob for changes. |
| `--watch-ignore <path>` | Ignore a path or glob when watching. |
| `--watch-ignore-gitignore` / `--no-watch-ignore-gitignore` | Respect or bypass Git ignore rules for this process. |
| `--watch-debounce-ms <ms>` | Debounce time for watch events. |

**Example:**
```bash
piperack --name api --cwd ./backend --watch "src/**/*.rs" --watch '!**/*_test.rs' -- cargo run
```

### Shorthand Mode

For quickly running multiple commands, you can use aligned lists.

| Flag | Description |
| :--- | :--- |
| `--names <a,b>` | Comma-separated names. |
| `--cwd <path>` | Working directory (one per name, or one shared). |
| `--env <KEY=VAL>` | Env var (global, or `name:KEY=VAL`, or `index:KEY=VAL`). |
| `--color <color>` | Color (one per name). |
| `--pre <cmd>` | Pre-command (one per name). |

**Example:**
```bash
piperack --names "api,web" --cwd "./api" --cwd "./web" "cargo run" "npm start"
```

## Shutdown and restarts

When Piperack shuts down, it stops dependents before their dependencies. For example, if `web` depends on `api` and `api` depends on `db`, Piperack waits for `web` to stop before signaling `api`, then waits for `api` before signaling `db`. Independent branches can stop in parallel. This applies to Ctrl+C, SIGTERM, quitting the TUI, and shutdown triggered by an exit policy.

During shutdown, wait one second and press Ctrl+C again to force-stop the remaining processes in the same order. In the TUI, pressing `q` again has the same effect. Outside shutdown, Ctrl+C copies the current selection in the TUI.

Restarting a group stops its selected processes in reverse dependency order and starts them in dependency order. Restarting a single process waits for its dependencies to be ready. A dependency failure leaves already-running dependents alone unless a configured exit policy triggers shutdown.

Piperack restores the terminal and starts ordered shutdown if the TUI fails. A forced operating-system kill such as `kill -9` prevents Piperack from running its cleanup.

The log view truncates long lines to fit the terminal width. Copying a selected row preserves its full text. JSON formatting, filtering, searching, and mouse selection use the displayed rows.

## TUI Controls

Once Piperack is running, use these keys to interact with the interface.

### Navigation

| Key | Action |
| :--- | :--- |
| `↑` / `↓` | Select previous/next process. |
| `Tab` | Cycle through processes. |
| `PgUp` / `PgDown` | Scroll logs up/down. |
| `Home` / `End` | Scroll to top/bottom (and follow). |
| `f` | Toggle **Follow** mode (auto-scroll). |
| `t` | Toggle **Timeline** view (merged logs from all processes). |
| `Mouse Click` | Select process. |
| `Mouse Wheel` | Scroll logs. |

### Actions

| Key | Action |
| :--- | :--- |
| `r` | **Restart** the selected process. |
| `R` | **Restart All** processes. |
| `k` | **Kill** the selected process. |
| `e` | **Export** logs of the selected process to a file. |
| `q` or `Ctrl+c` | **Quit** Piperack. |

### View & Search

| Key | Action |
| :--- | :--- |
| `/` | **Search** mode. Type a query to highlight matches. |
| `n` / `N` | Jump to next/previous search match. |
| `F` | **Filter** mode (Show only lines matching query - *Coming Soon*). |
| `j` | Toggle **JSON** pretty-printing. |
| `a` | Toggle **ANSI** stripping (show/hide colors). |
| `?` | Toggle **Help** overlay. |

### Group Actions

| Key | Action |
| :--- | :--- |
| `g` | **Group Restart**. Type a tag name to restart all processes with that tag. |

### Input

| Key | Action |
| :--- | :--- |
| `Enter` | Enter **Input Mode**. Type text and press Enter again to send to the process's stdin. |
