# Rustama 🦀

A Rust-based TUI (Terminal User Interface) client for Ollama and cloud AI models with agentic capabilities.

## Overview

Rustama is a modern, terminal-based interface for interacting with [Ollama](https://ollama.ai/) models and cloud AI providers. Built with Rust, it provides a responsive TUI experience with support for agentic interactions, allowing you to leverage local and remote language models directly from your terminal.

## Features

- 🎨 **Modern TUI Interface** - Built with [ratatui](https://github.com/ratatui-org/ratatui), with mouse support, a menu bar (File / Edit / View / Help), and dialog-based workflows
- ⚡ **Async/Await Support** - Powered by [tokio](https://tokio.rs/) for responsive interactions
- 🤖 **Agentic Mode** - Tool-based agent interactions with configurable tool rounds
- ☁️ **Cloud Model Support** - Connect to OpenAI-compatible APIs (Mistral, Moonshot, etc.)
- 📡 **Streaming Responses** - Real-time streaming of model outputs, including thinking/reasoning traces
- 📝 **Markdown Rendering** - Full markdown support with syntax highlighting
- 🎛️ **Per-Model Parameters** - Temperature, top-p, top-k, penalties, seed, reasoning effort and more, configured per model
- 💾 **Session Management** - Save, load, and manage chat sessions
- 🖥️ **Embedded Interactive Terminal** - Real PTY panel: REPLs, TUIs, ssh, full-screen apps all work — both you and the model can drive it with keystrokes
- 📋 **Clipboard Integration** - Copy/paste support, including X11 primary selection for mouse-selected text
- 📊 **Token Usage Stats** - Prompt/response token counts displayed per message
- 🔧 **Highly Configurable** - INI-style configuration with sane defaults

## Requirements

- Rust 2024 edition or later
- Ollama service running locally or remotely (for local models)
- Terminal with support for modern ANSI escape codes

## Installation

1. Clone the repository:
```bash
git clone https://github.com/walley/Rustama.git
cd Rustama
```

2. Build the project:
```bash
cargo build --release
```

3. Run Rustama:
```bash
cargo run --release
```

## Configuration

Rustama uses INI-style configuration files stored in `~/.config/rustama/`. On first run, default configuration files are created automatically.

Ready-to-copy examples of every file live in [`config.example/`](config.example/) — they contain placeholder data only (no real keys). Copy them into the config directory and fill in your own values, or let Rustama generate the defaults and edit them in place.

| File | Purpose |
|------|---------|
| `rustama.conf` | Main application settings |
| `models_ollama.conf` | Per-model sampling parameters for Ollama models (renamed from `model_params.conf`) |
| `models_cloud.conf` | Cloud model definitions + their parameters (renamed from `cloud_models.conf`) |

Session files live separately in `$DOCUMENTS/rustama/` (see [Session Files](#session-files)).

### Main Configuration: `~/.config/rustama/rustama.conf`

This is the primary configuration file. All options are optional — defaults are used for any missing values.

```ini
# Ollama API URL
ollama_url = http://localhost:11434

# Default model to use on startup
model = llama3.2:3b

# Default file path for saving output
save_path = output.md

# Enable agentic mode on startup (true/false)
agentic = true

# HTTP request timeout in seconds
timeout_secs = 300

# Enable logging on startup (true/yes/on or false/no/off)
logging = true

# Log file path
logfile = rustama.log

# System prompt sent with every conversation
system_prompt = You are a coding assistant with access to tools.

# HTTP proxy URL (optional — set to "off" or leave commented to disable)
# proxy = http://proxy:8080

# Max agentic tool rounds per request (default: 100)
max_tool_rounds = 100

# Max automatic silent continuation requests per user turn (0 disables, default: 10)
max_auto_continues = 10

# Max API retries on 429/rate-limit errors (1–50, default: 10)
max_retries = 10

# Terminal output width percentage (20–80, default: 40)
terminal_width_pct = 40

# Justify paragraphs in output (true/false, default: false)
justify = false

# Enable the LSP client (rust-analyzer) for the agentic LSP tools (default: false)
lsp = false

# LSP server binary — a name on $PATH or an absolute path (default: rust-analyzer)
lsp_server = rust-analyzer

# LSP workspace root. Leave empty to auto-detect: the directory containing
# save_path (when it has one), else the directory Rustama was launched from.
lsp_workspace =

# Append fresh rust-analyzer diagnostics to edit_file/write_file results on
# .rs files (default: true)
lsp_auto_diagnostics = true
```

> **Note:** Sampling parameters (`temperature`, `top_p`, `top_k`, etc.) are **per-model** now — see `models_ollama.conf` and `models_cloud.conf` below. Legacy global values left in `rustama.conf` are migrated into the `[default]` section of `models_ollama.conf` automatically.

#### Configuration Options Reference

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `ollama_url` | string | `http://localhost:11434` | URL of the Ollama API endpoint |
| `model` | string | `llama3.2:3b` | Default model to use on startup |
| `save_path` | string | `output.md` | Default file path for saving chat output |
| `agentic` | bool | `true` | Enable agentic mode on startup |
| `timeout_secs` | integer | `300` | HTTP request timeout in seconds |
| `logging` | bool | `true` | Enable session logging on startup |
| `logfile` | string | `rustama.log` | Path to the log file |
| `system_prompt` | string | (coding assistant prompt) | System prompt sent with every conversation |
| `proxy` | string | _(none)_ | HTTP proxy URL; set to `off`, `none`, or `false` to disable |
| `max_tool_rounds` | integer | `100` | Maximum agentic tool call rounds per request |
| `max_auto_continues` | integer | `10` | Maximum automatic silent continuation requests per user turn (`0` disables) |
| `max_retries` | integer | `10` | Maximum API retries on rate-limit errors (1–50) |
| `terminal_width_pct` | integer | `40` | Percentage of terminal width for the output panel (20–80) |
| `justify` | bool | `false` | Justify text paragraphs in the output pane |
| `lsp` | bool | `false` | Enable the LSP client (rust-analyzer) powering the LSP agentic tools |
| `lsp_server` | string | `rust-analyzer` | LSP server binary — a name on `$PATH` or an absolute path |
| `lsp_workspace` | string | _(empty)_ | LSP workspace root. **Resolution order when empty:** the directory containing `save_path` (when `save_path` includes one that exists), else **the directory Rustama was executed from** |
| `lsp_auto_diagnostics` | bool | `true` | Append fresh rust-analyzer diagnostics to `edit_file`/`write_file` tool results for `.rs` files |

Boolean values accept: `true`, `yes`, `on`, `1` (and `false`, `no`, `off` for false).

### Per-Model Parameters: `~/.config/rustama/models_ollama.conf`

Sampling/generation parameters for Ollama models. The `[default]` section applies to every model; a named section starts from those defaults and overrides what it sets.

```ini
# Per-model parameters for Ollama models
# [default] applies to every model; a named section overrides it.

[default]
temperature = 1.0
top_p = 0.9
top_k = 40
frequency_penalty = 0.0
presence_penalty = 0.0

[llama3.2:3b]
temperature = 0.7
reasoning_effort = medium

[qwen3:8b]
seed = 42
max_output_tokens = 8192
```

#### Model Parameter Keys

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `temperature` | float | `1.0` | Sampling temperature (0.0–2.0) |
| `top_p` | float | `0.9` | Top-p (nucleus) sampling (0.0–1.0) |
| `top_k` | integer | `40` | Top-k sampling (1–100) |
| `frequency_penalty` | float | `0.0` | Frequency penalty (−2.0–2.0) |
| `presence_penalty` | float | `0.0` | Presence penalty (−2.0–2.0) |
| `max_output_tokens` | integer | _(provider default)_ | Max output tokens; `off`/`none` to unset |
| `reasoning_effort` | string | _(unset)_ | `low`, `medium`, `high`, or `on`/`off` to toggle thinking. Put a Cisco-style prefix in front of the parameter to control when it is sent: `no reasoning_effort` (never send it) or `once reasoning_effort = high` (on the session's first request and each silent auto-restart) |
| `tool_choice` | string | `auto` | Cloud only: `auto`, `none`, or `required` |
| `seed` | integer | _(unset)_ | Sampling seed; `off`/`none` to unset |

Keys not recognized by a given backend are simply not sent.

### Cloud Models Configuration: `~/.config/rustama/models_cloud.conf`

Define cloud-hosted models (OpenAI-compatible APIs) in a separate configuration file. Each model gets its own `[section]`. The optional `[default]` section applies to every cloud model; parameters not set in a model section fall back to it, then to the `[default]` section of `models_ollama.conf` (except `max_output_tokens`, which defaults to `16384` for cloud models).

```ini
# Cloud models configuration
# Required fields per section: api_url, api_key
# Optional: api_model, plus any model parameter key

[default]
tool_choice = auto
reasoning_effort = high
temperature = 1
top_p = 0.9
top_k = 40
frequency_penalty = 0
presence_penalty = 0

[mistral-small]
api_url = https://api.mistral.ai/v1/chat/completions
api_key = YOUR_MISTRAL_API_KEY

[kimi-k3]
api_url = https://api.moonshot.ai/v1/chat/completions
api_key = YOUR_MOONSHOT_API_KEY
api_model = moonshot-v1-8k
max_output_tokens = 16384
temperature = 0.6
reasoning_effort = high
```

#### Cloud Model Options

| Field | Required | Default | Description |
|-------|----------|---------|-------------|
| `api_url` | yes | — | The chat completions endpoint URL |
| `api_key` | yes | — | API authentication key (sections with `YOUR_...` placeholders are ignored) |
| `api_model` | no | section name | Actual model name sent to the API |
| `max_output_tokens` | no | `16384` | Maximum output tokens per response |
| `tool_choice` | no | `auto` | How tools are selected: `auto`, `none`, or `required` (cloud only) |
| `reasoning_effort` | no | `high` | Reasoning level: `low`, `medium`, or `high` (cloud only). Prefix in front of the key with `no` (never send) or `once` (first request and silent auto-restarts only) — e.g. `once reasoning_effort = high` for Mistral Large on NVIDIA NIM, which rejects `reasoning_effort` on ordinary follow-up requests |
| _(any other model parameter key)_ | no | `[default]` section | Per-model overrides (temperature, penalties, seed, …) |

Cloud models appear in the model picker alongside local Ollama models. Use `/model` or `/list` to browse and switch between them.

### Runtime Configuration (Slash Commands)

Many settings can be viewed or changed at runtime using slash commands:

| Command | Description |
|---------|-------------|
| `/help` | Show all available commands |
| `/config` | Show current configuration |
| `/status` | Show session status |
| `/model <name>` | Switch to a different model (no arg opens picker dialog) |
| `/use <name>` | Alias for `/model` |
| `/list` | List available models |
| `/tools` | List available agentic tools |
| `/system` | Show current system prompt |
| `/setsystem <text>` | Set system prompt (persisted to config; no arg clears) |
| `/temp <n>` | Set temperature (0.0–2.0) |
| `/topp <n>` | Set top-p (0.0–1.0) |
| `/topk <n>` | Set top-k (1–100) |
| `/fpen <n>` | Set frequency penalty (−2.0–2.0) |
| `/ppen <n>` | Set presence penalty (−2.0–2.0) |
| `/effort <level>` | Set reasoning effort (`low`/`medium`/`high`/`on`/`off`/`none`) |
| `/maxtokens <n>` | Set max output tokens (or `/maxtokens off`) |
| `/seed <n>` | Set sampling seed (or `/seed off`) |
| `/maxrounds <n>` | Set max agentic tool rounds (default: 100) |
| `/ctx <n>` | Set context window / `num_ctx` for Ollama models (`auto` to auto-detect, `off` to disable) |
| `/proxy <url>` | Set HTTP proxy (`/proxy off` disables) |
| `/log` | Toggle logging on/off |
| `/justify` | Toggle paragraph justification |
| `/session new` | Start a new session (autosaves the current one) |
| `/session save` | Save current session |
| `/session rename <name>` | Rename current session |
| `/session load <name>` | Load a saved session |
| `/workspace <dir>` | Show or set the LSP workspace root (restarts rust-analyzer); `/workspace off` stops the server |
| `/status` | Show app status |
| `/usage` | Session token usage and cost estimate |
| `/quit` | Exit Rustama (aliases: `/q`, `/exit`) |

Parameter changes made at runtime apply to the currently selected model and are persisted to its section in `models_ollama.conf` / `models_cloud.conf`.

### Menu Bar & Settings Dialog

Press **F9** (or click the menu bar) to open the menu:

- **File** — Load, Save, Export…, Exit
- **Edit** — Set Model, Agentic Mode, Settings…
- **View** — Terminal
- **Help** — About

The **Settings** dialog provides a GUI-based editor for proxy, Ollama URL, temperature, top-p, top-k, frequency/presence penalties, max output tokens, reasoning effort, max tool rounds, max retries, and text justification. Changes are saved to the appropriate config files when you press **Save**.

## Usage

Once running, Rustama provides a terminal interface for:
- Sending prompts to Ollama or cloud models
- Receiving and streaming responses in real-time with markdown rendering (including thinking/reasoning traces for models that support it)
- Managing conversation history and sessions
- Using agentic modes with tool-based interactions
- Switching between local and cloud models on the fly
- Selecting output text with the mouse (copied to the X11 primary selection) and copying with `Ctrl+C`

### Keyboard Shortcuts

| Key | Action |
|-----|--------|
| `F7` | Stop the in-flight request (streaming answer, tool round, or retry countdown) — partial text is kept |
| `F8` | Open embedded terminal (starts a shell) / close it when running — keybar shows "Term" / "CloseTerm" |
| `F9` | Open menu |
| `F10` | Quit |
| `F6` | Focus embedded terminal |
| `Tab` | Open menu (output pane) / autocomplete model name (input) |
| `Ctrl+S` | Save / export session |
| `Ctrl+T` | Toggle embedded terminal panel (starts a shell if not running) |
| `Ctrl+Shift+←` / `Ctrl+Shift+→` | Shrink / grow terminal panel width |
| `Enter` | Send message (input) / enter input mode (output pane) |
| `Alt+Enter` | Insert newline in input |
| `Ctrl+A` | Select all input text |
| `Ctrl+C` | Copy selection (output) / copy input text |
| `Ctrl+V` | Paste from clipboard into input |
| `↑` `↓` `PgUp` `PgDn` `Home` `End` | Scroll output |
| any printable key | Focus input and start typing |
| Mouse drag | Select output text (copied to X primary selection) |
| Mouse scroll | Scroll output |

## Agentic Tools

When agentic mode is enabled, the model can use these tools:

### File & Shell Tools

| Tool | Description |
|------|-------------|
| `read_file` | Read contents of a file |
| `write_file` | Create or overwrite a file |
| `edit_file` | Search-and-replace edit in a file — the result includes a unified diff of the change (rendered `+`green / `-`red in the chat) |
| `bash` | Execute a shell command |
| `list_files` | List directory contents |
| `search_files` | Find files by glob pattern |
| `search_content` | Search file contents with regex |

### Web Tools

| Tool | Description |
|------|-------------|
| `fetch_url` | Fetch content from a URL via HTTP/HTTPS GET request |
| `web_search` | Search the web using DuckDuckGo |

### Terminal Handling Tools

These tools manage a fully interactive terminal session inside Rustama. The terminal is a **real PTY** (pseudo-terminal) with vt100 screen emulation, so interactive programs work: REPLs (`python3`, `node`), readline apps, pagers (`less`), editors (`vim`), `ssh`, `top`, and even full-screen TUIs — you can run Rustama itself inside it. The terminal panel becomes visible in the UI so you can observe the session in real time.

| Tool | Description |
|------|-------------|
| `terminal_open` | Open a terminal session and run a command (e.g. `npm run dev`, `cargo build`, `python3`). Returns a `cursor` for incremental reads |
| `terminal_send` | Send input (keystrokes) to the running session. Input is written **exactly as given — nothing is appended**; include the Enter key yourself (`\r`) to submit a line, e.g. `ls -la\r`. For TUI apps send bare keystrokes with no newline (`q`, `\u001bOB`…). Backslash escapes are decoded into real control bytes before sending: Enter = `\r`, Ctrl+C = `\u0003`, arrows = `\u001b[A/B/C/D`, Tab = `\t`, Escape = `\u001b`, F-keys = `\u001bOP`…, PgUp/PgDn = `\u001b[5~`/`\u001b[6~` |
| `terminal_read` | Read output. Returns `output` (new raw output since `cursor`), `cursor`, `gap`, plus **`screen`** — the current rendered terminal screen as text (like a screenshot — use it to see what interactive/full-screen programs are showing) and `screen_cursor` (cursor row/col) |
| `terminal_close` | Close the session, hide the panel, and kill the running process |

Typical workflow: `terminal_open` → `terminal_read` (check `screen`/`output`) → `terminal_send` (interact, incl. special keys) → `terminal_close`.

### Interactive Use

You can also drive the terminal yourself:

| Key | Action |
|-----|--------|
| `F8` | Open the terminal (starts a shell) / close it when running |
| `F6` | Focus the terminal (starts a shell if not running) — all keystrokes go to the PTY |
| `Ctrl+G` or `F8` | Close the terminal (while focused) |
| `Ctrl+T` | Hide/show the panel (keeps the session running) |
| Click panel | Grab terminal focus |

While focused, the panel border turns green and every key (letters, arrows, F-keys, Ctrl/Alt combos, PgUp/PgDn…) is forwarded to the program running in the terminal.

### LSP Tools (rust-analyzer)

These tools give the model real IDE code intelligence via the [rust-analyzer](https://rust-analyzer.github.io/) language server — compiler feedback, navigation, and completion for Rust code.

**Setup:** requires `lsp = true` in `rustama.conf` and a rust-analyzer binary installed (`lsp_server` selects it; it must be on `$PATH` or an absolute path). The server is rooted at the **LSP workspace**:

1. `lsp_workspace` in the config (when set), else
2. the directory containing `save_path` (when it has one that exists), else
3. **the directory Rustama was launched from** (with the default `save_path = output.md`, the workspace is simply the launch directory).

Switch at runtime with `/workspace <dir>` (restarts the server on the new root) or stop it with `/workspace off`.

| Tool | Description |
|------|-------------|
| `lsp_diagnostics` | Compiler diagnostics for a `.rs` file (`path`, optional `severity` filter: error/warning/hint/info). No `path` → workspace-wide summary. **Auto-feedback:** a successful `edit_file`/`write_file` on a `.rs` file automatically appends fresh diagnostics to the tool result, so the model sees and fixes its own type errors |
| `lsp_definition` | Jump to the definition of the symbol at `path`/`line`/`column` (1-based) — returns the target file, line, column, and a source excerpt |
| `lsp_symbol_info` | Hover info for the symbol at a position — type signature and doc comment |
| `lsp_references` | All references to the symbol at a position (optional `include_declaration`, default true) — file/line/column plus a source excerpt per hit |
| `lsp_completion` | Code completions at a cursor position — candidate labels with type detail |

> **Scope note:** rust-analyzer only analyzes files inside the workspace root that belong to its crate graph — a scratch file elsewhere (e.g. in `/tmp`) returns no diagnostics. For compile feedback on out-of-workspace files use the `bash` tool with `cargo check`/`rustc`, or move the file inside the workspace.

The agentic loop continues until the model stops making tool calls or `max_tool_rounds` is reached.

## Session Files

Sessions are stored as JSON in `$DOCUMENTS/rustama/<session_id>.session.rustama`, where `$DOCUMENTS` is resolved via `xdg-user-dir DOCUMENTS` (falling back to `~/rustama` when XDG user dirs are unavailable). Use the save/load dialogs, the File menu, or `/session` commands to manage them.

## License

This project is licensed under the **GNU Affero General Public License v3.0** (AGPL-3.0).

See the [LICENSE](LICENSE) file for details.

## Contributing

Contributions are welcome! Please feel free to open issues or submit pull requests.

## Resources

- [Ollama Documentation](https://ollama.ai/)
- [ratatui Documentation](https://docs.rs/ratatui/)
- [Tokio Documentation](https://tokio.rs/tokio/tutorial)

---

Built with ❤️ in Rust YAY!
