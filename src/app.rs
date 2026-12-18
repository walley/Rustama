use crate::ui::{
    ActiveMenu, Button, DialogDropdownState, DialogHit, FileActionDialog, MainMenu, MenuAction,
    Theme,
};
use arboard::Clipboard;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::text::Line;
use ratatui_textarea::TextArea;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;

use crate::config::{
    CloudModel, CloudProvider, Config, ModelParams, ModelParamsStore, ModelsConfFiles, ParamSend,
    ReasoningParam, find_conf_file, load_agents_md, load_cloud_models_with_base, load_model_params,
    read_models_conf_files, save_model_params,
};
use crate::tools::{cap_tool_result, execute_tool_call, get_tool_definitions, parse_text_tool_calls};
pub use crate::spinners::SPINNERS;

#[derive(Debug, Clone, PartialEq)]
pub enum InputMode {
    Normal,
    Input,
    Menu,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Focus {
    Output,
    Input,
    /// Keyboard focus is on the embedded terminal: every key is forwarded
    /// to the PTY (except Ctrl+~, which leaves this mode).
    Terminal,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ModelDialogFocus {
    List,
    Confirm,
    Cancel,
}

/// Workflow mode: how the assistant behaves and which system prompt /
/// tool set it gets.
///
/// * `Chat` — plain conversation, no system prompt, no tools.
/// * `Coder` — the former "agentic" mode: coding system prompt and the
///   full tool set.
/// * `Assistant` — general helpful assistant: its own system prompt and
///   the non-coding tools (read/search/fetch/web — no file editing,
///   shell, terminal, or LSP).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatMode {
    Chat,
    Coder,
    Assistant,
}

impl ChatMode {
    pub const ALL: [ChatMode; 3] = [ChatMode::Chat, ChatMode::Coder, ChatMode::Assistant];

    pub fn label(self) -> &'static str {
        match self {
            ChatMode::Chat => "Chat",
            ChatMode::Coder => "Coder",
            ChatMode::Assistant => "Assistant",
        }
    }

    /// Config key value (`mode = ...` in rustama.conf).
    pub fn config_key(self) -> &'static str {
        match self {
            ChatMode::Chat => "chat",
            ChatMode::Coder => "coder",
            ChatMode::Assistant => "assistant",
        }
    }

    pub fn from_config_key(key: &str) -> Option<ChatMode> {
        match key {
            "chat" => Some(ChatMode::Chat),
            "coder" => Some(ChatMode::Coder),
            "assistant" => Some(ChatMode::Assistant),
            _ => None,
        }
    }

    /// Short description shown in the Workflow dialog.
    pub fn description(self) -> &'static str {
        match self {
            ChatMode::Chat => "Plain conversation, no tools",
            ChatMode::Coder => "Coding agent with the full tool set",
            ChatMode::Assistant => "Helpful assistant, non-coding tools only",
        }
    }

    /// Does this mode attach tool definitions to requests (and run the
    /// agentic tool-call loop)?
    pub fn uses_tools(self) -> bool {
        !matches!(self, ChatMode::Chat)
    }
}

// ─── F4 edit mode markers ───

/// Which marker a click landed on. Hit regions are recorded from the
/// actual rendered spans, not reconstructed from guessed columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditMarker {
    Edit,
    Delete,
}

/// Screen-space rectangle occupied by one edit-mode marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditMarkerHit {
    pub msg: usize,
    pub marker: EditMarker,
    pub x: u16,
    pub y: u16,
    pub width: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WorkflowDialogFocus {
    List,
    Confirm,
    Cancel,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FileDialogFocus {
    List,
    Open,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FileDialogMode {
    AttachFile,
    LoadSession,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SaveDialogMode {
    SaveSession,
    ExportChat,
}

/// Which control of the theme-selection dialog has focus. The buttons
/// are (in display order) Cancel / Preview / Load / Default.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ThemeDialogFocus {
    List,
    Preview,
    Load,
    Default,
    Cancel,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SaveDialogFocus {
    Path,
    Format,
    Save,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SettingsFocus {
    Proxy,
    OllamaUrl,
    Temperature,
    TopP,
    TopK,
    FrequencyPenalty,
    PresencePenalty,
    MaxTokens,
    ReasoningEffort,
    MaxToolRounds,
    MaxRetries,
    NumCtx,
    Justify,
    Save,
    Cancel,
}

impl SettingsFocus {
    /// Field order used by Tab/BackTab and Up/Down navigation.
    const ORDER: [SettingsFocus; 15] = [
        SettingsFocus::Proxy,
        SettingsFocus::OllamaUrl,
        SettingsFocus::Temperature,
        SettingsFocus::TopP,
        SettingsFocus::TopK,
        SettingsFocus::FrequencyPenalty,
        SettingsFocus::PresencePenalty,
        SettingsFocus::MaxTokens,
        SettingsFocus::ReasoningEffort,
        SettingsFocus::MaxToolRounds,
        SettingsFocus::MaxRetries,
        SettingsFocus::NumCtx,
        SettingsFocus::Justify,
        SettingsFocus::Save,
        SettingsFocus::Cancel,
    ];

    fn next(self) -> SettingsFocus {
        let idx = Self::ORDER.iter().position(|f| *f == self).unwrap_or(0);
        Self::ORDER[(idx + 1) % Self::ORDER.len()]
    }

    fn prev(self) -> SettingsFocus {
        let idx = Self::ORDER.iter().position(|f| *f == self).unwrap_or(0);
        Self::ORDER[(idx + Self::ORDER.len() - 1) % Self::ORDER.len()]
    }

    fn is_text_field(self) -> bool {
        matches!(
            self,
            SettingsFocus::Proxy
                | SettingsFocus::OllamaUrl
                | SettingsFocus::Temperature
                | SettingsFocus::TopP
                | SettingsFocus::TopK
                | SettingsFocus::FrequencyPenalty
                | SettingsFocus::PresencePenalty
                | SettingsFocus::MaxTokens
                | SettingsFocus::ReasoningEffort
                | SettingsFocus::MaxToolRounds
                | SettingsFocus::MaxRetries
                | SettingsFocus::NumCtx
        )
    }
}

/// Which control of the LSP dialog has focus.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LspDialogFocus {
    LspEnabled,
    LspServer,
    LspWorkspace,
    LspAutoDiagnostics,
    KotlinLspEnabled,
    KotlinLspServer,
    KotlinLspWorkspace,
    Save,
    Cancel,
}

impl LspDialogFocus {
    /// Field order used by Tab/BackTab and Up/Down navigation.
    const ORDER: [LspDialogFocus; 9] = [
        LspDialogFocus::LspEnabled,
        LspDialogFocus::LspServer,
        LspDialogFocus::LspWorkspace,
        LspDialogFocus::LspAutoDiagnostics,
        LspDialogFocus::KotlinLspEnabled,
        LspDialogFocus::KotlinLspServer,
        LspDialogFocus::KotlinLspWorkspace,
        LspDialogFocus::Save,
        LspDialogFocus::Cancel,
    ];

    fn next(self) -> LspDialogFocus {
        let idx = Self::ORDER.iter().position(|f| *f == self).unwrap_or(0);
        Self::ORDER[(idx + 1) % Self::ORDER.len()]
    }

    fn prev(self) -> LspDialogFocus {
        let idx = Self::ORDER.iter().position(|f| *f == self).unwrap_or(0);
        Self::ORDER[(idx + Self::ORDER.len() - 1) % Self::ORDER.len()]
    }

    fn is_text_field(self) -> bool {
        matches!(
            self,
            LspDialogFocus::LspServer
                | LspDialogFocus::LspWorkspace
                | LspDialogFocus::KotlinLspServer
                | LspDialogFocus::KotlinLspWorkspace
        )
    }

    pub fn is_toggle(self) -> bool {
        matches!(
            self,
            LspDialogFocus::LspEnabled
                | LspDialogFocus::LspAutoDiagnostics
                | LspDialogFocus::KotlinLspEnabled
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ChatMessage {
    User {
        text: String,
        /// Creation time "DD-MM-YYYY, HH:MM:SS"; empty on legacy
        /// (pre-timestamp) session files.
        #[serde(default)]
        ts: String,
    },
    Assistant {
        text: String,
        #[serde(default)]
        ts: String,
    },
    System {
        text: String,
        #[serde(default)]
        ts: String,
    },
    App {
        text: String,
        #[serde(default)]
        ts: String,
    },
    Thinking {
        text: String,
        #[serde(default)]
        ts: String,
    },
    FileContent {
        name: String,
        content: String,
        #[serde(default)]
        ts: String,
    },
    ToolCall {
        name: String,
        arguments: String,
        tool_call_id: Option<String>,
        #[serde(default)]
        ts: String,
    },
    ToolResult {
        name: String,
        content: String,
        tool_call_id: Option<String>,
        #[serde(default)]
        ts: String,
    },
}

impl ChatMessage {
    /// Current local time as "DD-MM-YYYY, HH:MM:SS".
    pub fn now_ts() -> String {
        chrono::Local::now().format("%d-%m-%Y, %H:%M:%S").to_string()
    }

    /// The message's timestamp ("" when a legacy session file has none).
    pub fn ts(&self) -> &str {
        match self {
            Self::User { ts, .. }
            | Self::Assistant { ts, .. }
            | Self::System { ts, .. }
            | Self::App { ts, .. }
            | Self::Thinking { ts, .. }
            | Self::FileContent { ts, .. }
            | Self::ToolCall { ts, .. }
            | Self::ToolResult { ts, .. } => ts,
        }
    }

    // Auto-stamping constructors — every site below uses these so no
    // message can ever be created without its timestamp.

    pub fn user(text: String) -> Self {
        Self::User { text, ts: Self::now_ts() }
    }
    pub fn assistant(text: String) -> Self {
        Self::Assistant { text, ts: Self::now_ts() }
    }
    /// Unused today (system messages only come from session files) but
    /// kept for symmetry with the other auto-stamping constructors.
    #[allow(dead_code)]
    pub fn system(text: String) -> Self {
        Self::System { text, ts: Self::now_ts() }
    }
    pub fn app(text: String) -> Self {
        Self::App { text, ts: Self::now_ts() }
    }
    pub fn thinking(text: String) -> Self {
        Self::Thinking { text, ts: Self::now_ts() }
    }
    pub fn file_content(name: String, content: String) -> Self {
        Self::FileContent { name, content, ts: Self::now_ts() }
    }
    pub fn tool_call(name: String, arguments: String, tool_call_id: Option<String>) -> Self {
        Self::ToolCall { name, arguments, tool_call_id, ts: Self::now_ts() }
    }
    pub fn tool_result(name: String, content: String, tool_call_id: Option<String>) -> Self {
        Self::ToolResult { name, content, tool_call_id, ts: Self::now_ts() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ExportFormat {
    Markdown,
    PlainText,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenStats {
    pub prompt_tokens: u64,
    pub response_tokens: u64,
    pub cached_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_duration_ms: u64,
    pub tokens_per_sec: f64,
}

impl TokenStats {
    /// Sums another request's usage into `self` (session totals).
    /// Rates are meaningless once summed, so they are not accumulated.
    fn accumulate(&mut self, other: &TokenStats) {
        self.prompt_tokens += other.prompt_tokens;
        self.response_tokens += other.response_tokens;
        self.cached_tokens += other.cached_tokens;
        self.reasoning_tokens += other.reasoning_tokens;
        self.total_duration_ms += other.total_duration_ms;
    }

    fn has_usage(&self) -> bool {
        self.prompt_tokens > 0 || self.response_tokens > 0
    }
}

#[derive(Debug, Clone)]
pub enum StreamChunk {
    Text(String),
    Thinking(String),
    Done(TokenStats),
    Error(String),
    RetryPaused(String),
    StatusTick(String),
    ToolCalls(Vec<serde_json::Value>),
    Truncated(String),
    /// Token usage mid-stream (e.g. attached to the finish chunk before
    /// tool calls are executed). `check_responses` folds it into the stats
    /// that the next `Done`/`ToolCalls` transition reports.
    Stats(TokenStats),
}

const TERMINAL_RAW_LOG_MAX: usize = 256 * 1024;

/// Raw output log of the PTY. Kept alongside the vt100 screen state so the
/// model-facing `terminal_read` tool keeps its cursor-based incremental read
/// API (the vt100 screen alone cannot provide a stable byte cursor).
///
/// The cursor counts *characters*, not bytes: the PTY stream contains ANSI
/// escapes and multibyte UTF-8, and a byte-accurate cursor would require
/// either storing raw bytes (breaking the string API) or risking
/// mid-codepoint splits. Char-based cursors keep every offset a valid
/// boundary by construction.
pub struct TerminalBuffer {
    /// Raw output received from the PTY (ANSI escapes included), drained
    /// from the front when it exceeds [`TERMINAL_RAW_LOG_MAX`] chars.
    pub content: String,
    /// Total chars ever written (monotonic cursor).
    pub total_bytes_written: u64,
    /// Chars discarded from the front of `content` so far.
    pub buffer_start_offset: u64,
}

impl TerminalBuffer {
    pub fn new() -> Self {
        TerminalBuffer {
            content: String::new(),
            total_bytes_written: 0,
            buffer_start_offset: 0,
        }
    }

    fn push(&mut self, text: &str) {
        let chars = text.chars().count() as u64;
        self.total_bytes_written += chars;
        self.content.push_str(text);
        let len = self.content.chars().count() as u64;
        if len as usize > TERMINAL_RAW_LOG_MAX {
            let drain_to = (len as usize) - TERMINAL_RAW_LOG_MAX / 2;
            let byte_idx = self
                .content
                .char_indices()
                .nth(drain_to)
                .map_or(self.content.len(), |(i, _)| i);
            self.buffer_start_offset += drain_to as u64;
            self.content = self.content.split_off(byte_idx);
        }
    }

    /// Char offset → byte index (always on a char boundary, clamped).
    fn byte_idx(&self, char_off: usize) -> usize {
        self.content
            .char_indices()
            .nth(char_off)
            .map_or(self.content.len(), |(i, _)| i)
    }

    pub fn read_incremental(&self, cursor: Option<u64>) -> serde_json::Value {
        let total = self.total_bytes_written;
        let start = self.buffer_start_offset;
        let char_len = self.content.chars().count();

        let tail = |content: &str| -> String {
            let n = content.chars().count();
            if n > 4000 {
                let skip_bytes = content
                    .char_indices()
                    .nth(n - 4000)
                    .map_or(0, |(i, _)| i);
                content[skip_bytes..].to_string()
            } else {
                content.to_string()
            }
        };

        match cursor {
            None => {
                let output = tail(&self.content);
                serde_json::json!({
                    "output": output,
                    "cursor": total,
                    "gap": false,
                })
            }
            Some(c) => {
                if c > total {
                    // Cursor is ahead of what's been written — invalid/stale cursor
                    serde_json::json!({
                        "output": "",
                        "cursor": total,
                        "gap": false,
                        "error": format!("Invalid cursor {}: beyond total chars written ({})", c, total),
                    })
                } else if c == total {
                    // Exactly at the end — nothing new
                    serde_json::json!({
                        "output": "",
                        "cursor": total,
                        "gap": false,
                    })
                } else if c >= start {
                    let offset = (c - start) as usize;
                    let output = if offset < char_len {
                        self.content[self.byte_idx(offset)..].to_string()
                    } else {
                        String::new()
                    };
                    serde_json::json!({
                        "output": output,
                        "cursor": total,
                        "gap": false,
                    })
                } else {
                    let output = tail(&self.content);
                    serde_json::json!({
                        "output": output,
                        "cursor": total,
                        "gap": true,
                    })
                }
            }
        }
    }
}

/// Everything protected by the terminal mutex: the vt100 screen emulator
/// (what the user sees, and what the model reads as `screen`) plus the raw
/// output log (byte cursor for incremental reads).
pub struct TerminalCore {
    pub parser: vt100::Parser<TerminalQueries>,
    pub raw: TerminalBuffer,
}

impl TerminalCore {
    fn new(cols: u16, rows: u16) -> Self {
        TerminalCore {
            parser: vt100::Parser::new_with_callbacks(
                rows,
                cols,
                0,
                TerminalQueries::default(),
            ),
            raw: TerminalBuffer::new(),
        }
    }
}

/// vt100 callbacks: answers terminal *queries* the child application sends.
///
/// Real terminals answer these; without answers, TUI frameworks hang at
/// startup waiting for a reply (crossterm reads the cursor position —
/// `ESC[6n` — when entering raw mode, which is exactly what made Rustama
/// fail to start inside its own terminal).
///
/// The reply bytes are queued and drained by the UI loop, which writes
/// them to the PTY master.
#[derive(Default)]
pub struct TerminalQueries {
    pub pending_replies: Vec<u8>,
}

impl vt100::Callbacks for TerminalQueries {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        _i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        match (i1, params, c) {
            // DSR "report cursor position" (ESC[6n) -> ESC[{row};{col}R
            (None, [[6]], 'n') => {
                let (row, col) = screen.cursor_position();
                let reply = format!("\x1b[{};{}R", row + 1, col + 1);
                self.pending_replies.extend_from_slice(reply.as_bytes());
            }
            // DSR "status report" (ESC[5n) -> ESC[0n ("terminal OK")
            (None, [[5]], 'n') => {
                self.pending_replies.extend_from_slice(b"\x1b[0n");
            }
            // DA1 "primary device attributes" (ESC[c / ESC[0c):
            // claim to be a VT220 with 256-color-ish feature set.
            (None, [[]] | [[0]], 'c') => {
                self.pending_replies
                    .extend_from_slice(b"\x1b[?62;4;6;22c");
            }
            // DECRQM would go here; vt100 handles the common modes itself.
            _ => {}
        }
    }

    fn unhandled_escape(
        &mut self,
        _screen: &mut vt100::Screen,
        i1: Option<u8>,
        _i2: Option<u8>,
        b: u8,
    ) {
        // ESC Z (DECID, ~"identify terminal") — answer like DA1.
        if i1.is_none() && b == b'Z' {
            self.pending_replies
                .extend_from_slice(b"\x1b[?62;4;6;22c");
        }
        // ESC c (RIS, full reset) — vt100 handles screen state; nothing
        // to answer.
    }
}

/// Interactive PTY-backed terminal embedded in the UI.
///
/// Replaces the original pipe-based implementation: the child process runs
/// attached to a real pseudo-terminal (via `portable-pty`), so REPLs
/// (python3, node), readline programs, full-screen TUIs (top, less, vim —
/// including Rustama itself) and ssh all work. Output is parsed into a
/// vt100 screen model which the UI renders cell-by-cell; keyboard input
/// (user or model via the terminal tools) is written to the PTY master.
pub struct TerminalState {
    pub core: Arc<Mutex<TerminalCore>>,
    writer: Arc<Mutex<Option<Box<dyn std::io::Write + Send>>>>,
    child: Arc<Mutex<Option<Box<dyn portable_pty::Child + Send>>>>,
    master: Arc<Mutex<Option<Box<dyn portable_pty::MasterPty + Send>>>>,
    reader: Option<JoinHandle<()>>,
    pub visible: bool,
    pub width_pct: u16,
    pub command: String,
    /// Last PTY size we resized to (cols, rows).
    size: (u16, u16),
    /// Set by the reader thread whenever the child produced output that
    /// changed the vt100 screen model; the UI loop clears it after a
    /// redraw. Lets the loop skip repainting an unchanged terminal panel.
    pub screen_dirty: Arc<AtomicBool>,
}

impl TerminalState {
    pub fn new() -> Self {
        TerminalState {
            core: Arc::new(Mutex::new(TerminalCore::new(80, 24))),
            writer: Arc::new(Mutex::new(None)),
            child: Arc::new(Mutex::new(None)),
            master: Arc::new(Mutex::new(None)),
            reader: None,
            visible: false,
            width_pct: 40,
            command: String::new(),
            size: (80, 24),
            screen_dirty: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn is_running(&self) -> bool {
        let mut child = self.child.lock().unwrap();
        if let Some(ref mut c) = *child {
            // `try_wait` returns Err while the child is alive on some
            // backends, Ok(Some) once reaped, Ok(None) if still running.
            match c.try_wait() {
                Ok(Some(_)) => return false,
                _ => return true,
            }
        }
        false
    }

    pub fn open(&mut self, command: &str) -> String {
        if self.is_running() {
            return format!("Terminal already running: {}", self.command);
        }

        let trimmed = command.trim_start();
        if trimmed.starts_with("sudo ") || trimmed == "sudo" {
            return "Error: sudo is not permitted.".to_string();
        }

        let pty_system = portable_pty::native_pty_system();
        let pair = match pty_system.openpty(portable_pty::PtySize {
            rows: self.size.1,
            cols: self.size.0,
            pixel_width: 0,
            pixel_height: 0,
        }) {
            Ok(p) => p,
            Err(e) => return format!("Error opening pty: {}", e),
        };

        // Always spawn bash — commands are sent as keystrokes afterwards.
        // This keeps one process, one screen, one monotonic cursor across
        // the entire session lifecycle. bash (not $SHELL) keeps the
        // environment predictable for the agent tools; users can start
        // their own shell inside if they want it.
        let mut cmd = portable_pty::CommandBuilder::new("bash");
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");

        match pair.slave.spawn_command(cmd) {
            Ok(child) => {
                let mut reader = match pair.master.try_clone_reader() {
                    Ok(r) => r,
                    Err(e) => return format!("Error cloning pty reader: {}", e),
                };
                let writer = match pair.master.take_writer() {
                    Ok(w) => w,
                    Err(e) => return format!("Error taking pty writer: {}", e),
                };

                // The writer must be in place BEFORE the reader thread
                // starts: the reader answers terminal queries (ESC[6n
                // cursor position, DA1 — see TerminalQueries) by writing
                // the reply itself, immediately after parsing the query.
                // Relying on the UI loop's flush_replies() cadence is not
                // enough — the loop can be blocked for the child's whole
                // 2s query window (e.g. while a tool call executes on the
                // main thread), which made Rustama hang at startup when
                // run inside its own terminal.
                *self.writer.lock().unwrap() = Some(writer);

                let core = Arc::new(Mutex::new(TerminalCore::new(self.size.0, self.size.1)));
                let reader_core = core.clone();
                let reader_writer = self.writer.clone();
                let reader_dirty = self.screen_dirty.clone();
                let reader = std::thread::spawn(move || {
                    let mut buf = [0u8; 8192];
                    loop {
                        match reader.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                let text = String::from_utf8_lossy(&buf[..n]).to_string();
                                // Parse, then answer any terminal queries
                                // in the same breath — the reply latency
                                // must not depend on the UI loop.
                                let replies = {
                                    let mut c = reader_core.lock().unwrap();
                                    c.parser.process(text.as_bytes());
                                    c.raw.push(&text);
                                    std::mem::take(&mut c.parser.callbacks_mut().pending_replies)
                                };
                                // Tell the UI loop the panel needs a repaint.
                                reader_dirty.store(true, Ordering::Relaxed);
                                if !replies.is_empty() {
                                    if let Some(w) = reader_writer.lock().unwrap().as_mut() {
                                        use std::io::Write;
                                        let _ = w.write_all(&replies);
                                        let _ = w.flush();
                                    }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                });

                self.core = core;
                *self.child.lock().unwrap() = Some(child);
                *self.master.lock().unwrap() = Some(pair.master);
                self.reader = Some(reader);
                self.visible = true;

                if !command.trim().is_empty() {
                    self.command = command.to_string();
                    // Type the command and press Enter (\r) so it runs.
                    let _ = self.send_raw(&format!("{}\r", command));
                    format!("Terminal opened running: {}", command)
                } else {
                    self.command = "bash".to_string();
                    "Terminal opened: bash".to_string()
                }
            }
            Err(e) => format!("Error spawning shell: {}", e),
        }
    }

    /// Sends input to the PTY exactly as given — nothing is appended.
    /// This is what the `terminal_send` tool uses.
    ///
    /// The caller decides whether the input ends with an Enter key
    /// (`\r`): to run a shell command send `"ls -la\r"`, to drive a TUI
    /// send bare keystrokes like `"\x1bOB"` (Down) with no trailing
    /// newline. Auto-appending anything is wrong in general: escape
    /// sequences such as `ESC O B` contain printable bytes, so a
    /// "contains text" heuristic cannot tell a command from an arrow
    /// key — and a glued-on `\r` is an unwanted Enter press in apps
    /// like mc.
    pub fn send_input(&mut self, input: &str) -> String {
        self.send_raw(input)
            .map(|()| format!("Sent: {}", input))
            .unwrap_or_else(|e| e)
    }

    /// Snapshot of the child app's mouse-reporting state, read from the
    /// vt100 screen model (which tracks DECSET/DECRST `?1000/?1002/?1003/
    /// ?1005/?1006`). Surfaced in `terminal_read` so the model can tell
    /// whether a `terminal_mouse_*` call will actually be delivered.
    pub fn mouse_state(&self) -> serde_json::Value {
        let core = self.core.lock().unwrap();
        let screen = core.parser.screen();
        let (rows, cols) = screen.size();
        serde_json::json!({
            "tracking": match screen.mouse_protocol_mode() {
                vt100::MouseProtocolMode::None => "none",
                vt100::MouseProtocolMode::Press => "press (?9 / X10)",
                vt100::MouseProtocolMode::PressRelease => "press-release (?1000)",
                vt100::MouseProtocolMode::ButtonMotion => "button-motion (?1002)",
                vt100::MouseProtocolMode::AnyMotion => "any-motion (?1003)",
            },
            "encoding": match screen.mouse_protocol_encoding() {
                vt100::MouseProtocolEncoding::Default => "x10",
                vt100::MouseProtocolEncoding::Utf8 => "utf8 (?1005)",
                vt100::MouseProtocolEncoding::Sgr => "sgr (?1006)",
            },
            "enabled": screen.mouse_protocol_mode() != vt100::MouseProtocolMode::None,
            "cols": cols,
            "rows": rows,
        })
    }

    /// Encodes one mouse event into the byte sequence a real terminal
    /// would write to the PTY master for it, honouring the encoding
    /// (`x10`/`utf8`/`sgr`) the child app enabled via DECSET. Returns
    /// `None` when the app has mouse reporting disabled (mode `None`),
    /// because the bytes would be swallowed/misread by the app.
    ///
    /// Coordinates are 1-based (col, row), matching what `terminal_read`
    /// reports in `screen`/`screen_cursor`.
    pub fn encode_mouse_event(&self, ev: &MouseEventSpec) -> Option<Vec<u8>> {
        let core = self.core.lock().unwrap();
        let screen = core.parser.screen();
        let mode = screen.mouse_protocol_mode();
        if mode == vt100::MouseProtocolMode::None {
            return None;
        }
        let enc = screen.mouse_protocol_encoding();
        // Clamp to the grid so we never emit out-of-range coordinates.
        let (rows, cols) = screen.size();
        let x = ev.x.clamp(1, cols.max(1) as u32);
        let y = ev.y.clamp(1, rows.max(1) as u32);
        Some(encode_mouse_event(ev, mode, enc, x, y))
    }

    /// Sends a semantic mouse event (click / press / release / move /
    /// wheel) to the running terminal, encoding it per the app's current
    /// mouse mode. Returns a JSON status string for the tool result.
    pub fn send_mouse_event(&mut self, ev: &MouseEventSpec) -> String {
        let encoded = self.encode_mouse_event(ev);
        match encoded {
            None => serde_json::json!({
                "delivered": false,
                "reason": "the app has not enabled mouse reporting (no ?9/?1000/?1002/?1003 DECSET seen)",
                "mouse": self.mouse_state(),
            })
            .to_string(),
            Some(bytes) => match self.send_bytes(&bytes) {
                Ok(()) => serde_json::json!({
                    "delivered": true,
                    "bytes": String::from_utf8_lossy(&bytes),
                    "mouse": self.mouse_state(),
                })
                .to_string(),
                Err(e) => serde_json::json!({
                    "delivered": false,
                    "reason": e,
                    "mouse": self.mouse_state(),
                })
                .to_string(),
            },
        }
    }

    /// Whether the child app enabled application cursor keys mode
    /// (DECCKM, `ESC[?1h`) — the vt100 parser tracks it. Full-screen
    /// apps (htop, vim, less) turn it on; see [`key_to_pty_bytes`].
    pub fn application_cursor(&self) -> bool {
        self.core.lock().unwrap().parser.screen().application_cursor()
    }

    /// Writes raw bytes to the PTY master with no trailing newline —
    /// keystrokes, escape sequences, control characters.
    pub fn send_raw(&mut self, data: &str) -> Result<(), String> {
        self.send_bytes(data.as_bytes())
    }

    /// Byte-level variant of [`send_raw`](Self::send_raw): writes exact
    /// bytes (which may be non-UTF-8, e.g. X10 mouse sequences with
    /// values ≥ 128) to the PTY master.
    pub fn send_bytes(&mut self, data: &[u8]) -> Result<(), String> {
        let mut writer = self.writer.lock().unwrap();
        match writer.as_mut() {
            Some(w) => {
                use std::io::Write;
                w.write_all(data)
                    .and_then(|()| w.flush())
                    .map_err(|e| format!("Error writing to terminal: {}", e))
            }
            None => Err("Error: no terminal running".to_string()),
        }
    }

    /// Resizes the PTY and the screen emulator to match the panel size.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 || (cols, rows) == self.size {
            return;
        }
        self.size = (cols, rows);
        if let Some(ref master) = *self.master.lock().unwrap() {
            let _ = master.resize(portable_pty::PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            });
        }
        self.core
            .lock()
            .unwrap()
            .parser
            .screen_mut()
            .set_size(rows, cols);
    }

    /// Writes any pending terminal-query replies (cursor position reports,
    /// device attributes — see [`TerminalQueries`]) back to the child
    /// through the PTY master. Called from the UI loop as a safety net —
    /// the reader thread is the primary path and answers queries the
    /// moment it parses them (see `open`).
    pub fn flush_replies(&mut self) {
        let replies = {
            let mut core = self.core.lock().unwrap();
            if core.parser.callbacks().pending_replies.is_empty() {
                return;
            }
            std::mem::take(&mut core.parser.callbacks_mut().pending_replies)
        };
        let mut writer = self.writer.lock().unwrap();
        if let Some(w) = writer.as_mut() {
            use std::io::Write;
            let _ = w.write_all(&replies);
            let _ = w.flush();
        }
    }

    /// Polls the rendered screen until `needle` appears or `timeout`
    /// elapses, flushing terminal-query replies each iteration. Tests and
    /// tool-side waiting should use this instead of fixed sleeps — child
    /// startup time varies wildly (a crossterm TUI can take seconds to
    /// finish its init sequence, and input sent before that may be
    /// discarded by the child itself).
    #[cfg(test)]
    fn wait_for_screen(&mut self, needle: &str, timeout: std::time::Duration) -> String {
        let start = std::time::Instant::now();
        loop {
            self.flush_replies();
            let screen = self.read_buffer_incremental(None);
            let screen = screen["screen"].as_str().unwrap_or("").to_string();
            if screen.contains(needle) || start.elapsed() > timeout {
                return screen;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    pub fn read_buffer_incremental(&self, cursor: Option<u64>) -> serde_json::Value {
        let c = self.core.lock().unwrap();
        let mut result = c.raw.read_incremental(cursor);
        // The rendered screen is far more useful than raw bytes for
        // understanding what a full-screen application is showing.
        result["screen"] = serde_json::json!(c.parser.screen().contents());
        let (row, col) = c.parser.screen().cursor_position();
        result["screen_cursor"] = serde_json::json!({"row": row, "col": col});
        // Mouse-reporting state (which tracking mode / encoding the child
        // app enabled), so terminal_mouse_* calls know if they'll land.
        let (rows, cols) = c.parser.screen().size();
        result["mouse"] = serde_json::json!({
            "tracking": match c.parser.screen().mouse_protocol_mode() {
                vt100::MouseProtocolMode::None => "none",
                vt100::MouseProtocolMode::Press => "press (?9 / X10)",
                vt100::MouseProtocolMode::PressRelease => "press-release (?1000)",
                vt100::MouseProtocolMode::ButtonMotion => "button-motion (?1002)",
                vt100::MouseProtocolMode::AnyMotion => "any-motion (?1003)",
            },
            "encoding": match c.parser.screen().mouse_protocol_encoding() {
                vt100::MouseProtocolEncoding::Default => "x10",
                vt100::MouseProtocolEncoding::Utf8 => "utf8 (?1005)",
                vt100::MouseProtocolEncoding::Sgr => "sgr (?1006)",
            },
            "enabled": c.parser.screen().mouse_protocol_mode() != vt100::MouseProtocolMode::None,
            "cols": cols,
            "rows": rows,
        });
        result
    }

    pub fn close(&mut self) -> String {
        self.writer.lock().unwrap().take();
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.master.lock().unwrap().take();
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
        self.visible = false;
        self.command.clear();
        *self.core.lock().unwrap() = TerminalCore::new(self.size.0, self.size.1);
        "Terminal closed".to_string()
    }
}

/// A semantic mouse event, as requested by the `terminal_mouse_*` tools.
/// Coordinates are 1-based (col, row) on the terminal grid — the same
/// coordinate space `terminal_read` reports via `screen`/`screen_cursor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseEventSpec {
    pub kind: MouseEventKind,
    pub button: MouseButton,
    pub x: u32,
    pub y: u32,
    pub modifiers: MouseModifiers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseEventKind {
    /// Button pressed down.
    Press,
    /// Button released.
    Release,
    /// Pointer moved (with `button` held, for drags; `None`-ish when no
    /// button is held — encoded as motion-only).
    Move,
    /// Mouse wheel scrolled. `button` carries the direction
    /// ([`MouseButton::WheelUp`] / [`MouseButton::WheelDown`]).
    Wheel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    /// No button (pure motion). Encodes as the "no button" motion code.
    None,
}

/// Modifier flags OR-ed together (shift=4, alt/meta=8, ctrl=16), matching
/// the xterm modifier bits added to the mouse button code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MouseModifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

impl MouseModifiers {
    fn bits(self) -> u32 {
        let mut b = 0;
        if self.shift {
            b |= 4;
        }
        if self.alt {
            b |= 8;
        }
        if self.ctrl {
            b |= 16;
        }
        b
    }
}

/// Encodes a semantic mouse event into the exact bytes a real terminal
/// writes to the PTY master for it, given the app's current mouse mode
/// and encoding (both tracked by the vt100 parser from DECSET/DECRST).
///
/// Encodings:
/// * **SGR** (`?1006`): `ESC[<b;x;yM` (press/motion/wheel) or `...m`
///   (release). x,y are 1-based decimal.
/// * **UTF-8** (`?1005`): like SGR but coordinates encoded as UTF-8
///   codepoints offset by 32 (only matters >223; we emit SGR-style
///   numbers which are valid for the common range).
/// * **X10/default**: `ESC[M` + three bytes `b+32`, `x+32`, `y+32`
///   (release uses button code 3). Coordinates must be ≤223.
///
/// Button code `b` (before modifiers): left=0, middle=1, right=2,
/// motion flag=+32, wheel up=64, wheel down=65, no-button motion=35.
fn encode_mouse_event(
    ev: &MouseEventSpec,
    mode: vt100::MouseProtocolMode,
    enc: vt100::MouseProtocolEncoding,
    x: u32,
    y: u32,
) -> Vec<u8> {
    use vt100::{MouseProtocolEncoding as Enc, MouseProtocolMode as Mode};

    // Base button code per xterm.
    let base: u32 = match ev.kind {
        MouseEventKind::Wheel => match ev.button {
            MouseButton::WheelUp => 64,
            MouseButton::WheelDown => 65,
            _ => 64,
        },
        MouseEventKind::Release => match ev.button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            _ => 0,
        },
        MouseEventKind::Press => match ev.button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            _ => 0,
        },
        MouseEventKind::Move => {
            // Motion flag (32) + the held button (0/1/2), or 35 for
            // button-less motion.
            32 + match ev.button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
                _ => 3,
            }
        }
    };
    let b = base + ev.modifiers.bits();

    // Motion events are only meaningful under ?1002/?1003; under ?1000
    // (press-release only) a motion event degrades to a plain press so
    // the app still sees *something* rather than nothing.
    let b = match (ev.kind, mode) {
        (MouseEventKind::Move, Mode::PressRelease) => b & !32, // strip motion flag
        _ => b,
    };

    match enc {
        Enc::Sgr | Enc::Utf8 => {
            let final_char = if ev.kind == MouseEventKind::Release {
                'm'
            } else {
                'M'
            };
            format!("\x1b[<{};{};{}{}", b, x, y, final_char).into_bytes()
        }
        Enc::Default => {
            // X10: ESC[M Cb Cx Cy, each byte = value + 32 (raw byte, may
            // be ≥128 — hence Vec<u8>, never a UTF-8 String). Release is
            // encoded as button code 3 (plus modifiers), NOT via the SGR
            // lowercase trick. Coordinates are capped at 223 (255-32).
            let release = ev.kind == MouseEventKind::Release;
            let cb = if release { 3 + ev.modifiers.bits() } else { b };
            let cx = (x.min(223) + 32) as u8;
            let cy = (y.min(223) + 32) as u8;
            let cbc = (cb.min(223) + 32) as u8;
            vec![b'\x1b', b'[', b'M', cbc, cx, cy]
        }
    }
}

/// Maps a crossterm key event to the bytes a real terminal would send for
/// it, for forwarding to the PTY when the terminal panel has keyboard
/// focus. Returns `None` for keys that have no terminal encoding.
///
/// `application_cursor` must reflect the child app's DECCKM mode
/// (`ESC[?1h`, tracked by the vt100 parser): full-screen apps like htop
/// or vim enable it and expect SS3 sequences (`ESC O A`) for the arrow
/// and Home/End keys, while shells and line-mode programs expect the
/// normal CSI form (`ESC [ A`). Sending the wrong form either does
/// nothing or decodes as unrelated keys (CSI Right decodes inside
/// htop's ncurses input as F2/Setup).
pub fn key_to_pty_bytes(key: &KeyEvent, application_cursor: bool) -> Option<String> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);

    let base: String = match key.code {
        KeyCode::Char(c) => {
            if ctrl {
                // Ctrl+letter -> control byte (0x01-0x1a); also handle a
                // few common punctuation combos.
                let lc = c.to_ascii_lowercase();
                if lc.is_ascii_lowercase() {
                    ((lc as u8 - b'a' + 1) as char).to_string()
                } else {
                    match c {
                        '2' | '@' => "\x00".to_string(),
                        '3' | '[' => "\x1b".to_string(),
                        '4' | '\\' => "\x1c".to_string(),
                        '5' | ']' => "\x1d".to_string(),
                        '6' | '^' => "\x1e".to_string(),
                        '7' | '_' => "\x1f".to_string(),
                        '8' | '?' => "\x7f".to_string(),
                        _ => return None,
                    }
                }
            } else {
                c.to_string()
            }
        }
        KeyCode::Enter => "\r".to_string(),
        KeyCode::Tab => {
            if shift { "\x1b[Z".to_string() } else { "\t".to_string() }
        }
        KeyCode::BackTab => "\x1b[Z".to_string(),
        KeyCode::Backspace => "\x7f".to_string(),
        KeyCode::Esc => "\x1b".to_string(),
        KeyCode::Up => {
            if application_cursor { "\x1bOA" } else { "\x1b[A" }.to_string()
        }
        KeyCode::Down => {
            if application_cursor { "\x1bOB" } else { "\x1b[B" }.to_string()
        }
        KeyCode::Right => {
            if application_cursor { "\x1bOC" } else { "\x1b[C" }.to_string()
        }
        KeyCode::Left => {
            if application_cursor { "\x1bOD" } else { "\x1b[D" }.to_string()
        }
        KeyCode::Home => {
            if application_cursor { "\x1bOH" } else { "\x1b[H" }.to_string()
        }
        KeyCode::End => {
            if application_cursor { "\x1bOF" } else { "\x1b[F" }.to_string()
        }
        KeyCode::PageUp => "\x1b[5~".to_string(),
        KeyCode::PageDown => "\x1b[6~".to_string(),
        KeyCode::Delete => "\x1b[3~".to_string(),
        KeyCode::Insert => "\x1b[2~".to_string(),
        KeyCode::F(n) => match n {
            1 => "\x1bOP".to_string(),
            2 => "\x1bOQ".to_string(),
            3 => "\x1bOR".to_string(),
            4 => "\x1bOS".to_string(),
            5 => "\x1b[15~".to_string(),
            6 => "\x1b[17~".to_string(),
            7 => "\x1b[18~".to_string(),
            8 => "\x1b[19~".to_string(),
            9 => "\x1b[20~".to_string(),
            10 => "\x1b[21~".to_string(),
            11 => "\x1b[23~".to_string(),
            12 => "\x1b[24~".to_string(),
            _ => return None,
        },
        _ => return None,
    };

    // Alt prefixes the sequence with ESC (meta).
    if alt && !ctrl {
        Some(format!("\x1b{}", base))
    } else {
        Some(base)
    }
}

/// Decodes escape sequences embedded in a `terminal_send` input string into
/// the actual bytes a terminal would receive for them.
///
/// Models (and the `terminal_send` tool description) express special keys as
/// backslash escapes: `\u001b[A` for the Up arrow, `\u0003` for Ctrl+C,
/// `\u001b[5~` for PageUp, `\t` for Tab, and so on. If these are written
/// straight to the PTY they arrive as the *literal* characters `\`, `u`,
/// `0`… and the child app never sees the intended key. This function turns
/// those textual escapes into the real control bytes first.
///
/// Handled sequences:
///   * `\uXXXX` / `\u{XXXX}` — a Unicode scalar, emitted as UTF-8 (this is
///     what turns `\u001b` into the ESC byte, `\u0003` into ETX, …).
///   * `\n` / `\r` / `\t` — newline, carriage return, tab.
///   * `\\` — a literal backslash.
/// Anything else (including an unknown `\x`) is passed through unchanged so
/// ordinary text is never mangled.
fn decode_terminal_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }

        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some('u') => {
                // `\uXXXX` (4 hex) or `\u{XXXX...}` (braced form).
                if chars.peek() == Some(&'{') {
                    chars.next(); // consume '{'
                    let mut hex = String::new();
                    for h in chars.by_ref() {
                        if h == '}' {
                            break;
                        }
                        hex.push(h);
                    }
                    if let Ok(n) = u32::from_str_radix(&hex, 16)
                        && let Some(ch) = char::from_u32(n)
                    {
                        out.push(ch);
                    } else {
                        // Invalid escape — keep the literal text.
                        out.push_str("\\u{");
                        out.push_str(&hex);
                        out.push('}');
                    }
                } else {
                    let mut hex = String::new();
                    for _ in 0..4 {
                        if let Some(h) = chars.peek()
                            && h.is_ascii_hexdigit()
                        {
                            hex.push(*h);
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    if hex.len() == 4
                        && let Ok(n) = u32::from_str_radix(&hex, 16)
                        && let Some(ch) = char::from_u32(n)
                    {
                        out.push(ch);
                    } else {
                        // Not a valid \uXXXX — keep the literal text.
                        out.push_str("\\u");
                        out.push_str(&hex);
                    }
                }
            }
            Some(other) => {
                // Unknown escape — keep the backslash and the char as-is.
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }

    out
}

/// Returns the thinking text that immediately precedes an assistant
/// message in the chat history (the `Thinking` message directly before
/// it), if any. Used to replay prior reasoning to Ollama as the
/// assistant message's `thinking` field on subsequent turns — Ollama's
/// reasoning models expect it there, not as a separate message.
fn assistant_thinking_of(messages: &[ChatMessage], assistant: &ChatMessage) -> Option<String> {
    let pos = messages.iter().position(|m| std::ptr::eq(m, assistant))?;
    if pos == 0 {
        return None;
    }
    match &messages[pos - 1] {
        ChatMessage::Thinking { text, .. } if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

/// Parses the common arguments of a `terminal_mouse_*` tool call into a
/// [`MouseEventSpec`]. `x`/`y` are 1-based (col, row); `button` defaults
/// to `left` (or `none` for `move`); `modifiers` is an optional array of
/// `"shift"`/`"ctrl"`/`"alt"`.
fn parse_mouse_args(args: &serde_json::Value, kind: MouseEventKind) -> MouseEventSpec {
    let x = args["x"].as_u64().unwrap_or(1) as u32;
    let y = args["y"].as_u64().unwrap_or(1) as u32;
    let button = match args["button"].as_str().unwrap_or(match kind {
        MouseEventKind::Move => "none",
        _ => "left",
    }) {
        "left" => MouseButton::Left,
        "middle" => MouseButton::Middle,
        "right" => MouseButton::Right,
        "wheel_up" | "up" => MouseButton::WheelUp,
        "wheel_down" | "down" => MouseButton::WheelDown,
        _ => MouseButton::None,
    };
    let mut modifiers = MouseModifiers::default();
    if let Some(mods) = args["modifiers"].as_array() {
        for m in mods.iter().filter_map(|v| v.as_str()) {
            match m {
                "shift" => modifiers.shift = true,
                "ctrl" | "control" => modifiers.ctrl = true,
                "alt" | "meta" => modifiers.alt = true,
                _ => {}
            }
        }
    }
    MouseEventSpec {
        kind,
        button,
        x,
        y,
        modifiers,
    }
}

/// Identifies the dialog button the left mouse button is currently held
/// down on. Set on mouse-down over a button, cleared on mouse-up; the
/// button's action fires on release **only** when the mouse is still
/// over the same button — releasing anywhere else cancels the action
/// (standard press/release button semantics, like mc or any GUI).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressedButton {
    /// Save/Export dialog (`FileActionDialog`), button index
    /// (0 = Cancel, 1 = Save/Export).
    SaveDialogButton(usize),
    /// Load File / Load Session dialog, button index (0 = Cancel, 1 = Open/Load).
    FileDialogButton(usize),
    /// Theme dialog, button index (0 = Cancel, 1 = Preview, 2 = Load, 3 = Default).
    ThemeDialogButton(usize),
    ModelDialogConfirm,
    ModelDialogCancel,
    WorkflowDialogConfirm,
    WorkflowDialogCancel,
    SettingsDialogSave,
    SettingsDialogCancel,
    LspDialogConfirm,
    LspDialogCancel,
    QuitConfirmYes,
    QuitConfirmNo,
    DeleteMessageYes,
    DeleteMessageNo,
    /// The OK button of a [`MessageBox`] (About / Retry Paused).
    MessageBoxOk,
    /// The `[ send ► ]` button on the input box.
    Send,
    /// A keybar F-key field (1..=10).
    Keybar(u8),
}

/// Which half of a mouse click the dialog click handlers are
/// processing. On [`ClickPhase::Press`] a button only lights up
/// (pressed look + focus moves to it); its action runs on
/// [`ClickPhase::Release`] — and only when the mouse is still over that
/// same button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickPhase {
    Press,
    Release,
}

pub struct App {
    pub messages: Vec<ChatMessage>,
    pub textarea: TextArea<'static>,
    pub clipboard: Option<Clipboard>,
    pub scroll_offset: u16,
    pub auto_scroll: bool,
    pub scrollbar_dragging: bool,
    pub scrollbar_drag_start: Option<u16>,
    /// Button currently held down by the left mouse button, if any.
    /// Set on mouse-down, fired-or-cancelled on mouse-up — see
    /// [`PressedButton`].
    pub pressed_button: Option<PressedButton>,
    /// Last known mouse position, tracked on every mouse event. Purely
    /// cosmetic: a held-down button un-highlights when the mouse is
    /// dragged off it (the release position alone decides the action).
    pub mouse_pos: (u16, u16),
    pub should_quit: bool,
    pub input_mode: InputMode,
    pub focus: Focus,
    pub main_menu: MainMenu,
    pub show_about: bool,
    pub about_message: String,
    pub show_quit_confirm: bool,
    pub quit_confirm_focus: crate::ui::ConfirmFocus,
    /// Modal confirmation for the edit-mode ✖ action. Deletion is not
    /// performed until Yes is chosen (Enter/Y or a full mouse click).
    pub show_delete_confirm: bool,
    pub delete_confirm_focus: crate::ui::ConfirmFocus,
    pub is_loading: bool,
    pub retrying: bool,
    /// Index into `SPINNERS` — which spinner style the throbber shows
    /// for the current request. Re-rolled randomly on each request.
    pub spinner_idx: usize,
    pub status_message: String,
    pub ollama_url: String,
    pub model_name: String,
    pub save_path: String,
    pub response_rx: Option<mpsc::Receiver<StreamChunk>>,
    /// Cancellation flag shared with the in-flight request thread —
    /// set by F7 ("Stop"). The thread aborts the HTTP stream / retry
    /// countdown at the next opportunity; the app side stops instantly
    /// by dropping `response_rx` (late chunks then fail to send).
    pub request_cancel: Option<Arc<AtomicBool>>,
    pub streaming_text: String,
    pub streaming_thinking: String,
    pub show_model_dialog: bool,
    pub available_models: Vec<String>,
    pub model_dialog_selection: usize,
    pub model_dialog_focus: ModelDialogFocus,
    /// Scroll offset of the model picker's ListBox.
    pub model_dialog_scroll: usize,
    pub models_rx: Option<mpsc::Receiver<Result<Vec<String>, String>>>,
    /// Context-window info for the model currently selected in the
    /// dialog: `(model_name, ctx)` — `None` ctx while fetching / unknown.
    pub model_info: Option<(String, Option<u32>)>,
    /// Receiver for the in-flight model-info fetch.
    pub model_info_rx: Option<mpsc::Receiver<(String, Option<u32>)>>,
    /// Auto-detected Ollama context window (tokens) for the current model,
    /// from `/api/show` (`model_info.<arch>.context_length`). Used as the
    /// default `num_ctx` unless the user sets one explicitly. `None` until
    /// detected / for cloud models.
    pub ollama_ctx_length: Option<u32>,
    /// Receiver for the in-flight context-length detection request.
    pub ctx_rx: Option<mpsc::Receiver<Option<u32>>>,
    pub show_file_dialog: bool,
    pub file_dialog_path: PathBuf,
    pub file_dialog_entries: Vec<(String, bool)>,
    pub file_dialog_selection: usize,
    pub file_dialog_focus: FileDialogFocus,
    pub file_dialog_scroll: usize,
    pub file_dialog_mode: FileDialogMode,
    /// Current workflow mode (chat / coder / assistant). Derived from
    /// the config `mode` key (or legacy `agentic` flag) at startup.
    pub chat_mode: ChatMode,
    pub show_workflow_dialog: bool,
    pub workflow_dialog_selection: usize,
    pub workflow_dialog_focus: WorkflowDialogFocus,
    pub workflow_dialog_scroll: usize,
    pub max_tool_rounds: usize,
    pub max_retries: u32,
    pub timeout_secs: u64,
    pub tool_round_count: usize,
    pub tool_call_count: usize,
    pub pending_tool_calls: Vec<serde_json::Value>,
    pub tool_call_log: Vec<(String, String, String)>,
    /// Effective generation parameters for the currently selected model.
    pub params: ModelParams,
    /// Per-model parameters for Ollama models (from `models_ollama.conf`).
    pub model_params_store: ModelParamsStore,
    pub show_save_dialog: bool,
    pub save_dialog_path: String,
    pub save_dialog_cursor: usize,
    pub save_dialog_focus: SaveDialogFocus,
    pub save_dialog_mode: SaveDialogMode,
    pub show_format_dropdown: bool,
    pub show_load_dialog: bool,
    pub load_dialog_path: String,
    pub load_dialog_cursor: usize,
    pub show_settings_dialog: bool,
    pub settings_focus: SettingsFocus,
    pub settings_proxy: String,
    pub settings_ollama_url: String,
    pub settings_temperature: String,
    pub settings_top_p: String,
    pub settings_top_k: String,
    pub settings_frequency_penalty: String,
    pub settings_presence_penalty: String,
    pub settings_max_tokens: String,
    pub settings_reasoning_effort: String,
    pub settings_max_tool_rounds: String,
    pub settings_max_retries: String,
    pub settings_num_ctx: String,
    pub settings_cursor: usize,
    pub proxy: Option<String>,
    pub is_logging: bool,
    pub log_file: String,
    pub token_stats: TokenStats,
    /// Cumulative token usage across every completed request of this
    /// session (token_stats alone only holds the last response). Feeds
    /// the cost estimate.
    pub session_usage: TokenStats,
    pub cloud_models: Vec<CloudModel>,
    /// System prompt used in Coder mode (`system_prompt_coder` config key).
    pub system_prompt: String,
    /// System prompt used in Assistant mode (`system_prompt_assistant`).
    pub system_prompt_assistant: String,
    /// Config-dir-relative file name holding the Coder prompt, when the
    /// conf key references a file instead of an inline prompt.
    pub system_prompt_coder_file: Option<String>,
    /// Same for the Assistant prompt.
    pub system_prompt_assistant_file: Option<String>,
    pub export_format: ExportFormat,
    pub theme: Theme,
    /// Theme-selection dialog (Edit → Theme...): lists `<name>.theme`
    /// files from the config directory. Preview applies a theme only
    /// temporarily; Load commits it (persists `theme = <name>` in
    /// rustama.conf); Cancel/Esc restores the pre-dialog theme.
    pub show_theme_dialog: bool,
    pub theme_dialog_selection: usize,
    pub theme_dialog_scroll: usize,
    pub theme_dialog_focus: ThemeDialogFocus,
    /// `.theme` file names (with extension) found in the config dir.
    pub theme_dialog_files: Vec<String>,
    /// Theme snapshot taken when the dialog opens — the restore target
    /// for Preview/Cancel.
    pub theme_backup: Theme,
    /// Whether the currently shown theme differs from `theme_backup`
    /// (i.e. a Preview is active).
    pub theme_preview_active: bool,
    pub cached_output: Vec<Line<'static>>,
    pub cached_wrapped: Vec<Line<'static>>,
    pub cached_msg_count: usize,
    /// Incremented whenever message contents change, including edits
    /// that leave `messages.len()` unchanged. The renderer compares it
    /// with `cached_history_revision` instead of relying on length.
    pub history_revision: u64,
    pub cached_history_revision: u64,
    /// Message-index → first wrapped-line-index map, rebuilt together
    /// with `cached_output` (see `cached_msg_lines`). Lets edit mode
    /// point at the wrapped line its ✎/✖ markers sit beside and lets
    /// mouse clicks map a screen row back to a message.
    pub cached_msg_lines: Vec<usize>,
    /// Actual inner height of the output panel, updated by every
    /// render. Edit-mode scrolling uses this instead of guessing from
    /// the terminal height (status/input/hint/keybar rows vary).
    pub output_height: u16,
    /// Top-left corner of the output panel in the latest frame. Mouse
    /// row mapping must use this real origin, not a hardcoded menu row.
    pub output_origin: (u16, u16),
    /// Exact screen rectangles of the currently visible [✎]/[✖]
    /// spans. Rebuilt by `render_output`; mouse hit-testing uses these
    /// directly, including the panel origin and current scroll offset.
    pub edit_marker_hits: Vec<EditMarkerHit>,
    /// Display widths of the pencil and cross marker spans used by the
    /// cached edit-mode lines.
    pub cached_edit_marker_widths: (u16, u16),
    /// The edit-mode flag the cache was built with; a mismatch with
    /// `edit_mode` forces a re-render (markers appear/disappear).
    pub cached_edit_mode: bool,
    /// The edit-mode selection the cache was built with; moving the
    /// cursor re-renders so the highlight follows.
    pub cached_edit_selection: usize,
    /// Set when entering edit mode. Resolved after the fresh wrapped
    /// lines exist so F4 always lands on the true maximum scroll, not
    /// a position computed from the previous cache.
    pub edit_enter_at_end: bool,
    /// True while F4 edit mode is on: every message in the context
    /// shows [✎] edit and [✖] delete markers beside it.
    pub edit_mode: bool,
    /// In edit mode: which message the cursor is on (message index).
    pub edit_selection: usize,
    /// True while the ✎ editor for `edit_selection` is open; the input
    /// box edits the selected message's text instead of sending.
    pub editing_message: bool,
    /// Wrapped-line index the edit-mode cursor currently sits on
    /// (drives the [✎]/[✖] highlight row).
    pub edit_cursor_line: usize,
    pub cached_streaming_len: usize,
    pub cached_streaming_thinking_len: usize,
    pub cached_width: u16,
    pub terminal_height: u16,
    pub output_width: u16,
    pub session_id: String,
    pub session_name: String,
    pub terminal_state: TerminalState,
    pub justify: bool,
    pub settings_justify: bool,
    /// LSP dialog: whether the dialog is open.
    pub show_lsp_dialog: bool,
    /// LSP dialog: which control has focus.
    pub lsp_dialog_focus: LspDialogFocus,
    /// LSP dialog: staging for the LSP server binary path.
    pub settings_lsp_server: String,
    /// LSP dialog: staging for the LSP workspace root.
    pub settings_lsp_workspace: String,
    /// LSP dialog: staging for auto-diagnostics toggle.
    pub settings_lsp_auto_diagnostics: bool,
    /// LSP dialog: staging for Kotlin LSP server TCP address.
    pub settings_kotlin_lsp_server: String,
    /// LSP dialog: staging for Kotlin LSP workspace root.
    pub settings_kotlin_lsp_workspace: String,
    /// LSP dialog: cursor position in the current text field.
    pub lsp_dialog_cursor: usize,
    /// Show the hint bar (second-to-last line) with key hints and the
    /// focus indicator. Config: `hintbar` in rustama.conf (default off).
    pub hintbar: bool,
    pub selection_start: Option<usize>,
    pub selection_end: Option<usize>,
    pub selecting: bool,
    pub primary_selection: crate::primary_selection::PrimarySelection,
    pub show_retry_paused: bool,
    pub retry_paused_message: String,
    pub pending_continuation: bool,
    pub continuation_count: u32,
    /// Requests sent since the session started (new/load). Used by the
    /// `once` param policy: `once <param>` is sent when this is 0 (the
    /// session's first request) and on every silent auto-restart.
    pub request_count: u32,
    /// Automatic silent retries sent this turn because the model stopped
    /// with `finish_reason="stop"` right after an unfinished-looking text
    /// (see `needs_continuation`). Reset on fresh user input.
    pub auto_continue_count: u32,
    /// Configured per-turn budget for automatic silent retries.
    pub max_auto_continues: u32,
    /// Token usage received mid-stream (via `StreamChunk::Stats`) that has not
    /// been committed to `token_stats` yet.
    last_stats: TokenStats,
    /// Locally estimated prompt size for the latest request. Some providers
    /// (notably NVIDIA) omit usage from streaming responses.
    last_prompt_estimate: u64,
    /// Locally estimated response size, used alongside the prompt estimate.
    last_response_estimate: u64,
    /// Multi-language LSP manager (compiler feedback for the agentic tools).
    /// Holds one LSP client per language (rust-analyzer for .rs, Kotlin LSP
    /// for .kt/.kts). Stopped unless `lsp = on` or `kotlin_lsp = on` in the
    /// config, or a Kotlin/Android Studio project is auto-detected.
    pub lsp: crate::lsp::LspManager,
    /// Config mirror: whether rust-analyzer LSP is enabled.
    pub lsp_enabled: bool,
    /// Config mirror: rust-analyzer server binary.
    pub lsp_server: String,
    /// Config mirror: rust-analyzer workspace root.
    pub lsp_workspace: String,
    /// Config mirror: whether Kotlin LSP is enabled.
    pub kotlin_lsp_enabled: bool,
    /// Config mirror: Kotlin LSP TCP address.
    pub kotlin_lsp_server: String,
    /// Config mirror: Kotlin LSP workspace root.
    pub kotlin_lsp_workspace: String,
    /// Append fresh diagnostics to edit_file/write_file tool results
    /// (`lsp_auto_diagnostics`).
    pub lsp_auto_diagnostics: bool,
    /// Most recent file edited/written by a tool — default target of
    /// `lsp_diagnostics` when called without a `path`.
    pub last_edited_file: Option<PathBuf>,
    /// Debounce guard for `autosave_session` — prevents hammering disk
    /// during retry loops (e.g. repeated 400 errors). At most one write
    /// per second.
    last_autosave: Option<std::time::Instant>,
    /// Resolved session directory (from config `session_dir` or
    /// default `<DOCUMENTS>/rustama`).
    session_dir: PathBuf,
    /// Resolved log directory (from config `log_directory`,
    /// default `<session_dir>/logs`).
    #[allow(dead_code)]
    log_directory: PathBuf,
}

impl App {
    pub fn new(cfg: Config) -> Self {
        let textarea = TextArea::default();
        let clipboard = Clipboard::new().ok();

        // Resolve session directory: config override, else default
        // <DOCUMENTS>/rustama (xdg) or ~/rustama.
        let session_dir = match &cfg.session_dir {
            Some(d) if !d.trim().is_empty() => PathBuf::from(d.trim()),
            _ => sessions_dir(),
        };

        // Resolve log directory: config override relative to session_dir,
        // default <session_dir>/logs.
        let log_directory = session_dir.join(&cfg.log_directory);
        let _ = std::fs::create_dir_all(&log_directory);

        // Generate session id first so we can embed it in the log file
        // name — multiple concurrent Rustama instances then write to
        // separate log files instead of clobbering each other.
        let session_id = generate_session_id();

        // Log file lives inside the log directory, named with the session
        // id: rustama-<session_id>.log
        let log_file = log_directory
            .join(format!("rustama-{}.log", session_id))
            .to_string_lossy()
            .to_string();

        rotate_log_file(&log_file);
        let model_params_store = load_model_params();
        let cloud_models = load_cloud_models_with_base(&model_params_store.default);
        let params = params_for_model(&cfg.model, &cloud_models, &model_params_store);
        // Resolved before `cfg` fields move into the struct below.
        let lsp_root = crate::lsp::resolve_workspace(&cfg.lsp_workspace, &cfg.save_path);
        let kotlin_lsp_root =
            crate::lsp::resolve_workspace(&cfg.kotlin_lsp_workspace, &cfg.save_path);
        let mut app = App {
            messages: vec![ChatMessage::app(
                "Welcome to Rustama. Start typing your message.".to_string(),
            )],
            textarea,
            clipboard,
            scroll_offset: 0,
            auto_scroll: true,
            scrollbar_dragging: false,
            scrollbar_drag_start: None,
            pressed_button: None,
            mouse_pos: (0, 0),
            should_quit: false,
            input_mode: InputMode::Input,
            focus: Focus::Input,
            main_menu: MainMenu::new(),
            show_about: false,
            about_message: format!(
                "Rustama v{}\n\nA terminal AI coding agent for Ollama LLMs.\nSupports markdown rendering, agentic tools, and saving.\n\nBuilt with ratatui + crossterm\n\nGitHub: https://github.com/walley/Rustama",
                env!("CARGO_PKG_VERSION")
            ),
            show_quit_confirm: false,
            quit_confirm_focus: crate::ui::ConfirmFocus::No,
            show_delete_confirm: false,
            delete_confirm_focus: crate::ui::ConfirmFocus::No,
            is_loading: false,
            retrying: false,
            spinner_idx: 0,
            status_message: String::new(),
            ollama_url: cfg.ollama_url.clone(),
            model_name: cfg.model,
            save_path: cfg.save_path.clone(),
            response_rx: None,
            request_cancel: None,
            streaming_text: String::new(),
            streaming_thinking: String::new(),
            show_model_dialog: false,
            available_models: Vec::new(),
            model_dialog_selection: 0,
            model_dialog_focus: ModelDialogFocus::List,
            model_dialog_scroll: 0,
            models_rx: None,
            model_info: None,
            model_info_rx: None,
            ollama_ctx_length: None,
            ctx_rx: None,
            show_file_dialog: false,
            file_dialog_path: dirs_home(),
            file_dialog_entries: Vec::new(),
            file_dialog_selection: 0,
            file_dialog_focus: FileDialogFocus::List,
            file_dialog_scroll: 0,
            file_dialog_mode: FileDialogMode::AttachFile,
            chat_mode: ChatMode::from_config_key(&cfg.mode).unwrap_or(if cfg.agentic {
                ChatMode::Coder
            } else {
                ChatMode::Chat
            }),
            show_workflow_dialog: false,
            workflow_dialog_selection: 0,
            workflow_dialog_focus: WorkflowDialogFocus::List,
            workflow_dialog_scroll: 0,
            max_tool_rounds: cfg.max_tool_rounds,
            max_retries: cfg.max_retries,
            timeout_secs: cfg.timeout_secs,
            tool_round_count: 0,
            tool_call_count: 0,
            pending_tool_calls: Vec::new(),
            tool_call_log: Vec::new(),
            params: params.clone(),
            model_params_store,
            show_save_dialog: false,
            save_dialog_path: cfg.save_path,
            save_dialog_cursor: 0,
            save_dialog_focus: SaveDialogFocus::Path,
            save_dialog_mode: SaveDialogMode::ExportChat,
            show_format_dropdown: false,
            show_load_dialog: false,
            load_dialog_path: dirs_home().to_string_lossy().to_string(),
            load_dialog_cursor: 0,
            show_settings_dialog: false,
            settings_focus: SettingsFocus::Proxy,
            settings_proxy: cfg.proxy.clone().unwrap_or_default(),
            settings_ollama_url: cfg.ollama_url.clone(),
            settings_temperature: format!("{}", params.temperature),
            settings_top_p: format!("{}", params.top_p),
            settings_top_k: format!("{}", params.top_k),
            settings_frequency_penalty: format!("{}", params.frequency_penalty),
            settings_presence_penalty: format!("{}", params.presence_penalty),
            settings_max_tokens: params
                .max_output_tokens
                .map(|n| n.to_string())
                .unwrap_or_default(),
            settings_reasoning_effort: params.reasoning_effort.clone().unwrap_or_default(),
            settings_max_tool_rounds: cfg.max_tool_rounds.to_string(),
            settings_max_retries: cfg.max_retries.to_string(),
            settings_num_ctx: String::new(),
            settings_cursor: 0,
            proxy: cfg.proxy.clone(),
            is_logging: cfg.logging,
            log_file,
            token_stats: TokenStats::default(),
            session_usage: TokenStats::default(),
            cloud_models,
            system_prompt: cfg.system_prompt_coder.clone(),
            system_prompt_assistant: cfg.system_prompt_assistant.clone(),
            system_prompt_coder_file: cfg.system_prompt_coder_file.clone(),
            system_prompt_assistant_file: cfg.system_prompt_assistant_file.clone(),
            export_format: ExportFormat::Markdown,
            theme: Theme::selected(),
            show_theme_dialog: false,
            theme_dialog_selection: 0,
            theme_dialog_scroll: 0,
            theme_dialog_focus: ThemeDialogFocus::List,
            theme_dialog_files: Vec::new(),
            theme_backup: Theme::default(),
            theme_preview_active: false,
            cached_output: Vec::new(),
            cached_wrapped: Vec::new(),
            cached_msg_count: 0,
            history_revision: 0,
            cached_history_revision: u64::MAX,
            cached_msg_lines: Vec::new(),
            output_height: 1,
            output_origin: (0, 1),
            edit_marker_hits: Vec::new(),
            cached_edit_marker_widths: (0, 0),
            cached_edit_mode: false,
            cached_edit_selection: usize::MAX,
            edit_enter_at_end: false,
            edit_mode: false,
            edit_selection: 0,
            editing_message: false,
            edit_cursor_line: 0,
            cached_streaming_len: 0,
            cached_streaming_thinking_len: 0,
            cached_width: 0,
            terminal_height: 24,
            output_width: 0,
            session_id,
            session_name: String::new(),
            terminal_state: TerminalState {
                width_pct: cfg.terminal_width_pct,
                ..TerminalState::new()
            },
            justify: cfg.justify,
            settings_justify: cfg.justify,
            show_lsp_dialog: false,
            lsp_dialog_focus: LspDialogFocus::LspEnabled,
            settings_lsp_server: cfg.lsp_server.clone(),
            settings_lsp_workspace: cfg.lsp_workspace.clone(),
            settings_lsp_auto_diagnostics: cfg.lsp_auto_diagnostics,
            settings_kotlin_lsp_server: cfg.kotlin_lsp_server.clone(),
            settings_kotlin_lsp_workspace: cfg.kotlin_lsp_workspace.clone(),
            lsp_dialog_cursor: 0,
            hintbar: cfg.hintbar,
            selection_start: None,
            selection_end: None,
            selecting: false,
            primary_selection: crate::primary_selection::PrimarySelection::new(),
            show_retry_paused: false,
            retry_paused_message: String::new(),
            pending_continuation: false,
            continuation_count: 0,
            request_count: 0,
            auto_continue_count: 0,
            max_auto_continues: cfg.max_auto_continues,
            last_stats: TokenStats::default(),
            last_prompt_estimate: 0,
            last_response_estimate: 0,
            lsp: crate::lsp::LspManager::new(),
            lsp_enabled: cfg.lsp,
            lsp_server: cfg.lsp_server.clone(),
            lsp_workspace: cfg.lsp_workspace.clone(),
            kotlin_lsp_enabled: cfg.kotlin_lsp,
            kotlin_lsp_server: cfg.kotlin_lsp_server.clone(),
            kotlin_lsp_workspace: cfg.kotlin_lsp_workspace.clone(),
            lsp_auto_diagnostics: cfg.lsp_auto_diagnostics,
            last_edited_file: None,
            last_autosave: None,
            session_dir,
            log_directory: log_directory.clone(),
        };
        // Point LSP server stderr at the configured log directory.
        app.lsp.set_log_path(log_directory);
        app.lsp.set_session_id(&app.session_id);
        app.session_name = app.session_id.clone();
        log_to_file(
            app.is_logging,
            &app.log_file,
            &app.session_id,
            "START",
            "Program started",
        );
        // LSP: start servers for enabled languages.
        if cfg.lsp {
            let server = cfg.lsp_server.clone();
            let _ = app.lsp.start(
                "rust",
                lsp_root.clone(),
                crate::lsp::LspConnect::Stdio { bin: server },
            );
        }
        // Kotlin LSP: connect if enabled in config, or auto-detected from
        // a Kotlin / Android Studio project in the workspace.
        if cfg.kotlin_lsp || crate::lsp::detect_kotlin_project(&kotlin_lsp_root) {
            let addr = cfg.kotlin_lsp_server.clone();
            let _ = app.lsp.start(
                "kotlin",
                kotlin_lsp_root,
                crate::lsp::LspConnect::Tcp { addr },
            );
        }
        app.fetch_models_async();
        // Kick off auto-detection of the default model's context window so
        // requests can overcome Ollama's default 2048-token limit.
        let is_cloud = app.cloud_models.iter().any(|m| m.name == app.model_name);
        if !is_cloud {
            app.fetch_ctx_async(app.model_name.clone());
        }
        app
    }

    pub fn handle_global_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }

        if self.show_retry_paused {
            match key.code {
                KeyCode::Enter | KeyCode::Esc | KeyCode::Char(' ') => {
                    self.show_retry_paused = false;
                }
                _ => {}
            }
            return;
        }

        // Terminal focus mode: nearly every key goes straight to the PTY.
        // Ctrl+~ - escape hatches: they close the terminal.
        // F7 stops an in-flight request (e.g. the agentic loop driving
        // this terminal); with no request running F7 goes to the PTY.
        if self.focus == Focus::Terminal {
            if (matches!(key.code, KeyCode::Char('~'))
                    && key.modifiers.contains(KeyModifiers::CONTROL))
            {
                self.terminal_state.close();
                self.focus = Focus::Input;
                self.input_mode = InputMode::Input;
                self.status_message = "Terminal closed".to_string();
                return;
            }
            let application_cursor = self.terminal_state.application_cursor();
            if let Some(bytes) = key_to_pty_bytes(&key, application_cursor) {
                let _ = self.terminal_state.send_raw(&bytes);
            }
            return;
        }

        match key.code {
            // F4 (Edit), F5 (Continue), F6 (Workflow), F7 (Stop),
            // F8 (Term/CloseTerm), F9 (Menu), F10 (Exit) — shared with
            // the keybar mouse hit-test (`function_key_action`). Note:
            // while the terminal panel holds keyboard focus these keys
            // go to the PTY instead (see the terminal-focus block above).
            KeyCode::F(n) if (4..=10).contains(&n) => {
                self.function_key_action(n);
                return;
            }
            KeyCode::Char('t' | 'T') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if self.terminal_state.is_running() {
                    self.terminal_state.visible = !self.terminal_state.visible;
                    if !self.terminal_state.visible && self.focus == Focus::Terminal {
                        self.focus = Focus::Input;
                        self.input_mode = InputMode::Input;
                    }
                } else {
                    let result = self.terminal_state.open("bash");
                    self.status_message = result;
                }
                return;
            }
            KeyCode::Left
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && key.modifiers.contains(KeyModifiers::SHIFT) =>
            {
                if !self.terminal_state.is_running() {
                    self.terminal_state.open("bash");
                }
                if self.terminal_state.width_pct > 20 {
                    self.terminal_state.width_pct -= 5;
                    self.status_message =
                        format!("Terminal width: {}%", self.terminal_state.width_pct);
                }
                return;
            }
            KeyCode::Right
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && key.modifiers.contains(KeyModifiers::SHIFT) =>
            {
                if !self.terminal_state.is_running() {
                    self.terminal_state.open("bash");
                }
                if self.terminal_state.width_pct < 80 {
                    self.terminal_state.width_pct += 5;
                    self.status_message =
                        format!("Terminal width: {}%", self.terminal_state.width_pct);
                }
                return;
            }
            _ => {}
        }

        if self.show_quit_confirm {
            self.handle_quit_confirm_key(key);
            return;
        }
        if self.show_delete_confirm {
            self.handle_delete_confirm_key(key);
            return;
        }
        if self.show_about {
            self.handle_about_key(key);
            return;
        }
        if self.show_load_dialog {
            self.handle_load_dialog_key(key);
            return;
        }
        if self.show_save_dialog {
            self.handle_save_dialog_key(key);
            return;
        }
        if self.show_file_dialog {
            self.handle_file_dialog_key(key);
            return;
        }
        if self.show_model_dialog {
            self.handle_model_dialog_key(key);
            return;
        }
        if self.show_workflow_dialog {
            self.handle_workflow_dialog_key(key);
            return;
        }
        if self.show_settings_dialog {
            self.handle_settings_dialog_key(key);
            return;
        }
        if self.show_lsp_dialog {
            self.handle_lsp_dialog_key(key);
            return;
        }
        if self.show_theme_dialog {
            self.handle_theme_dialog_key(key);
            return;
        }
        if self.edit_mode {
            self.handle_edit_mode_key(key);
            return;
        }
        match self.input_mode {
            InputMode::Normal => self.handle_output_key(key),
            InputMode::Input => self.handle_input_key(key),
            InputMode::Menu => self.handle_menu_key(key),
        }
    }

    /// Key handling while F4 edit mode is active. The ✎ editor reuses
    /// the normal textarea bindings; otherwise the output panel turns
    /// into a message selector.
    fn handle_edit_mode_key(&mut self, key: KeyEvent) {
        if self.editing_message {
            match key.code {
                KeyCode::Esc => self.cancel_message_edit(),
                KeyCode::Enter if key.modifiers != KeyModifiers::ALT => {
                    self.commit_message_edit()
                }
                _ => self.handle_input_key(key),
            }
            return;
        }
        match key.code {
            KeyCode::Esc => self.exit_edit_mode(),
            // Ordinary output scrolling is unchanged in edit mode and
            // never changes which message is selected for editing.
            KeyCode::Up => self.scroll_up(),
            KeyCode::Down => self.scroll_down(),
            KeyCode::PageUp => self.page_up(),
            KeyCode::PageDown => self.page_down(),
            KeyCode::Home => self.home(),
            KeyCode::End => self.end(),
            // Message selection has dedicated keys: previous / next.
            KeyCode::Char('p') | KeyCode::Char('P') => self.edit_move(-1),
            KeyCode::Char('n') | KeyCode::Char('N') => self.edit_move(1),
            KeyCode::Enter | KeyCode::Char('e') => self.begin_message_edit(),
            KeyCode::Delete | KeyCode::Char('d') | KeyCode::Char('x') => {
                self.request_delete_selected_message()
            }
            KeyCode::Tab => {
                // Keep focus semantics predictable: edit mode always
                // operates on the output panel.
            }
            _ => {}
        }
    }

    fn handle_output_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Tab => {
                self.cycle_focus();
            }
            KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_export_dialog();
            }
            KeyCode::Up => self.scroll_up(),
            KeyCode::Down => self.scroll_down(),
            KeyCode::PageUp => self.page_up(),
            KeyCode::PageDown => self.page_down(),
            KeyCode::Home => self.home(),
            KeyCode::End => self.end(),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(text) = self.selected_text() {
                    if let Some(ref mut cb) = self.clipboard {
                        match cb.set_text(text.trim_end().to_string()) {
                            Ok(_) => {
                                self.status_message = "Copied selection to clipboard".to_string()
                            }
                            Err(e) => self.status_message = format!("Clipboard write: {}", e),
                        }
                    } else {
                        self.status_message = "No clipboard available".to_string();
                    }
                } else {
                    self.status_message = "Nothing selected".to_string();
                }
            }
            KeyCode::Char(c) => {
                self.input_mode = InputMode::Input;
                self.focus = Focus::Input;
                self.textarea.insert_char(c);
            }
            KeyCode::Enter => {
                self.input_mode = InputMode::Input;
                self.focus = Focus::Input;
            }
            _ => {}
        }
    }

    /// Cycle keyboard focus through the visible windows:
    /// Output → Terminal (if visible) → back to Output.
    fn cycle_focus(&mut self) {
        let terminal_visible = self.terminal_state.visible && self.terminal_state.is_running();
        match self.focus {
            Focus::Output => {
                if terminal_visible {
                    self.focus = Focus::Terminal;
                    self.status_message =
                        "Terminal focused — keystrokes go to the shell. F8/^G: close terminal"
                            .to_string();
                } else {
                    self.focus = Focus::Input;
                    self.input_mode = InputMode::Input;
                    self.status_message = "Input focused".to_string();
                }
            }
            Focus::Terminal | Focus::Input => {
                self.focus = Focus::Output;
                self.input_mode = InputMode::Normal;
                self.status_message = "Output focused".to_string();
            }
        }
    }

    /// Insert pasted text (bracketed paste from the terminal, or the
    /// Ctrl+V clipboard path). Newlines in the pasted text become literal
    /// newlines in the textarea — they must NOT be interpreted as the
    /// Enter key (which sends the input to the model).
    fn insert_paste_text(&mut self, text: &str) {
        let len = text.len();
        // Normalize CRLF/CR from clipboard/selection sources to '\n'.
        for ch in text.chars().filter(|&c| c != '\r') {
            if ch == '\n' {
                self.textarea.insert_newline();
            } else {
                self.textarea.insert_char(ch);
            }
        }
        self.status_message = format!("Pasted {} bytes", len);
    }

    /// Bracketed-paste event from the terminal. In terminal focus mode the
    /// pasted bytes go straight to the PTY (newlines become CR so the child
    /// sees line submissions); otherwise only the chat input accepts pasted
    /// text — newlines stay literal and never trigger "send to model".
    pub fn handle_paste(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.focus == Focus::Terminal {
            // The PTY speaks raw TTY: line endings are carriage returns.
            let data = if text.contains('\r') {
                text.to_string()
            } else {
                text.replace('\n', "\r")
            };
            let _ = self.terminal_state.send_raw(&data);
            return;
        }
        if self.input_mode == InputMode::Input && self.focus == Focus::Input {
            self.insert_paste_text(text);
        }
    }

    fn handle_input_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => {
                if key.modifiers == KeyModifiers::ALT {
                    self.textarea.input(key);
                } else if !self.textarea.lines().join("").trim().is_empty() {
                    if self.is_loading {
                        self.status_message =
                            "⚠ Request in progress — wait for it to finish before sending"
                                .to_string();
                    } else {
                        self.send_to_ollama_async();
                    }
                }
            }
            KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.textarea.select_all();
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.textarea.copy();
                let yank = self.textarea.yank_text();
                if !yank.is_empty() {
                    if let Some(ref mut cb) = self.clipboard {
                        match cb.set_text(&yank) {
                            Ok(_) => self.status_message = "Copied to clipboard".to_string(),
                            Err(e) => self.status_message = format!("Clipboard write: {}", e),
                        }
                    } else {
                        self.status_message = "No clipboard available".to_string();
                    }
                } else {
                    self.status_message = "Nothing selected".to_string();
                }
            }
            KeyCode::Char('v') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(ref mut cb) = self.clipboard {
                    match cb.get_text() {
                        Ok(text) => {
                            self.insert_paste_text(&text);
                        }
                        Err(e) => self.status_message = format!("Clipboard read: {}", e),
                    }
                } else {
                    self.status_message = "No clipboard available".to_string();
                }
            }
            KeyCode::Tab => {
                self.tab_complete_model();
            }
            _ => {
                self.textarea.input(key);
            }
        }
    }

    fn tab_complete_model(&mut self) {
        let text = self.textarea.lines().join("");
        let lower = text.to_lowercase();

        let prefix = if lower.starts_with("/use ") {
            Some("/use ")
        } else if lower.starts_with("/model ") {
            Some("/model ")
        } else {
            None
        };

        let Some(cmd_prefix) = prefix else {
            return;
        };

        let partial = text[cmd_prefix.len()..].trim_start().to_string();
        if partial.is_empty() {
            return;
        }

        let mut matches: Vec<String> = self
            .available_models
            .iter()
            .filter(|m| m.to_lowercase().starts_with(&partial.to_lowercase()))
            .cloned()
            .collect();
        for m in &self.cloud_models {
            if m.name.to_lowercase().starts_with(&partial.to_lowercase())
                && !matches.contains(&m.name)
            {
                matches.push(m.name.clone());
            }
        }

        match matches.len() {
            0 => {
                self.status_message = format!("No models match '{}'", partial);
            }
            1 => {
                let completed = &matches[0];
                let new_text = format!("{}{}", cmd_prefix, completed);
                self.textarea = TextArea::default();
                for ch in new_text.chars() {
                    self.textarea.insert_char(ch);
                }
            }
            _ => {
                let common = common_prefix(&matches);
                if common.len() > partial.len() {
                    let new_text = format!("{}{}", cmd_prefix, common);
                    self.textarea = TextArea::default();
                    for ch in new_text.chars() {
                        self.textarea.insert_char(ch);
                    }
                }
                self.status_message = format!("Matches: {}", matches.join(", "));
            }
        }
    }

    fn handle_menu_key(&mut self, key: KeyEvent) {
        let action = self.main_menu.handle_key(key);
        self.handle_menu_action(action);
        // Esc closes the menu without producing an action — leave Menu
        // input mode too, otherwise the menu disappears visually but
        // keystrokes keep being routed to it (typed text is swallowed
        // and the keybar keeps showing the menu hints).
        if !self.main_menu.is_open() {
            self.input_mode = InputMode::Normal;
        }
    }

    fn open_menu(&mut self) {
        self.main_menu.open(ActiveMenu::File);
        self.input_mode = InputMode::Menu;
    }

    fn handle_menu_action(&mut self, action: MenuAction) {
        match action {
            MenuAction::None => {}
            MenuAction::NewSession => self.new_session(),
            MenuAction::LoadSession => self.open_load_session_dialog(),
            MenuAction::SaveSession => self.open_save_dialog(),
            MenuAction::ExportChat => self.open_export_dialog(),
            MenuAction::Quit => self.open_quit_confirm(),
            MenuAction::OpenModelDialog => self.open_model_dialog(),
            MenuAction::OpenWorkflowDialog => self.open_workflow_dialog(),
            MenuAction::ToggleTerminal => {
                if self.terminal_state.is_running() {
                    if self.terminal_state.visible {
                        self.terminal_state.visible = false;
                        self.status_message = "Terminal hidden".to_string();
                    } else {
                        self.terminal_state.visible = true;
                        self.status_message = "Terminal shown".to_string();
                    }
                } else {
                    let result = self.terminal_state.open("bash");
                    self.status_message = result;
                }
            }
            MenuAction::ToggleHintbar => {
                self.hintbar = !self.hintbar;
                self.status_message = if self.hintbar {
                    "Hintbar: ON".to_string()
                } else {
                    "Hintbar: OFF".to_string()
                };
            }
            MenuAction::OpenSettingsDialog => self.open_settings_dialog(),
            MenuAction::OpenThemeDialog => self.open_theme_dialog(),
            MenuAction::OpenLspDialog => self.open_lsp_dialog(),
            MenuAction::ShowAbout => self.show_about = true,
        }
        if !matches!(action, MenuAction::None) {
            self.input_mode = InputMode::Normal;
        }
    }

    fn execute_terminal_tool(&mut self, name: &str, args_json: &str) -> Option<String> {
        match name {
            "terminal_open" => {
                let args: serde_json::Value =
                    serde_json::from_str(args_json).unwrap_or(serde_json::json!({}));
                let command = args["command"].as_str().unwrap_or("");
                let result = self.terminal_state.open(command);
                let cursor = self.terminal_state.core.lock().unwrap().raw.total_bytes_written;
                Some(
                    serde_json::json!({
                        "status": result,
                        "cursor": cursor,
                    })
                    .to_string(),
                )
            }
            "terminal_send" => {
                let args: serde_json::Value =
                    serde_json::from_str(args_json).unwrap_or(serde_json::json!({}));
                let input = args["input"].as_str().unwrap_or("");
                // Decode `\u001b[A`, `\u0003`, `\t`, ... into real bytes
                // before writing to the PTY, so arrow/F-keys and control
                // characters actually reach the child app (see
                // `decode_terminal_escapes`).
                let decoded = decode_terminal_escapes(input);
                Some(self.terminal_state.send_input(&decoded))
            }
            "terminal_read" => {
                let args: serde_json::Value =
                    serde_json::from_str(args_json).unwrap_or(serde_json::json!({}));
                let cursor = args["cursor"].as_u64();
                let result = self.terminal_state.read_buffer_incremental(cursor);
                Some(result.to_string())
            }
            "terminal_close" => Some(self.terminal_state.close()),
            "terminal_mouse_click" => {
                let args: serde_json::Value =
                    serde_json::from_str(args_json).unwrap_or(serde_json::json!({}));
                Some(self.terminal_mouse_tool(&args, MouseEventKind::Press, true))
            }
            "terminal_mouse_press" => {
                let args: serde_json::Value =
                    serde_json::from_str(args_json).unwrap_or(serde_json::json!({}));
                Some(self.terminal_mouse_tool(&args, MouseEventKind::Press, false))
            }
            "terminal_mouse_release" => {
                let args: serde_json::Value =
                    serde_json::from_str(args_json).unwrap_or(serde_json::json!({}));
                Some(self.terminal_mouse_tool(&args, MouseEventKind::Release, false))
            }
            "terminal_mouse_move" => {
                let args: serde_json::Value =
                    serde_json::from_str(args_json).unwrap_or(serde_json::json!({}));
                Some(self.terminal_mouse_tool(&args, MouseEventKind::Move, false))
            }
            "terminal_mouse_wheel" => {
                let args: serde_json::Value =
                    serde_json::from_str(args_json).unwrap_or(serde_json::json!({}));
                let delta = args["delta_y"].as_i64().unwrap_or(-1);
                let button = if delta >= 0 {
                    MouseButton::WheelUp
                } else {
                    MouseButton::WheelDown
                };
                let mut ev = parse_mouse_args(&args, MouseEventKind::Wheel);
                ev.button = button;
                Some(self.terminal_state.send_mouse_event(&ev))
            }
            _ => None,
        }
    }

    /// Shared handler for the `terminal_mouse_*` tools (except wheel,
    /// which sets its own button). Parses the common args, optionally
    /// appends a matching release so a "click" is a full press+release.
    fn terminal_mouse_tool(
        &mut self,
        args: &serde_json::Value,
        kind: MouseEventKind,
        with_release: bool,
    ) -> String {
        let ev = parse_mouse_args(args, kind);
        let mut out = self.terminal_state.send_mouse_event(&ev);
        if with_release && kind == MouseEventKind::Press {
            let rel = MouseEventSpec {
                kind: MouseEventKind::Release,
                button: ev.button,
                x: ev.x,
                y: ev.y,
                modifiers: ev.modifiers,
            };
            let rel_out = self.terminal_state.send_mouse_event(&rel);
            // Fold both results into one JSON object.
            let mut a: serde_json::Value =
                serde_json::from_str(&out).unwrap_or(serde_json::json!({}));
            let b: serde_json::Value =
                serde_json::from_str(&rel_out).unwrap_or(serde_json::json!({}));
            a["release"] = b;
            out = a.to_string();
        }
        out
    }

    // ─── LSP (rust-analyzer) ─────────────────────────────────────────

    /// Starts (or restarts) the rust-analyzer LSP server rooted at `root`.
    /// Warns but continues when the root has no `Cargo.toml` (single-file
    /// analysis still works); on spawn/handshake failure the client is
    /// left in `Failed` state and the tools report it.
    pub fn start_lsp(&mut self, root: PathBuf, server_bin: String) {
        if !root.join("Cargo.toml").exists() {
            self.messages.push(ChatMessage::app(format!(
                "⚠ No Cargo.toml in {} — rust-analyzer will only parse single files.",
                root.display()
            )));
        }
        match self.lsp.start(
            "rust",
            root.clone(),
            crate::lsp::LspConnect::Stdio { bin: server_bin },
        ) {
            Ok(()) => {
                self.status_message = format!("LSP: rust-analyzer running ({})", root.display());
                self.log_event("LSP", &format!("started in {}", root.display()));
            }
            Err(e) => {
                self.status_message = format!("LSP failed: {}", e);
                self.log_event("LSP", &format!("start failed: {}", e));
            }
        }
    }

    /// Stops the LSP server for a language (`shutdown` + `exit`, then kill).
    pub fn stop_lsp(&mut self) {
        self.lsp.stop("rust");
        self.status_message = "LSP: stopped".to_string();
        self.log_event("LSP", "stopped");
    }

    /// Unified tool dispatch: terminal tools → LSP tools → stateless tools,
    /// then the auto-diagnostics hook for file edits.
    fn execute_tool(&mut self, name: &str, args: &str) -> String {
        // Single choke point for path arguments: expand shell-style `~`
        // so `~/git/Rustama` reaches the LSP layer (and the tracking
        // hooks below) as a filesystem-valid path. Stateless tools
        // expand again themselves — a no-op on absolute paths. The
        // shell expands `~` on its own for bash/terminal commands.
        let args = &crate::tools::expand_path_args(args);
        if matches!(name, "edit_file" | "write_file") {
            let parsed: serde_json::Value =
                serde_json::from_str(args).unwrap_or(serde_json::json!({}));
            if let Some(p) = parsed["path"].as_str() {
                self.last_edited_file = Some(PathBuf::from(p));
            }
        }
        let mut result = self
            .execute_terminal_tool(name, args)
            .or_else(|| {
                self.lsp
                    .execute_tool(name, args, self.last_edited_file.as_deref())
            })
            .unwrap_or_else(|| execute_tool_call(name, args, &self.proxy));
        self.lsp
            .append_edit_diagnostics(self.lsp_auto_diagnostics, name, args, &mut result);
        result
    }

    pub fn scroll_up(&mut self) {
        // Mouse wheel over the file dialog drives the selection bar (mc
        // panel convention); the viewport follows via adjust_scroll.
        if self.show_file_dialog {
            self.file_dialog_select_prev();
            return;
        }
        if self.show_theme_dialog {
            self.theme_dialog_select_prev();
            return;
        }
        self.auto_scroll = false;
        self.scroll_offset = self.scroll_offset.saturating_sub(1);
    }

    pub fn scroll_down(&mut self) {
        if self.show_file_dialog {
            self.file_dialog_select_next();
            return;
        }
        if self.show_theme_dialog {
            self.theme_dialog_select_next();
            return;
        }
        self.scroll_offset = self.scroll_offset.saturating_add(1);
    }

    pub fn page_up(&mut self) {
        self.auto_scroll = false;
        let page = self.terminal_height.saturating_sub(4);
        self.scroll_offset = self.scroll_offset.saturating_sub(page);
    }

    pub fn page_down(&mut self) {
        let page = self.terminal_height.saturating_sub(4);
        self.scroll_offset = self.scroll_offset.saturating_add(page);
    }

    pub fn home(&mut self) {
        self.auto_scroll = false;
        self.scroll_offset = 0;
    }

    pub fn end(&mut self) {
        self.auto_scroll = true;
    }

    pub fn set_auto_scroll(&mut self) {
        self.auto_scroll = true;
        self.scroll_offset = u16::MAX;
    }

    // ─── F4 edit mode: remove / edit messages in the context ───

    /// Toggle edit mode (F4). On entry the cursor lands on the last
    /// message; on exit any open message editor is discarded. Refused
    /// while a request is in flight — deleting mid-stream would race
    /// the tool-call / continuation machinery.
    pub fn toggle_edit_mode(&mut self) {
        if self.edit_mode {
            self.exit_edit_mode();
            return;
        }
        if self.is_loading {
            self.status_message =
                "⚠ Stop the request (F7) before editing the context".to_string();
            return;
        }
        self.edit_mode = true;
        self.edit_selection = self.messages.len().saturating_sub(1);
        self.edit_cursor_line = 0;
        // Resolve the end position only after the fresh marker-bearing
        // lines exist. The selected message is the last one; its marker
        // can be brought into view explicitly with N/P if its body is
        // longer than the viewport.
        self.auto_scroll = true;
        self.scroll_offset = u16::MAX;
        self.edit_enter_at_end = true;
        self.focus = Focus::Output;
        self.input_mode = InputMode::Normal;
        self.selection_start = None;
        self.selection_end = None;
        self.selecting = false;
        self.status_message = "Editing context".to_string();
    }

    /// Leave edit mode, discarding any open message editor.
    pub fn exit_edit_mode(&mut self) {
        if self.editing_message {
            self.cancel_message_edit();
        }
        self.edit_mode = false;
        self.status_message = "Edit mode off".to_string();
    }

    /// True when `idx` is inside the message list.
    fn edit_target_valid(&self, idx: usize) -> bool {
        idx < self.messages.len()
    }

    /// The (kind label, editable text) payload for the ✎ editor.
    /// Tool calls edit their arguments JSON; tool results edit their
    /// content; file messages edit the file body.
    fn message_edit_payload(&self, idx: usize) -> Option<(String, String)> {
        let msg = self.messages.get(idx)?;
        let payload = match msg {
            ChatMessage::User { .. } => ("message".to_string(), self.message_text(idx)),
            ChatMessage::Assistant { .. } => ("message".to_string(), self.message_text(idx)),
            ChatMessage::System { .. } => ("message".to_string(), self.message_text(idx)),
            ChatMessage::App { .. } => ("message".to_string(), self.message_text(idx)),
            ChatMessage::Thinking { .. } => ("message".to_string(), self.message_text(idx)),
            ChatMessage::FileContent { name, content, .. } => {
                (format!("file {}", name), content.clone())
            }
            ChatMessage::ToolCall { name, arguments, .. } => {
                (format!("{} arguments", name), arguments.clone())
            }
            ChatMessage::ToolResult { name, content, .. } => {
                (format!("{} result", name), content.clone())
            }
        };
        Some(payload)
    }

    /// The plain text of a text-carrying message (User/Assistant/
    /// System/App/Thinking). Empty for the other variants.
    fn message_text(&self, idx: usize) -> String {
        match self.messages.get(idx) {
            Some(
                ChatMessage::User { text, .. }
                | ChatMessage::Assistant { text, .. }
                | ChatMessage::System { text, .. }
                | ChatMessage::App { text, .. }
                | ChatMessage::Thinking { text, .. },
            ) => text.clone(),
            _ => String::new(),
        }
    }

    /// Open the ✎ editor for the selected message: its text is loaded
    /// into the input box; Enter commits back into the message instead
    /// of sending a request.
    pub fn begin_message_edit(&mut self) {
        if !self.edit_mode {
            return;
        }
        let idx = self.edit_selection;
        let Some((_kind, text)) = self.message_edit_payload(idx) else {
            return;
        };
        self.editing_message = true;
        self.textarea = TextArea::default();
        for (i, line) in text.lines().enumerate() {
            if i > 0 {
                self.textarea.insert_newline();
            }
            self.textarea.insert_str(line);
        }
        self.focus = Focus::Input;
        self.input_mode = InputMode::Input;
        self.status_message = "Editing context".to_string();
    }

    /// Commit the input-box text back into the edited message, keeping
    /// its timestamp, and return to edit mode.
    pub fn commit_message_edit(&mut self) {
        if !self.editing_message {
            return;
        }
        let idx = self.edit_selection;
        let new_text = self.textarea.lines().join("\n");
        self.textarea = TextArea::default();
        self.editing_message = false;
        if !self.edit_target_valid(idx) {
            return;
        }
        match &mut self.messages[idx] {
            ChatMessage::User { text, .. }
            | ChatMessage::Assistant { text, .. }
            | ChatMessage::System { text, .. }
            | ChatMessage::App { text, .. }
            | ChatMessage::Thinking { text, .. } => *text = new_text,
            ChatMessage::FileContent { content, .. } => *content = new_text,
            ChatMessage::ToolCall { arguments, .. } => *arguments = new_text,
            ChatMessage::ToolResult { content, .. } => *content = new_text,
        }
        self.history_revision = self.history_revision.wrapping_add(1);
        self.focus = Focus::Output;
        self.input_mode = InputMode::Normal;
        self.status_message = format!("Message #{} updated", idx + 1);
        self.autosave_session();
    }

    /// Discard the open ✎ editor without touching the message.
    pub fn cancel_message_edit(&mut self) {
        if !self.editing_message {
            return;
        }
        self.editing_message = false;
        self.textarea = TextArea::default();
        self.focus = Focus::Output;
        self.input_mode = InputMode::Normal;
        self.status_message = "Edit cancelled".to_string();
    }

    /// Delete the selected message (✖ / Del). A tool result whose call
    /// is deleted too goes with it (and vice versa) so the API never
    /// sees an orphaned tool_call / tool role pair; a warning is shown
    /// when that happens.
    pub fn delete_selected_message(&mut self) {
        if !self.edit_mode || !self.edit_target_valid(self.edit_selection) {
            return;
        }
        let idx = self.edit_selection;
        let removed = self.messages.remove(idx);
        let mut extra = 0usize;
        // Keep tool call ↔ result pairs intact: deleting one side
        // removes its partner, otherwise the next request carries an
        // orphaned tool_call_id (hard 400 on cloud APIs).
        match removed {
            ChatMessage::ToolCall { tool_call_id: Some(id), .. } => {
                if let Some(pos) = self.messages.iter().position(|m| {
                    matches!(m, ChatMessage::ToolResult { tool_call_id: Some(rid), .. } if *rid == id)
                }) {
                    self.messages.remove(pos);
                    extra += 1;
                }
            }
            ChatMessage::ToolResult { tool_call_id: Some(id), .. } => {
                if let Some(pos) = self.messages.iter().position(|m| {
                    matches!(m, ChatMessage::ToolCall { tool_call_id: Some(cid), .. } if *cid == id)
                }) {
                    self.messages.remove(pos);
                    extra += 1;
                }
            }
            _ => {}
        }
        if self.edit_selection >= self.messages.len() {
            self.edit_selection = self.messages.len().saturating_sub(1);
        }
        // Invalidate both history and wrapped output immediately. A
        // length check alone misses same-length text edits, and stale
        // marker hit regions must never survive a deletion.
        self.history_revision = self.history_revision.wrapping_add(1);
        self.edit_marker_hits.clear();
        self.scroll_edit_selection_into_view();
        self.status_message = if extra > 0 {
            format!("Message removed (its tool pair went with it) — {} left", self.messages.len())
        } else {
            format!("Message removed — {} left", self.messages.len())
        };
        self.autosave_session();
    }

    /// Move the edit-mode cursor by `delta` messages (clamped).
    pub fn edit_move(&mut self, delta: i64) {
        if self.messages.is_empty() {
            return;
        }
        let last = self.messages.len() as i64 - 1;
        let next = (self.edit_selection as i64 + delta).clamp(0, last);
        self.edit_selection = next as usize;
        self.scroll_edit_selection_into_view();
    }

    /// Mouse handling in edit mode. The marker regions come straight
    /// from the rendered spans, so panel position, scrolling, and span
    /// widths cannot make the visible and clickable markers disagree.
    fn handle_edit_mode_click(&mut self, col: u16, row: u16) {
        self.focus = Focus::Output;
        self.input_mode = InputMode::Normal;
        self.auto_scroll = false;
        if let Some(hit) = self.edit_marker_hits.iter().find(|hit| {
            hit.y == row && col >= hit.x && col < hit.x.saturating_add(hit.width)
        }) {
            let (msg, marker) = (hit.msg, hit.marker);
            self.edit_selection = msg;
            match marker {
                EditMarker::Edit => self.begin_message_edit(),
                EditMarker::Delete => self.request_delete_selected_message(),
            }
            return;
        }
        if let Some(msg_idx) = self.message_at_row(row) {
            self.edit_selection = msg_idx;
            self.scroll_edit_selection_into_view();
        }
    }

    /// Map a screen row in the output panel to a message index using
    /// the wrapped-line map built by the renderer. Returns None when
    /// the row is outside the history (border / blank area).
    pub fn message_at_row(&self, row: u16) -> Option<usize> {
        let idx = self.output_line_at_row(row)?;
        self.message_for_wrapped_line(idx)
    }

    /// Message whose block contains wrapped line `line`.
    pub fn message_for_wrapped_line(&self, line: usize) -> Option<usize> {
        if self.cached_msg_lines.is_empty() {
            return None;
        }
        match self.cached_msg_lines.binary_search(&line) {
            Ok(i) => Some(i.min(self.messages.len().saturating_sub(1))),
            Err(0) => None,
            Err(i) => Some((i - 1).min(self.messages.len().saturating_sub(1))),
        }
    }

    /// Keep the selected message's marker visible after N/P, clicking,
    /// or deletion. Ordinary arrow/page scrolling does not call this,
    /// so text scrolling and message selection stay independent.
    fn scroll_edit_selection_into_view(&mut self) {
        let first = self
            .cached_msg_lines
            .get(self.edit_selection)
            .copied()
            .unwrap_or(0);
        self.edit_cursor_line = first;
        let visible = self.output_height.max(1) as usize;
        self.auto_scroll = false;
        let max_scroll = self.cached_wrapped.len().saturating_sub(visible);
        if first < self.scroll_offset as usize {
            self.scroll_offset = first.min(u16::MAX as usize) as u16;
        } else if first >= self.scroll_offset as usize + visible {
            self.scroll_offset = first
                .saturating_add(1)
                .saturating_sub(visible)
                .min(max_scroll)
                .min(u16::MAX as usize) as u16;
        }
    }

    /// Pick a random spinner style for the next request's throbber.
    /// Time-based pseudo-randomness is plenty for cosmetic variety —
    /// no need for a rand dependency.
    pub fn reroll_spinner(&mut self) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos() as usize;
        self.spinner_idx = nanos % SPINNERS.len();
    }

    /// Build the system prompt sent with API requests. Each workflow
    /// mode has its own: Coder uses `system_prompt_coder`, Assistant
    /// uses `system_prompt_assistant`, Chat gets none. AGENTS.md
    /// (~/.config/rustama/AGENTS.md) is appended in Coder mode only —
    /// it holds standing instructions for the coding agent.
    fn build_system_content(&self) -> String {
        let base = match self.chat_mode {
            ChatMode::Chat => return String::new(),
            ChatMode::Coder => {
                if self.system_prompt.is_empty() {
                    Config::default().system_prompt_coder
                } else {
                    self.system_prompt.clone()
                }
            }
            ChatMode::Assistant => {
                if self.system_prompt_assistant.is_empty() {
                    Config::default().system_prompt_assistant
                } else {
                    self.system_prompt_assistant.clone()
                }
            }
        };
        if base.is_empty() {
            return base;
        }
        match (self.chat_mode, load_agents_md()) {
            (ChatMode::Coder, Some(agents)) => format!("{}\n\n# AGENTS.md\n{}", base, agents),
            _ => base,
        }
    }

    /// F7 "Stop": interrupt the in-flight request (streaming answer,
    /// tool round, or retry countdown). Any text received so far is
    /// kept and marked as stopped; no auto-continue or tool round
    /// follows. Instant app-side (is_loading cleared right away); the
    /// request thread notices the cancel flag at the next chunk/tick
    /// and aborts the HTTP stream — its sends then fail on the dropped
    /// channel, so the connection is closed and no more tokens are
    /// generated server-side than already in flight.
    pub fn stop_request(&mut self) {
        if !self.is_loading && self.response_rx.is_none() && !self.retrying {
            self.status_message = "Nothing to stop".to_string();
            return;
        }
        if let Some(flag) = &self.request_cancel {
            flag.store(true, Ordering::Relaxed);
        }
        self.request_cancel = None;
        // Dropping the receiver makes the thread's next send fail.
        self.response_rx = None;
        self.is_loading = false;
        self.retrying = false;
        self.pending_continuation = false;

        if !self.streaming_thinking.is_empty() {
            self.messages
                .push(ChatMessage::thinking(self.streaming_thinking.clone()));
            self.streaming_thinking.clear();
        }
        if !self.streaming_text.is_empty() {
            self.messages
                .push(ChatMessage::assistant(self.streaming_text.clone()));
            self.log_event("ASSISTANT", &self.streaming_text);
            self.streaming_text.clear();
        }
        self.messages
            .push(ChatMessage::app("⏹ Stopped by user (F7)".to_string()));
        self.log_event("STOP", "request interrupted by user (F7)");
        self.autosave_session();
        self.status_message = "⏹ Request stopped".to_string();
        self.set_auto_scroll();
    }

    /// Drains pending stream chunks. Returns true when anything was
    /// consumed (i.e. the UI needs a redraw).
    /// Handle a stalled turn (empty response / dead stream) by resending the
    /// existing conversation without adding a user message. Uses the same
    /// budget as mid-thought auto-continuation (`max_auto_continues`).
    /// Returns true when a retry was kicked off (the caller should `break`
    /// out of the stream loop without clearing `response_rx`/`is_loading`).
    fn maybe_auto_continue(&mut self, reason: &str) -> bool {
        if self.auto_continue_count >= self.max_auto_continues {
            self.messages.push(ChatMessage::app(format!(
                "Auto-continue limit ({}) reached — send a new message to keep going.",
                self.max_auto_continues
            )));
            return false;
        }
        self.auto_continue_count += 1;
        self.log_event(
            "AUTO_CONTINUE",
            &format!(
                "silent attempt {}/{} ({})",
                self.auto_continue_count, self.max_auto_continues, reason
            ),
        );
        self.messages.push(ChatMessage::app(format!(
            "{} — retrying without a new message ({}/{}).",
            reason, self.auto_continue_count, self.max_auto_continues
        )));
        self.set_auto_scroll();
        // An empty override is an internal request with no new chat message.
        self.send_to_ollama_async_with(Some(String::new()));
        true
    }

    pub fn check_responses(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.response_rx {
            loop {
                match rx.try_recv() {
                    Ok(StreamChunk::Text(text)) => {
                        changed = true;
                        self.last_response_estimate += estimate_json_tokens(&serde_json::json!(text));
                        self.streaming_text.push_str(&text);
                        self.retrying = false;
                        self.auto_scroll = true;
                    }
                    Ok(StreamChunk::Thinking(text)) => {
                        changed = true;
                        self.last_response_estimate += estimate_json_tokens(&serde_json::json!(text));
                        self.streaming_thinking.push_str(&text);
                        self.retrying = false;
                        self.auto_scroll = true;
                    }
                    Ok(StreamChunk::StatusTick(msg)) => {
                        changed = true;
                        // Entering a retry countdown detaches autoscroll:
                        // nothing new is being appended, so don't keep the
                        // view pinned to the bottom — the user may scroll
                        // up to read. The Text/Thinking arms re-enable
                        // auto_scroll once streaming actually starts.
                        if !self.retrying {
                            self.auto_scroll = false;
                        }
                        self.status_message = msg;
                        self.retrying = true;
                    }
                    Ok(StreamChunk::Stats(stats)) => {
                        changed = true;
                        // Mid-stream usage report; committed on the next
                        // Done/ToolCalls transition.
                        self.last_stats = stats;
                    }
                    Ok(StreamChunk::Truncated(msg)) => {
                        changed = true;
                        self.status_message = msg.clone();
                        self.retrying = false;
                        self.pending_continuation = true;
                        // Commit any partial thinking
                        if !self.streaming_thinking.is_empty() {
                            self.messages
                                .push(ChatMessage::thinking(self.streaming_thinking.clone()));
                            self.streaming_thinking.clear();
                        }
                        // Commit partial assistant text (may be incomplete)
                        if !self.streaming_text.is_empty() {
                            self.messages
                                .push(ChatMessage::assistant(self.streaming_text.clone()));
                            self.log_event("ASSISTANT", &self.streaming_text);
                            self.streaming_text.clear();
                        }
                        // Discard partial tool-call map (arguments JSON may be incomplete)
                        self.pending_tool_calls.clear();
                        // Push visible warning — Done handler will set_auto_scroll
                        self.messages.push(ChatMessage::app(format!(
                            "⚠ {} Increase max_output_tokens in models_cloud.conf or models_ollama.conf.",
                            msg
                        )));
                    }
                    Ok(StreamChunk::ToolCalls(tool_calls)) => {
                        changed = true;
                        if !self.streaming_thinking.is_empty() {
                            self.messages
                                .push(ChatMessage::thinking(self.streaming_thinking.clone()));
                            self.streaming_thinking.clear();
                        }
                        if !self.streaming_text.is_empty() {
                            self.messages
                                .push(ChatMessage::assistant(self.streaming_text.clone()));
                            self.log_event("ASSISTANT", &self.streaming_text);
                            self.streaming_text.clear();
                        }
                        let mut consecutive_unknown = 0;
                        for tc in &tool_calls {
                            let name = tc["function"]["name"]
                                .as_str()
                                .unwrap_or("unknown")
                                .to_string();
                            let args = if tc["function"]["arguments"].is_string() {
                                tc["function"]["arguments"].as_str().unwrap().to_string()
                            } else {
                                tc["function"]["arguments"].to_string()
                            };

                            if name == "unknown" || name == "call_unknown" {
                                consecutive_unknown += 1;
                                if consecutive_unknown >= 3 {
                                    break;
                                }
                            } else {
                                consecutive_unknown = 0;
                            }

                            let tool_call_id = Some(
                                tc["id"]
                                    .as_str()
                                    .map(|s| s.to_string())
                                    .unwrap_or_else(|| format!("call_{}", &name)),
                            );

                            self.messages.push(ChatMessage::tool_call(
                                name.clone(),
                                args.clone(),
                                tool_call_id.clone(),
                            ));

                            let result = self.execute_tool(&name, &args);
                            self.tool_call_count += 1;
                            self.tool_call_log
                                .push((name.clone(), args.clone(), result.clone()));
                            self.log_event(
                                "TOOL_CALL",
                                &format!("{}({}) -> {}", name, args, truncate(&result, 500)),
                            );

                            self.messages.push(ChatMessage::tool_result(
                                name,
                                result,
                                tool_call_id,
                            ));
                        }
                        self.pending_tool_calls = tool_calls;
                        self.is_loading = false;
                        // The finish chunk carried usage (sent as Stats): commit it.
                        // Token info is rendered in the status bar's own token slot,
                        // never in the message slot.
                        if self.last_stats.has_usage() {
                            self.token_stats = self.last_stats.clone();
                            self.session_usage.accumulate(&self.last_stats);
                        }
                        self.response_rx = None;
                        self.tool_round_count += 1;
                        if self.tool_round_count >= self.max_tool_rounds {
                            self.messages.push(ChatMessage::app(format!(
                                "Reached max tool rounds ({}/{} rounds, {} tool calls). Stopping.",
                                self.tool_round_count, self.max_tool_rounds, self.tool_call_count
                            )));
                            self.set_auto_scroll();
                            break;
                        }
                        self.send_tool_results_async();
                        break;
                    }
                    Ok(StreamChunk::Done(stats)) => {
                        changed = true;
                        self.retrying = false;
                        // A bare `[DONE]` sentinel or stream close reports default
                        // stats; keep the ones received earlier via Stats.
                        self.token_stats = if stats.has_usage() {
                            stats
                        } else {
                            self.last_stats.clone()
                        };
                        self.session_usage.accumulate(&self.token_stats);

                        // If Truncated already committed the partial text, handle continuation
                        if self.pending_continuation {
                            self.pending_continuation = false;
                            self.is_loading = false;
                            // Token info belongs to the status bar's token slot only.
                            self.status_message.clear();
                            self.response_rx = None;
                            if self.chat_mode.uses_tools() && self.continuation_count < 3 {
                                self.continuation_count += 1;
                                self.messages.push(ChatMessage::app(format!(
                                    "Auto-continuing (attempt {}/3)...",
                                    self.continuation_count
                                )));
                                self.set_auto_scroll();
                                self.send_to_ollama_async_with(Some(
                                    "Your previous response was truncated by the output token limit. Continue exactly from where you stopped.".to_string()
                                ));
                                break;
                            }
                            self.continuation_count = 0;
                            self.set_auto_scroll();
                            break;
                        }

                        if !self.streaming_thinking.is_empty() {
                            self.messages
                                .push(ChatMessage::thinking(self.streaming_thinking.clone()));
                            self.streaming_thinking.clear();
                        }
                        if !self.streaming_text.is_empty() {
                            let text = self.streaming_text.clone();
                            let parsed_tool_calls = parse_text_tool_calls(&text);
                            if self.chat_mode.uses_tools() && !parsed_tool_calls.is_empty() {
                                for tc in &parsed_tool_calls {
                                    let name = tc["name"].as_str().unwrap_or("unknown").to_string();
                                    let args = tc["parameters"].to_string();
                                    let tc_id = format!("call_{}", &name);
                                    self.messages.push(ChatMessage::tool_call(
                                        name.clone(),
                                        args.clone(),
                                        Some(tc_id.clone()),
                                    ));
                                    let result = self.execute_tool(&name, &args);
                                    self.tool_call_count += 1;
                                    self.tool_call_log.push((
                                        name.clone(),
                                        args.clone(),
                                        result.clone(),
                                    ));
                                    self.log_event(
                                        "TOOL_CALL",
                                        &format!(
                                            "{}({}) -> {}",
                                            name,
                                            args,
                                            truncate(&result, 500)
                                        ),
                                    );
                                    self.messages.push(ChatMessage::tool_result(
                                        name,
                                        result,
                                        Some(tc_id),
                                    ));
                                }
                                self.streaming_thinking.clear();
                                self.streaming_text.clear();
                                self.is_loading = false;
                                // Token info belongs to the status bar's token slot only.
                                self.status_message.clear();
                                self.response_rx = None;
                                self.tool_round_count += 1;
                                if self.tool_round_count >= self.max_tool_rounds {
                                    self.messages.push(ChatMessage::app(
                                        format!("Reached max tool rounds ({}/{} rounds, {} tool calls). Stopping.", self.tool_round_count, self.max_tool_rounds, self.tool_call_count),
                                    ));
                                    self.set_auto_scroll();
                                    break;
                                }
                                self.send_tool_results_async();
                                break;
                            }
                            self.log_event("ASSISTANT", &text);
                            // Kimi-K3 sometimes sends finish_reason="stop" right after a
                            // transitional sentence ("Let me run the full suite:") instead
                            // of the tool call it announced. Retry the same conversation
                            // without adding a user message when the text looks unfinished.
                            let unfinished = self.chat_mode.uses_tools() && needs_continuation(&text);
                            let wants_more = unfinished
                                && self.auto_continue_count < self.max_auto_continues;
                            self.messages.push(ChatMessage::assistant(text));
                            self.streaming_thinking.clear();
                            self.streaming_text.clear();
                            if wants_more {
                                self.auto_continue_count += 1;
                                self.log_event(
                                    "AUTO_CONTINUE",
                                    &format!(
                                        "silent attempt {}/{}",
                                        self.auto_continue_count, self.max_auto_continues
                                    ),
                                );
                                self.messages.push(ChatMessage::app(format!(
                                    "Model stopped mid-thought — retrying without a new message ({}/{})...",
                                    self.auto_continue_count, self.max_auto_continues
                                )));
                                self.set_auto_scroll();
                                self.send_to_ollama_async_with(Some(String::new()));
                                break;
                            }
                            if unfinished {
                                self.messages.push(ChatMessage::app(format!(
                                    "Auto-continue limit ({}) reached — send a new message to keep going.",
                                    self.max_auto_continues
                                )));
                            }
                        } else if self.maybe_auto_continue("Empty response from model") {
                            break;
                        } else {
                            self.messages.push(ChatMessage::app(
                                "Error: Empty response from model".to_string(),
                            ));
                        }
                        // Turn finished: persist the committed messages.
                        self.autosave_session();
                        self.is_loading = false;
                        // Token info belongs to the status bar's token slot only.
                        self.status_message.clear();
                        self.response_rx = None;
                        self.set_auto_scroll();
                        break;
                    }
                    Ok(StreamChunk::Error(msg)) => {
                        changed = true;
                        self.retrying = false;
                        let had_content =
                            !self.streaming_thinking.is_empty() || !self.streaming_text.is_empty();
                        if !self.streaming_thinking.is_empty() {
                            self.messages
                                .push(ChatMessage::thinking(self.streaming_thinking.clone()));
                            self.streaming_thinking.clear();
                        }
                        if !self.streaming_text.is_empty() {
                            self.messages
                                .push(ChatMessage::assistant(self.streaming_text.clone()));
                            self.streaming_text.clear();
                        }
                        if had_content {
                            self.messages.push(ChatMessage::app(
                                "⚠ Stream ended unexpectedly (partial response shown)".to_string(),
                            ));
                        } else {
                            // Hard HTTP errors (e.g. 400 payload too large) won't
                            // succeed on retry — don't burn the auto-continue
                            // budget on them; just surface the error.
                            let is_http_error = msg.starts_with("HTTP ");
                            if !is_http_error && self.maybe_auto_continue("Stream ended unexpectedly") {
                                self.autosave_session();
                                break;
                            } else if !is_http_error {
                                self.messages.push(ChatMessage::app(msg.clone()));
                            }
                            // For HTTP errors the message was already logged as
                            // HTTP_ERROR; show it verbatim so the user sees why.
                            if is_http_error {
                                self.messages.push(ChatMessage::app(msg));
                            }
                        }
                        self.autosave_session();
                        self.is_loading = false;
                        self.status_message.clear();
                        self.response_rx = None;
                        self.set_auto_scroll();
                        break;
                    }
                    Ok(StreamChunk::RetryPaused(msg)) => {
                        changed = true;
                        self.retrying = false;
                        let had_content =
                            !self.streaming_thinking.is_empty() || !self.streaming_text.is_empty();
                        if !self.streaming_thinking.is_empty() {
                            self.messages
                                .push(ChatMessage::thinking(self.streaming_thinking.clone()));
                            self.streaming_thinking.clear();
                        }
                        if !self.streaming_text.is_empty() {
                            self.messages
                                .push(ChatMessage::assistant(self.streaming_text.clone()));
                            self.streaming_text.clear();
                        }
                        if had_content {
                            self.messages.push(ChatMessage::app(
                                "⚠ Stream ended unexpectedly (partial response shown)".to_string(),
                            ));
                        }
                        self.is_loading = false;
                        self.status_message.clear();
                        self.response_rx = None;
                        self.show_retry_paused = true;
                        self.retry_paused_message = msg;
                        self.set_auto_scroll();
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        changed = true;
                        if !self.streaming_thinking.is_empty() {
                            self.messages
                                .push(ChatMessage::thinking(self.streaming_thinking.clone()));
                            self.streaming_thinking.clear();
                        }
                        if !self.streaming_text.is_empty() {
                            self.messages
                                .push(ChatMessage::assistant(self.streaming_text.clone()));
                            self.streaming_text.clear();
                        } else {
                            self.messages.push(ChatMessage::app(
                                "Error: Connection to background task lost.".to_string(),
                            ));
                        }
                        self.autosave_session();
                        self.is_loading = false;
                        self.status_message.clear();
                        self.response_rx = None;
                        break;
                    }
                }
            }
        }
        changed
    }

    fn send_tool_results_async(&mut self) {
        self.is_loading = true;
        self.reroll_spinner();
        self.streaming_text.clear();
        self.streaming_thinking.clear();
        self.last_stats = TokenStats::default();
        self.last_response_estimate = 0;
        // Tool rounds also stream: the status bar throbber signals it.

        let model = self.model_name.clone();
        let is_cloud = self.cloud_models.iter().any(|m| m.name == model);

        let mut api_messages: Vec<serde_json::Value> = Vec::new();

        let sys_content = self.build_system_content();

        if !sys_content.is_empty() {
            api_messages.push(serde_json::json!({
                "role": "system",
                "content": sys_content,
            }));
        }

        for m in &self.messages {
            match m {
                ChatMessage::User { text: t, .. } => {
                    api_messages.push(serde_json::json!({"role": "user", "content": t}));
                }
                ChatMessage::Assistant { text: t, .. } => {
                    // Ollama reasoning models want prior thinking replayed as
                    // assistant `thinking` so multi-turn context stays coherent;
                    // cloud APIs don't accept that field and get plain content.
                    let mut msg = serde_json::json!({"role": "assistant", "content": t});
                    if !is_cloud {
                        if let Some(th) = assistant_thinking_of(&self.messages, m) {
                            msg["thinking"] = serde_json::json!(th);
                        }
                    }
                    api_messages.push(msg);
                }
                ChatMessage::System { .. } => {}
                ChatMessage::App { .. } => {}
                ChatMessage::Thinking { .. } => {
                    // Cloud: NVIDIA's API rejects thinking content in
                    // follow-up requests after tool results, and other cloud
                    // APIs have no slot for it — drop it here. Ollama:
                    // thinking is attached to the assistant message itself
                    // (see Assistant arm above), so nothing to push here.
                }
                ChatMessage::FileContent { name, content, .. } => {
                    api_messages.push(serde_json::json!({
                        "role": "user",
                        "content": format!("Here is the content of `{}`:\n\n{}", name, content)
                    }));
                }
                ChatMessage::ToolCall {
                    name,
                    arguments,
                    tool_call_id,
                    ..
                } => {
                    let args_value: serde_json::Value = if is_cloud {
                        serde_json::json!(arguments)
                    } else {
                        serde_json::from_str(arguments).unwrap_or(serde_json::json!({}))
                    };
                    let mut tc = serde_json::json!({
                        "function": {
                            "name": name,
                            "arguments": args_value
                        }
                    });
                    if is_cloud {
                        if let Some(id) = tool_call_id {
                            tc["id"] = serde_json::json!(id);
                        }
                        tc["type"] = serde_json::json!("function");
                    }
                    let mut assistant_msg = serde_json::json!({
                        "role": "assistant",
                        "tool_calls": [tc],
                    });
                    if !is_cloud {
                        assistant_msg["content"] = serde_json::json!("");
                    }
                    api_messages.push(assistant_msg);
                }
                ChatMessage::ToolResult {
                    name,
                    content,
                    tool_call_id,
                    ..
                } => {
                    // Last-resort cap: tools that can produce huge output
                    // (search_content, fetch_url) cap themselves at the
                    // source; this bounds everything else (e.g. bash).
                    let content = cap_tool_result(content);
                    let mut msg = serde_json::json!({
                        "role": "tool",
                        "content": content,
                    });
                    if is_cloud {
                        let id = tool_call_id.clone().unwrap_or_else(|| name.to_string());
                        msg["tool_call_id"] = serde_json::json!(id);
                    } else {
                        msg["name"] = serde_json::json!(name);
                    }
                    api_messages.push(msg);
                }
            }
        }

        self.last_prompt_estimate = estimate_request_tokens(&api_messages, self.chat_mode);

        let url = self.ollama_url.clone();
        let model = self.model_name.clone();
        let cloud_model = self.cloud_models.iter().find(|m| m.name == model).cloned();
        let is_logging = self.is_logging;
        let log_file = self.log_file.clone();
        let session_id = self.session_id.clone();
        let mut params = self.params.clone();
        // Use the auto-detected model context window unless the user set
        // an explicit num_ctx. Cloud models manage their own context.
        if cloud_model.is_none() && params.num_ctx.is_none() {
            params.num_ctx = self.ollama_ctx_length;
        }
        let proxy = if cloud_model.is_some() {
            self.proxy.clone()
        } else {
            None
        };
        let max_retries = self.max_retries;
        let mode = self.chat_mode;
        // `once <param>` policy: only the session's first request counts.
        let first_request = self.request_count == 0;
        self.request_count += 1;

        self.log_event(
            "PROMPT",
            &serde_json::to_string_pretty(&api_messages).unwrap_or_default(),
        );

        let cancel = Arc::new(AtomicBool::new(false));
        let rx = stream_chat_request(
            api_messages,
            mode,
            model,
            url,
            cloud_model,
            is_logging,
            log_file,
            session_id,
            params,
            proxy,
            max_retries,
            first_request,
            cancel.clone(),
        );
        self.response_rx = Some(rx);
        self.request_cancel = Some(cancel);
    }

    fn send_to_ollama_async(&mut self) {
        self.send_to_ollama_async_with(None);
    }

    fn send_to_ollama_async_with(&mut self, override_prompt: Option<String>) {
        let prompt = if let Some(ref p) = override_prompt {
            p.clone()
        } else {
            let p = self.textarea.lines().join("\n").trim().to_string();
            self.textarea = TextArea::default();
            p
        };

        // Reset continuation tracking on fresh user input (not auto-continuations)
        if !prompt.is_empty() && override_prompt.is_none() {
            self.continuation_count = 0;
            self.pending_continuation = false;
            self.auto_continue_count = 0;
        }

        if let Some(result) = self.handle_slash_command(&prompt) {
            if !result.is_empty() {
                self.messages.push(ChatMessage::app(result));
            }
            self.set_auto_scroll();
            return;
        }

        if !prompt.is_empty() {
            self.messages.push(ChatMessage::user(prompt));
            // Persist the turn boundary so a crash never loses the prompt.
            self.autosave_session();
        }
        self.tool_round_count = 0;
        self.tool_call_count = 0;
        self.is_loading = true;
        self.reroll_spinner();
        self.retrying = false;
        self.streaming_text.clear();
        self.streaming_thinking.clear();
        self.last_stats = TokenStats::default();
        self.last_response_estimate = 0;
        // No "Streaming response..." status message: the status bar's
        // throbber (🧘 → spinning) signals activity now.
        self.set_auto_scroll();

        let model = self.model_name.clone();
        let is_cloud = self.cloud_models.iter().any(|m| m.name == model);

        let mut api_messages: Vec<serde_json::Value> = Vec::new();

        let sys_content = self.build_system_content();

        if !sys_content.is_empty() {
            api_messages.push(serde_json::json!({
                "role": "system",
                "content": sys_content,
            }));
        }

        for m in &self.messages {
            match m {
                ChatMessage::User { text: t, .. } => {
                    api_messages.push(serde_json::json!({"role": "user", "content": t}));
                }
                ChatMessage::Assistant { text: t, .. } => {
                    // Ollama reasoning models want prior thinking replayed as
                    // assistant `thinking` so multi-turn context stays coherent;
                    // cloud APIs don't accept that field and get plain content.
                    let mut msg = serde_json::json!({"role": "assistant", "content": t});
                    if !is_cloud {
                        if let Some(th) = assistant_thinking_of(&self.messages, m) {
                            msg["thinking"] = serde_json::json!(th);
                        }
                    }
                    api_messages.push(msg);
                }
                ChatMessage::System { .. } => {}
                ChatMessage::App { .. } => {}
                ChatMessage::Thinking { text: t, .. } => {
                    if is_cloud {
                        // Cloud APIs have no slot for orphaned thinking; keep it
                        // as a system note so it isn't lost entirely.
                        api_messages.push(serde_json::json!({
                            "role": "system",
                            "content": format!("Your previous reasoning (interrupted): {}", t),
                        }));
                    }
                    // Ollama: thinking is attached to the assistant message
                    // itself (see Assistant arm above), so nothing to push here.
                }
                ChatMessage::FileContent { name, content, .. } => {
                    api_messages.push(serde_json::json!({
                        "role": "user",
                        "content": format!("Here is the content of `{}`:\n\n{}", name, content)
                    }));
                }
                ChatMessage::ToolCall {
                    name,
                    arguments,
                    tool_call_id,
                    ..
                } => {
                    let args_value: serde_json::Value = if is_cloud {
                        serde_json::json!(arguments)
                    } else {
                        serde_json::from_str(arguments).unwrap_or(serde_json::json!({}))
                    };
                    let mut tc = serde_json::json!({
                        "function": {
                            "name": name,
                            "arguments": args_value
                        }
                    });
                    if is_cloud {
                        if let Some(id) = tool_call_id {
                            tc["id"] = serde_json::json!(id);
                        }
                        tc["type"] = serde_json::json!("function");
                    }
                    api_messages.push(serde_json::json!({
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [tc],
                    }));
                }
                ChatMessage::ToolResult {
                    name,
                    content,
                    tool_call_id,
                    ..
                } => {
                    // Last-resort cap: tools that can produce huge output
                    // (search_content, fetch_url) cap themselves at the
                    // source; this bounds everything else (e.g. bash).
                    let content = cap_tool_result(content);
                    let mut msg = serde_json::json!({
                        "role": "tool",
                        "content": content,
                    });
                    if is_cloud {
                        let id = tool_call_id.clone().unwrap_or_else(|| name.to_string());
                        msg["tool_call_id"] = serde_json::json!(id);
                    } else {
                        msg["name"] = serde_json::json!(name);
                    }
                    api_messages.push(msg);
                }
            }
        }

        self.last_prompt_estimate = estimate_request_tokens(&api_messages, self.chat_mode);

        let url = self.ollama_url.clone();
        let model = self.model_name.clone();
        let mode = self.chat_mode;
        let cloud_model = self.cloud_models.iter().find(|m| m.name == model).cloned();
        let is_logging = self.is_logging;
        let log_file = self.log_file.clone();
        let session_id = self.session_id.clone();
        let mut params = self.params.clone();
        // Use the auto-detected model context window unless the user set
        // an explicit num_ctx. Cloud models manage their own context.
        if cloud_model.is_none() && params.num_ctx.is_none() {
            params.num_ctx = self.ollama_ctx_length;
        }
        let proxy = if cloud_model.is_some() {
            self.proxy.clone()
        } else {
            None
        };
        let max_retries = self.max_retries;
        // `once <param>` policy: the session's first request counts, and
        // so does each silent auto-restart. Mistral gateways need the
        // reasoning parameter again when resuming a stalled conversation,
        // but ordinary user follow-ups and tool rounds still omit it.
        let silent_restart = override_prompt.as_deref() == Some("");
        let first_request = self.request_count == 0 || silent_restart;
        self.request_count += 1;

        self.log_event(
            "PROMPT",
            &serde_json::to_string_pretty(&api_messages).unwrap_or_default(),
        );

        let cancel = Arc::new(AtomicBool::new(false));
        let rx = stream_chat_request(
            api_messages,
            mode,
            model,
            url,
            cloud_model,
            is_logging,
            log_file,
            session_id,
            params,
            proxy,
            max_retries,
            first_request,
            cancel.clone(),
        );
        self.response_rx = Some(rx);
        self.request_cancel = Some(cancel);
    }

    pub fn export_output(&mut self) {
        let is_md = self.export_format == ExportFormat::Markdown;
        let mut content = String::new();
        for msg in &self.messages {
            // Timestamp prefix "DD-MM-YYYY, HH:MM:SS — " (empty on
            // legacy messages loaded from pre-timestamp session files).
            let ts = msg.ts();
            let ts_prefix = if ts.is_empty() {
                String::new()
            } else {
                format!("{} — ", ts)
            };
            match msg {
                ChatMessage::User { text: t, .. } => {
                    if is_md {
                        content.push_str(&format!("**[{}] User:** {}\n\n", ts_prefix.trim_end(), t));
                    } else {
                        content.push_str(&format!("[{}] User: {}\n\n", ts_prefix.trim_end(), t));
                    }
                }
                ChatMessage::Assistant { text: t, .. } => {
                    if is_md {
                        content.push_str(&format!(
                            "**[{}] Assistant:** {}\n\n",
                            ts_prefix.trim_end(),
                            t
                        ));
                    } else {
                        content.push_str(&format!("[{}] Assistant: {}\n\n", ts_prefix.trim_end(), t));
                    }
                }
                ChatMessage::System { text: t, .. } => {
                    if is_md {
                        content.push_str(&format!("_[{}] {}_\n\n", ts_prefix.trim_end(), t));
                    } else {
                        content.push_str(&format!("[{}] System: {}\n\n", ts_prefix.trim_end(), t));
                    }
                }
                ChatMessage::App { text: t, .. } => {
                    content.push_str(&format!("[{}] {}\n\n", ts_prefix.trim_end(), t));
                }
                ChatMessage::Thinking { text: t, .. } => {
                    if is_md {
                        content.push_str(&format!(
                            "_[{}] Thinking:_ {}\n\n",
                            ts_prefix.trim_end(),
                            t
                        ));
                    } else {
                        content.push_str(&format!("[{}] Thinking: {}\n\n", ts_prefix.trim_end(), t));
                    }
                }
                ChatMessage::FileContent {
                    name,
                    content: file_content,
                    ..
                } => {
                    if is_md {
                        content.push_str(&format!(
                            "**[{}] File:** `{}`\n\n{}\n\n",
                            ts_prefix.trim_end(),
                            name,
                            file_content
                        ));
                    } else {
                        content.push_str(&format!(
                            "[{}] File: {}\n{}\n\n",
                            ts_prefix.trim_end(),
                            name,
                            file_content
                        ));
                    }
                }
                ChatMessage::ToolCall {
                    name, arguments, ..
                } => {
                    if is_md {
                        content.push_str(&format!(
                            "**[{}] Tool Call:** `{}`\n```\n{}\n```\n\n",
                            ts_prefix.trim_end(),
                            name,
                            arguments
                        ));
                    } else {
                        content.push_str(&format!(
                            "[{}] Tool Call: {}\n{}\n\n",
                            ts_prefix.trim_end(),
                            name,
                            arguments
                        ));
                    }
                }
                ChatMessage::ToolResult {
                    name,
                    content: result,
                    ..
                } => {
                    if is_md {
                        content.push_str(&format!(
                            "**[{}] Tool Result:** `{}`\n```\n{}\n```\n\n",
                            ts_prefix.trim_end(),
                            name,
                            result
                        ));
                    } else {
                        content.push_str(&format!(
                            "[{}] Tool Result: {}\n{}\n\n",
                            ts_prefix.trim_end(),
                            name,
                            result
                        ));
                    }
                }
            }
        }
        if !self.streaming_text.is_empty() {
            if is_md {
                content.push_str(&format!(
                    "**Assistant:** {} _(streaming in progress)_\n\n",
                    self.streaming_text
                ));
            } else {
                content.push_str(&format!(
                    "Assistant: {} (streaming in progress)\n\n",
                    self.streaming_text
                ));
            }
        }
        match std::fs::write(&self.save_path, &content) {
            Ok(()) => self.status_message = format!("Exported to {}", self.save_path),
            Err(e) => self.status_message = format!("Export failed: {}", e),
        }
    }

    fn open_export_dialog(&mut self) {
        self.show_save_dialog = true;
        self.save_dialog_path = self.save_path.clone();
        self.save_dialog_cursor = self.save_dialog_path.chars().count();
        self.save_dialog_focus = SaveDialogFocus::Path;
        self.save_dialog_mode = SaveDialogMode::ExportChat;
    }

    fn open_save_dialog(&mut self) {
        let default_path = self.session_dir
            .join(format!("{}.session.rustama", self.session_name))
            .to_string_lossy()
            .to_string();
        self.show_save_dialog = true;
        self.save_dialog_path = default_path;
        self.save_dialog_cursor = self.save_dialog_path.chars().count();
        self.save_dialog_focus = SaveDialogFocus::Path;
        self.save_dialog_mode = SaveDialogMode::SaveSession;
    }

    fn execute_export(&mut self) {
        let path = self.save_dialog_path.trim().to_string();
        if path.is_empty() {
            self.status_message = "Export path is empty".to_string();
            return;
        }
        match self.save_dialog_mode {
            SaveDialogMode::ExportChat => {
                self.save_path = path;
                self.export_output();
            }
            SaveDialogMode::SaveSession => {
                let data = serde_json::json!({
                    "session_id": self.session_id,
                    "model": self.model_name,
                    "messages": self.messages,
                });
                match serde_json::to_string_pretty(&data) {
                    Ok(json) => match std::fs::write(&path, &json) {
                        Ok(()) => self.status_message = format!("Session saved to {}", path),
                        Err(e) => self.status_message = format!("Save failed: {}", e),
                    },
                    Err(e) => self.status_message = format!("Save failed: {}", e),
                }
            }
        }
        self.show_save_dialog = false;
    }

    /// Saves the global config (proxy, urls, retries, ...) and the current
    /// model's generation parameters to their per-model config section
    /// (`models_cloud.conf` for cloud models, `models_ollama.conf` otherwise).
    pub fn save_config(&self) -> Result<(), String> {
        let cfg = Config {
            ollama_url: self.ollama_url.clone(),
            model: self.model_name.clone(),
            save_path: self.save_path.clone(),
            agentic: self.chat_mode.uses_tools(),
            mode: self.chat_mode.config_key().to_string(),
            logging: self.is_logging,
            logfile: self.log_file.clone(),
            system_prompt_coder: self.system_prompt.clone(),
            system_prompt_assistant: self.system_prompt_assistant.clone(),
            system_prompt_coder_file: self.system_prompt_coder_file.clone(),
            system_prompt_assistant_file: self.system_prompt_assistant_file.clone(),
            proxy: self.proxy.clone(),
            max_tool_rounds: self.max_tool_rounds,
            max_auto_continues: self.max_auto_continues,
            max_retries: self.max_retries,
            terminal_width_pct: self.terminal_state.width_pct,
            justify: self.justify,
            hintbar: self.hintbar,
            lsp: self.lsp_enabled,
            lsp_server: self.lsp_server.clone(),
            lsp_workspace: self.lsp_workspace.clone(),
            lsp_auto_diagnostics: self.lsp_auto_diagnostics,
            ..Config::default()
        };
        cfg.save()?;
        let is_cloud = self.cloud_models.iter().any(|m| m.name == self.model_name);
        save_model_params(&self.model_name, &self.params, is_cloud)
    }

    pub fn save_session(&self) -> Result<(), String> {
        let sessions_dir = &self.session_dir;
        std::fs::create_dir_all(sessions_dir).map_err(|e| e.to_string())?;
        let path = sessions_dir.join(format!("{}.session.rustama", self.session_name));
        let data = serde_json::json!({
            "session_id": self.session_id,
            "model": self.model_name,
            "messages": self.messages,
        });
        let json = serde_json::to_string_pretty(&data).map_err(|e| e.to_string())?;
        std::fs::write(&path, &json).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Silently persists the current session under its session name
    /// (autogenerated from the session id unless the user renamed it).
    /// Sessions without a single user message are skipped so merely
    /// starting the app never litters the sessions directory.
    /// Failures are only logged — autosave must stay unobtrusive.
    pub fn autosave_session(&mut self) {
        // Debounce: at most one session write per second. Prevents
        // hammering disk during retry loops (e.g. repeated 400 errors
        // that each autosave before returning).
        let now = std::time::Instant::now();
        if let Some(last) = self.last_autosave {
            if now.duration_since(last) < std::time::Duration::from_secs(1) {
                return;
            }
        }
        self.last_autosave = Some(now);

        if !self.messages.iter().any(|m| matches!(m, ChatMessage::User { .. })) {
            return;
        }
        match self.save_session() {
            Ok(()) => self.log_event("AUTOSAVE", &format!("session {}", self.session_name)),
            Err(e) => self.log_event("AUTOSAVE_FAIL", &e),
        }
    }

    /// Starts a fresh conversation: autosaves the current session first,
    /// then clears the chat state and mints a new autogenerated session
    /// id/name (the new session is autosaved on its first turn).
    pub fn new_session(&mut self) {
        self.autosave_session();
        let previous = self.session_name.clone();
        self.session_id = generate_session_id();
        self.session_name = self.session_id.clone();
        self.messages = vec![ChatMessage::app(format!(
            "New session started. Previous session saved as {}.",
            previous
        ))];
        self.streaming_text.clear();
        self.streaming_thinking.clear();
        self.token_stats = TokenStats::default();
        self.last_stats = TokenStats::default();
        self.last_prompt_estimate = 0;
        self.last_response_estimate = 0;
        self.session_usage = TokenStats::default();
        self.tool_round_count = 0;
        self.tool_call_count = 0;
        self.request_count = 0;
        self.pending_tool_calls.clear();
        self.tool_call_log.clear();
        self.scroll_offset = 0;
        self.set_auto_scroll();
        self.status_message = "New session started".to_string();
        self.log_event("SESSION", "New session started");
    }

    pub fn load_session(&mut self, sess_id: &str) -> Result<(), String> {
        self.autosave_session();
        let sessions_dir = &self.session_dir;
        let path = sessions_dir.join(format!("{}.session.rustama", sess_id));
        let json =
            std::fs::read_to_string(&path).map_err(|e| format!("Session not found: {}", e))?;
        let data: serde_json::Value = serde_json::from_str(&json).map_err(|e| e.to_string())?;
        let mut msgs: Vec<ChatMessage> = parse_messages(&data["messages"])
            .map_err(|e| format!("Invalid session data: {}", e))?;
        patch_tool_call_ids(&mut msgs);
        self.messages = msgs;
        self.streaming_text.clear();
        // A loaded session with history is not a fresh conversation: its
        // next request must not count as the "first" for `once <param>`.
        self.request_count = if self.messages.is_empty() { 0 } else { 1 };
        self.session_name = sess_id.to_string();
        if let Some(model) = data["model"].as_str() {
            self.model_name = model.to_string();
            self.apply_model_params();
        }
        // Rotate the log file for this session so concurrent instances
        // and re-opened sessions don't clobber each other's logs. The log
        // file name matches the session file name: rustama-<session_id>.log
        let log_path = self
            .log_directory
            .join(format!("rustama-{}.log", sess_id));
        rotate_log_file(log_path.to_string_lossy().as_ref());
        self.session_id = sess_id.to_string();
        self.log_file = log_path.to_string_lossy().to_string();
        self.lsp.set_session_id(sess_id);
        self.status_message = format!("Loaded session {}", sess_id);
        Ok(())
    }

    fn open_load_session_dialog(&mut self) {
        self.file_dialog_mode = FileDialogMode::LoadSession;
        self.file_dialog_path = self.session_dir.clone();
        self.file_dialog_entries.clear();
        self.file_dialog_selection = 0;
        self.file_dialog_scroll = 0;
        self.file_dialog_focus = FileDialogFocus::List;
        self.refresh_file_list();
        self.show_file_dialog = true;
    }

    fn execute_load_session(&mut self) {
        let path = self.load_dialog_path.trim().to_string();
        if path.is_empty() {
            self.status_message = "Session path is empty".to_string();
            return;
        }
        self.autosave_session();
        let json = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                self.status_message = format!("Failed to read session: {}", e);
                return;
            }
        };
        let data: serde_json::Value = match serde_json::from_str(&json) {
            Ok(v) => v,
            Err(e) => {
                self.status_message = format!("Invalid session file: {}", e);
                return;
            }
        };
        let mut msgs: Vec<ChatMessage> = match parse_messages(&data["messages"]) {
            Ok(m) => m,
            Err(e) => {
                self.status_message = format!("Invalid session data: {}", e);
                return;
            }
        };
        patch_tool_call_ids(&mut msgs);
        self.messages = msgs;
        self.streaming_text.clear();
        // Same as load_session: history means the next request is not first.
        self.request_count = if self.messages.is_empty() { 0 } else { 1 };
        if let Some(model) = data["model"].as_str() {
            self.model_name = model.to_string();
            self.apply_model_params();
        }
        if let Some(sid) = data["session_id"].as_str() {
            self.status_message = format!("Loaded session {}", sid);
        } else {
            self.status_message = "Session loaded".to_string();
        }
        self.show_load_dialog = false;
    }

    fn handle_load_dialog_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.show_load_dialog = false;
            }
            KeyCode::Enter => self.execute_load_session(),
            KeyCode::Left => {
                self.load_dialog_cursor = self.load_dialog_cursor.saturating_sub(1);
            }
            KeyCode::Right => {
                if self.load_dialog_cursor < self.load_dialog_path.chars().count() {
                    self.load_dialog_cursor += 1;
                }
            }
            KeyCode::Home => self.load_dialog_cursor = 0,
            KeyCode::End => self.load_dialog_cursor = self.load_dialog_path.chars().count(),
            KeyCode::Char(c) => {
                let mut chars: Vec<char> = self.load_dialog_path.chars().collect();
                let idx = self.load_dialog_cursor.min(chars.len());
                chars.insert(idx, c);
                self.load_dialog_path = chars.into_iter().collect();
                self.load_dialog_cursor += 1;
            }
            KeyCode::Backspace => {
                if self.load_dialog_cursor > 0 {
                    let mut chars: Vec<char> = self.load_dialog_path.chars().collect();
                    let idx = self
                        .load_dialog_cursor
                        .saturating_sub(1)
                        .min(chars.len().saturating_sub(1));
                    if idx < chars.len() {
                        chars.remove(idx);
                        self.load_dialog_path = chars.into_iter().collect();
                        self.load_dialog_cursor -= 1;
                    }
                }
            }
            KeyCode::Delete => {
                let mut chars: Vec<char> = self.load_dialog_path.chars().collect();
                if self.load_dialog_cursor < chars.len() {
                    chars.remove(self.load_dialog_cursor);
                    self.load_dialog_path = chars.into_iter().collect();
                }
            }
            _ => {}
        }
    }

    fn handle_save_dialog_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.show_format_dropdown = false;
                self.show_save_dialog = false;
            }
            KeyCode::Tab => {
                self.show_format_dropdown = false;
                self.save_dialog_focus = match self.save_dialog_focus {
                    SaveDialogFocus::Path => SaveDialogFocus::Format,
                    SaveDialogFocus::Format => SaveDialogFocus::Save,
                    SaveDialogFocus::Save => SaveDialogFocus::Cancel,
                    SaveDialogFocus::Cancel => SaveDialogFocus::Path,
                };
            }
            KeyCode::Left => {
                if self.save_dialog_focus == SaveDialogFocus::Path {
                    self.save_dialog_cursor = self.save_dialog_cursor.saturating_sub(1);
                } else if self.save_dialog_focus == SaveDialogFocus::Format {
                    if self.show_format_dropdown {
                        let idx = self.export_format as isize - 1;
                        if idx >= 0 {
                            self.export_format = match idx {
                                0 => ExportFormat::Markdown,
                                _ => ExportFormat::PlainText,
                            };
                        }
                    }
                } else if self.save_dialog_focus == SaveDialogFocus::Cancel {
                    self.save_dialog_focus = SaveDialogFocus::Save;
                }
            }
            KeyCode::Right => {
                if self.save_dialog_focus == SaveDialogFocus::Path {
                    if self.save_dialog_cursor < self.save_dialog_path.chars().count() {
                        self.save_dialog_cursor += 1;
                    }
                } else if self.save_dialog_focus == SaveDialogFocus::Format {
                    if self.show_format_dropdown {
                        let idx = self.export_format as isize + 1;
                        if idx < 2 {
                            self.export_format = match idx {
                                0 => ExportFormat::Markdown,
                                _ => ExportFormat::PlainText,
                            };
                        }
                    }
                } else if self.save_dialog_focus == SaveDialogFocus::Save {
                    self.save_dialog_focus = SaveDialogFocus::Cancel;
                }
            }
            KeyCode::Up => {
                if self.save_dialog_focus == SaveDialogFocus::Format && self.show_format_dropdown {
                    self.export_format = ExportFormat::Markdown;
                }
            }
            KeyCode::Down => {
                if self.save_dialog_focus == SaveDialogFocus::Format && self.show_format_dropdown {
                    self.export_format = ExportFormat::PlainText;
                }
            }
            KeyCode::Home => {
                if self.save_dialog_focus == SaveDialogFocus::Path {
                    self.save_dialog_cursor = 0;
                }
            }
            KeyCode::End => {
                if self.save_dialog_focus == SaveDialogFocus::Path {
                    self.save_dialog_cursor = self.save_dialog_path.chars().count();
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => match self.save_dialog_focus {
                SaveDialogFocus::Format => {
                    self.show_format_dropdown = !self.show_format_dropdown;
                }
                SaveDialogFocus::Path => self.save_dialog_focus = SaveDialogFocus::Format,
                SaveDialogFocus::Save => self.execute_export(),
                SaveDialogFocus::Cancel => {
                    self.show_format_dropdown = false;
                    self.show_save_dialog = false;
                }
            },
            KeyCode::Char(c) if self.save_dialog_focus == SaveDialogFocus::Path => {
                let byte_idx = self
                    .save_dialog_path
                    .char_indices()
                    .nth(self.save_dialog_cursor)
                    .map_or(self.save_dialog_path.len(), |(i, _)| i);
                self.save_dialog_path.insert(byte_idx, c);
                self.save_dialog_cursor += 1;
            }
            KeyCode::Backspace if self.save_dialog_focus == SaveDialogFocus::Path => {
                if self.save_dialog_cursor > 0 {
                    self.save_dialog_cursor -= 1;
                    let byte_idx = self
                        .save_dialog_path
                        .char_indices()
                        .nth(self.save_dialog_cursor)
                        .map_or(self.save_dialog_path.len(), |(i, _)| i);
                    self.save_dialog_path.remove(byte_idx);
                }
            }
            KeyCode::Delete if self.save_dialog_focus == SaveDialogFocus::Path => {
                if let Some((byte_idx, _)) = self
                    .save_dialog_path
                    .char_indices()
                    .nth(self.save_dialog_cursor)
                {
                    self.save_dialog_path.remove(byte_idx);
                }
            }
            _ => {}
        }
    }

    /// The save/export dialog as the click hit-test sees it. Kept as its
    /// own builder so tests can hit-test the exact same geometry the
    /// click handler uses.
    fn save_dialog_clickable(&self) -> FileActionDialog {
        match self.save_dialog_mode {
            SaveDialogMode::SaveSession => {
                let mut d = FileActionDialog::new("Save Session");
                d.add_text_input(
                    "Session file:",
                    &self.save_dialog_path,
                    self.save_dialog_cursor,
                    self.save_dialog_focus == SaveDialogFocus::Path,
                );
                d.add_button("Cancel", self.save_dialog_focus == SaveDialogFocus::Cancel);
                d.add_button("Save", self.save_dialog_focus == SaveDialogFocus::Save);
                d
            }
            SaveDialogMode::ExportChat => {
                let mut d = FileActionDialog::new("Export As");
                d.add_text_input(
                    "File path:",
                    &self.save_dialog_path,
                    self.save_dialog_cursor,
                    self.save_dialog_focus == SaveDialogFocus::Path,
                );
                let fmt_state = DialogDropdownState {
                    focused: self.save_dialog_focus == SaveDialogFocus::Format,
                    expanded: self.show_format_dropdown,
                    selected: if self.export_format == ExportFormat::Markdown {
                        0
                    } else {
                        1
                    },
                };
                d.add_dropdown(
                    "Format",
                    vec!["Markdown".to_string(), "Plain Text".to_string()],
                    fmt_state,
                );
                d.add_button("Cancel", self.save_dialog_focus == SaveDialogFocus::Cancel);
                d.add_button("Export", self.save_dialog_focus == SaveDialogFocus::Save);
                d
            }
        }
    }

    fn handle_save_dialog_click(
        &mut self,
        col: u16,
        row: u16,
        width: u16,
        height: u16,
        phase: ClickPhase,
    ) {
        let area = Rect {
            x: 0,
            y: 0,
            width,
            height,
        };

        let dlg = self.save_dialog_clickable();

        match dlg.hit_test(col, row, area) {
            DialogHit::Outside => {
                if phase == ClickPhase::Press {
                    self.show_format_dropdown = false;
                }
            }
            DialogHit::TextInput => {
                if phase == ClickPhase::Press {
                    self.save_dialog_focus = SaveDialogFocus::Path;
                }
            }
            DialogHit::DropdownItem(_idx, item_idx) => {
                if phase == ClickPhase::Press {
                    self.save_dialog_focus = SaveDialogFocus::Format;
                    if let Some(i) = item_idx {
                        self.export_format = match i {
                            0 => ExportFormat::Markdown,
                            _ => ExportFormat::PlainText,
                        };
                        self.show_format_dropdown = false;
                    } else {
                        self.show_format_dropdown = !self.show_format_dropdown;
                    }
                }
            }
            DialogHit::Button(bi) => {
                let pressed_id = PressedButton::SaveDialogButton(bi);
                if phase == ClickPhase::Press {
                    // Press: focus + pressed highlight; the action waits
                    // for mouse-up on the same button.
                    self.save_dialog_focus = if bi == 1 {
                        SaveDialogFocus::Save
                    } else {
                        SaveDialogFocus::Cancel
                    };
                    self.pressed_button = Some(pressed_id);
                } else if self.pressed_button == Some(pressed_id) {
                    let action_idx = 1;
                    if bi == action_idx {
                        self.execute_export();
                    } else {
                        self.show_format_dropdown = false;
                        self.show_save_dialog = false;
                    }
                }
            }
            DialogHit::FileListItem(_) | DialogHit::None => {}
        }
    }

    /// Rows reserved at the bottom of the screen below the input box:
    /// one for the keybar (always shown) plus one for the hint bar when
    /// it is enabled (`hintbar` config key). Mirrors the layout in
    /// `ui()` (main.rs) — keep the two in sync.
    pub fn bottom_rows(&self) -> u16 {
        if self.hintbar { 2 } else { 1 }
    }

    pub fn handle_click(&mut self, col: u16, row: u16, width: u16, height: u16) {
        // This is the PRESS half of a mouse click. Buttons only light up
        // here (pressed look + focus); their actions run in
        // `handle_mouse_up` — and only when the mouse is still over the
        // same button. Everything else (selection, list rows, closing a
        // dialog by clicking outside) still happens on press.
        if self.show_retry_paused {
            self.handle_retry_paused_click(col, row, width, height, ClickPhase::Press);
            return;
        }
        if self.show_save_dialog {
            self.handle_save_dialog_click(col, row, width, height, ClickPhase::Press);
            return;
        }
        if self.show_settings_dialog {
            self.handle_settings_dialog_click(col, row, width, height, ClickPhase::Press);
            return;
        }
        if self.show_lsp_dialog {
            self.handle_lsp_dialog_click(col, row, width, height, ClickPhase::Press);
            return;
        }
        if self.show_theme_dialog {
            self.handle_theme_dialog_click(col, row, width, height, ClickPhase::Press);
            return;
        }
        if self.show_file_dialog {
            self.handle_file_dialog_click(col, row, width, height, ClickPhase::Press);
            return;
        }
        if self.show_model_dialog {
            self.handle_model_dialog_click(col, row, width, height, ClickPhase::Press);
            return;
        }
        if self.show_workflow_dialog {
            self.handle_workflow_dialog_click(col, row, width, height, ClickPhase::Press);
            return;
        }
        if self.show_quit_confirm {
            self.handle_quit_confirm_click(col, row, width, height, ClickPhase::Press);
            return;
        }
        if self.show_delete_confirm {
            self.handle_delete_confirm_click(col, row, width, height, ClickPhase::Press);
            return;
        }
        if self.show_about {
            self.handle_about_dialog_click(col, row, width, height, ClickPhase::Press);
            return;
        }

        // Keybar (F-key strip) — the bottom row. Clicking a field runs
        // the same action as pressing that F-key.
        if row + 1 == height {
            self.handle_keybar_click(col, width, ClickPhase::Press);
            return;
        }

        if row == 0 || self.main_menu.is_open() {
            let action = self.main_menu.handle_click(col, row);
            match action {
                MenuAction::None => {
                    if row == 0 || !self.main_menu.is_open() {
                        // Menu opened or closed, update input mode
                        if self.main_menu.is_open() {
                            self.input_mode = InputMode::Menu;
                        } else {
                            self.input_mode = InputMode::Normal;
                        }
                    }
                }
                _ => {
                    self.handle_menu_action(action);
                }
            }
            return;
        }

        let scrollbar_col = self.output_width.saturating_sub(1);
        let input_start = height.saturating_sub(6 + self.bottom_rows());
        let input_bottom = height.saturating_sub(2 + self.bottom_rows());

        // Clicks in the terminal panel grab terminal keyboard focus.
        let terminal_visible = self.terminal_state.visible && self.terminal_state.is_running();
        if terminal_visible {
            let term_start_col = width
                .saturating_mul(100 - self.terminal_state.width_pct)
                / 100;
            if col >= term_start_col && row > 0 {
                self.focus = Focus::Terminal;
                self.status_message =
                    "Terminal focused — keystrokes go to the shell. F8/^G: close terminal"
                        .to_string();
                return;
            }
        }

        if row >= input_start && row <= input_bottom {
            if row == input_bottom && !self.textarea.lines().join("").trim().is_empty() {
                if self.editing_message {
                    // ✎ editor open: the send button commits the edit.
                    self.pressed_button = Some(PressedButton::Send);
                } else if self.is_loading {
                    self.status_message =
                        "⚠ Request in progress — wait for it to finish before sending"
                            .to_string();
                } else {
                    // Press on [ send ► ]: highlight only. The message is
                    // sent on mouse-up if the mouse is still on the button.
                    self.pressed_button = Some(PressedButton::Send);
                }
                return;
            }
            self.input_mode = InputMode::Input;
            self.focus = Focus::Input;
        } else if row > 0 && row < input_start {
            if self.edit_mode {
                self.handle_edit_mode_click(col, row);
                return;
            }
            if col == scrollbar_col {
                self.scrollbar_dragging = true;
                self.scrollbar_click_to(row, input_start);
            } else {
                self.focus = Focus::Output;
                self.input_mode = InputMode::Normal;
                self.auto_scroll = false;
                if let Some(idx) = self.output_line_at_row(row) {
                    self.selection_start = Some(idx);
                    self.selection_end = Some(idx);
                    self.selecting = true;
                }
            }
        }
    }

    /// Mouse hit-test for the keybar: maps a column to one of the ten
    /// F-key fields (same label/width computation as `render_keybar`)
    /// and dispatches the same action as the keyboard key. Buttons here
    /// follow press/release semantics too: the press only marks the
    /// field, the action runs on release — and only if the mouse is
    /// still over the same field. Dispatched directly (not via
    /// `handle_global_key`) so it works even when the terminal panel
    /// holds keyboard focus.
    pub fn handle_keybar_click(&mut self, col: u16, width: u16, phase: ClickPhase) {
        let labels = crate::keybar_labels_for(self);
        let widths = crate::keybar_field_widths(&labels, width);
        let mut x: u16 = 0;
        for (i, w) in widths.iter().enumerate() {
            if col < x.saturating_add(*w) {
                let key = i as u8 + 1;
                let pressed_id = PressedButton::Keybar(key);
                if phase == ClickPhase::Press {
                    self.pressed_button = Some(pressed_id);
                } else if self.pressed_button == Some(pressed_id) {
                    self.function_key_action(key);
                }
                return;
            }
            x = x.saturating_add(*w);
        }
    }

    /// F5 "Continue": resend the existing conversation without adding a
    /// user message. Unlike automatic continuation this is always available
    /// when idle: it is an explicit user action, so it neither consumes nor
    /// is limited by the automatic-continuation budget.
    pub fn continue_request(&mut self) {
        if self.is_loading || self.response_rx.is_some() {
            self.status_message = "⚠ Request in progress…".to_string();
            return;
        }
        if !self
            .messages
            .iter()
            .any(|message| matches!(message, ChatMessage::User { .. }))
        {
            self.status_message = "Nothing to continue — send a message first".to_string();
            return;
        }
        self.messages
            .push(ChatMessage::app("▶ Continuing (F5)".to_string()));
        self.log_event("CONTINUE", "manual continuation requested (F5)");
        // An empty override resends the current history verbatim, without
        // adding a user message or nudging the model with "continue".
        self.send_to_ollama_async_with(Some(String::new()));
        self.autosave_session();
    }

    /// Action behind keybar key `n` (1..=10). Shared by the F-key
    /// handler and keybar mouse clicks.
    fn function_key_action(&mut self, n: u8) {
        match n {
            4 => {
                // Edit mode — ✎/✖ markers beside every context message.
                self.toggle_edit_mode();
            }
            5 => {
                // "Continue" — resend the current context after a stalled answer.
                self.continue_request();
            }
            6 => {
                // Workflow changer — opens the workflow dialog.
                self.open_workflow_dialog();
            }
            7 => {
                // "Stop" — interrupt the in-flight request.
                self.stop_request();
            }
            8 => {
                // Terminal toggle: open + focus when not running,
                // close when running (keybar: "Term" / "CloseTerm").
                if self.terminal_state.is_running() {
                    self.terminal_state.close();
                    self.status_message = "Terminal closed".to_string();
                } else {
                    let result = self.terminal_state.open("bash");
                    self.focus = Focus::Terminal;
                    self.status_message = result;
                }
            }
            9 => {
                self.open_menu();
            }
            10 => {
                self.open_quit_confirm();
            }
            // 1-5: currently no action.
            _ => {}
        }
    }

    fn output_line_at_row(&self, row: u16) -> Option<usize> {
        let content_top = self.output_origin.1.saturating_add(1);
        if row < content_top {
            return None;
        }
        let idx = self.scroll_offset as usize + (row - content_top) as usize;
        if idx < self.cached_wrapped.len() && row < content_top + self.output_height {
            Some(idx)
        } else {
            None
        }
    }

    pub fn handle_mouse_drag(&mut self, row: u16, input_start: u16) {
        if self.selecting {
            self.auto_scroll = false;
            if let Some(idx) = self.output_line_at_row(row) {
                self.selection_end = Some(idx);
            }
        } else {
            self.scrollbar_drag_to(row, input_start);
        }
    }

    pub fn handle_mouse_up(&mut self, col: u16, row: u16, width: u16, height: u16) {
        // RELEASE half of a mouse click: fire the pressed button's
        // action if the mouse is still over it, otherwise cancel it.
        // The press is always consumed, even when the dialog it belongs
        // to has closed in the meantime (e.g. via a key press).
        if self.pressed_button.is_some() {
            self.release_pressed_button(col, row, width, height);
        }
        self.pressed_button = None;

        if self.selecting {
            self.selecting = false;
            if let Some(text) = self.selected_text()
                && !text.trim().is_empty()
            {
                self.primary_selection.set_text(text.clone());
                let s = self.selection_start.unwrap_or(0);
                let e = self.selection_end.unwrap_or(0);
                let count = if s <= e { e - s + 1 } else { s - e + 1 };
                self.status_message = format!("Selected {} line(s) copied to X selection", count);
            }
        }
        self.scrollbar_drag_end();
    }

    /// Fires (or cancels) the action of the button the mouse was
    /// holding down. Each dialog re-runs its hit-test so the action
    /// only executes when the release lands on the very button that
    /// was pressed.
    fn release_pressed_button(&mut self, col: u16, row: u16, width: u16, height: u16) {
        let Some(pressed) = self.pressed_button else {
            return;
        };
        match pressed {
            PressedButton::SaveDialogButton(_) => {
                if self.show_save_dialog {
                    self.handle_save_dialog_click(col, row, width, height, ClickPhase::Release);
                }
            }
            PressedButton::FileDialogButton(_) => {
                if self.show_file_dialog {
                    self.handle_file_dialog_click(col, row, width, height, ClickPhase::Release);
                }
            }
            PressedButton::ThemeDialogButton(_) => {
                if self.show_theme_dialog {
                    self.handle_theme_dialog_click(col, row, width, height, ClickPhase::Release);
                }
            }
            PressedButton::ModelDialogConfirm | PressedButton::ModelDialogCancel => {
                if self.show_model_dialog {
                    self.handle_model_dialog_click(col, row, width, height, ClickPhase::Release);
                }
            }
            PressedButton::WorkflowDialogConfirm | PressedButton::WorkflowDialogCancel => {
                if self.show_workflow_dialog {
                    self.handle_workflow_dialog_click(col, row, width, height, ClickPhase::Release);
                }
            }
            PressedButton::SettingsDialogSave | PressedButton::SettingsDialogCancel => {
                if self.show_settings_dialog {
                    self.handle_settings_dialog_click(col, row, width, height, ClickPhase::Release);
                }
            }
            PressedButton::LspDialogConfirm | PressedButton::LspDialogCancel => {
                if self.show_lsp_dialog {
                    self.handle_lsp_dialog_click(col, row, width, height, ClickPhase::Release);
                }
            }
            PressedButton::QuitConfirmYes | PressedButton::QuitConfirmNo => {
                if self.show_quit_confirm {
                    self.handle_quit_confirm_click(col, row, width, height, ClickPhase::Release);
                }
            }
            PressedButton::DeleteMessageYes | PressedButton::DeleteMessageNo => {
                if self.show_delete_confirm {
                    self.handle_delete_confirm_click(col, row, width, height, ClickPhase::Release);
                }
            }
            PressedButton::MessageBoxOk => {
                if self.show_about {
                    self.handle_about_dialog_click(col, row, width, height, ClickPhase::Release);
                } else if self.show_retry_paused {
                    self.handle_retry_paused_click(col, row, width, height, ClickPhase::Release);
                }
            }
            PressedButton::Send => {
                // Still on the send row (the whole input-box bottom
                // border is the send button's clickable area)?
                let input_bottom = height.saturating_sub(2 + self.bottom_rows());
                let has_text = !self.textarea.lines().join("").trim().is_empty();
                if row != input_bottom {
                    return;
                }
                // While the ✎ editor is open the input box edits a
                // context message, so "send" commits that edit instead
                // of firing a request.
                if self.editing_message {
                    self.commit_message_edit();
                } else if has_text && !self.is_loading {
                    self.send_to_ollama_async();
                }
            }
            PressedButton::Keybar(_) => {
                if row + 1 == height {
                    self.handle_keybar_click(col, width, ClickPhase::Release);
                }
            }
        }
    }

    fn selected_text(&self) -> Option<String> {
        let start = self.selection_start?;
        let end = self.selection_end?;
        let (start, end) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        if start >= self.cached_wrapped.len() {
            return None;
        }
        let end = end.min(self.cached_wrapped.len() - 1);
        let mut out = String::new();
        for line in &self.cached_wrapped[start..=end] {
            let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            out.push_str(text.trim_end());
            out.push('\n');
        }
        Some(out)
    }

    /// Maps a mouse row on the scrollbar track to a scroll offset. Thin
    /// wrapper over [`scrollbar_scroll_offset`] — see it for the geometry.
    fn scrollbar_click_to(&mut self, row: u16, input_start: u16) {
        self.auto_scroll = false;
        if let Some(offset) = scrollbar_scroll_offset(row, input_start, self.cached_wrapped.len()) {
            self.scroll_offset = offset;
        }
    }

    pub fn scrollbar_drag_to(&mut self, row: u16, input_start: u16) {
        if !self.scrollbar_dragging {
            return;
        }
        self.scrollbar_click_to(row, input_start);
    }

    pub fn scrollbar_drag_end(&mut self) {
        self.scrollbar_dragging = false;
        self.scrollbar_drag_start = None;
    }

    fn open_model_dialog(&mut self) {
        self.show_model_dialog = true;
        self.model_dialog_selection = 0;
        self.model_dialog_scroll = 0;
        self.model_dialog_focus = ModelDialogFocus::List;
        self.available_models.clear();
        self.model_info = None;
        self.fetch_models_async();
    }

    /// Combined model list shown in the model dialog: local Ollama
    /// models (fetched from `/api/tags`) first, then the cloud models
    /// from `models_cloud.conf`. Each entry carries a cloud flag so the
    /// UI can mark them. A name present in both places is listed once,
    /// flagged as cloud — that is what selecting it actually uses.
    pub fn model_dialog_entries(&self) -> Vec<(String, bool)> {
        let mut entries: Vec<(String, bool)> = Vec::with_capacity(
            self.available_models.len() + self.cloud_models.len(),
        );
        for name in &self.available_models {
            let is_cloud = self.cloud_models.iter().any(|m| &m.name == name);
            entries.push((name.clone(), is_cloud));
        }
        for m in &self.cloud_models {
            if !entries.iter().any(|(n, _)| n == &m.name) {
                entries.push((m.name.clone(), true));
            }
        }
        entries
    }

    /// The dialog row label for a model: cloud models get a `☁` marker
    /// and the current one a `(current)` tag. Long names are truncated
    /// so label + markers always fit the 56-column dialog. Shared by
    /// the render path (main.rs) and the click handler (app.rs) so the
    /// drawn and hit-tested labels agree.
    pub fn model_dialog_label(name: &str, is_cloud: bool, is_current: bool) -> String {
        // 46 chars of name + up to " ☁" + " (current)" fit the inner width.
        let display = if name.chars().count() > 46 {
            format!("{}...", safe_prefix(name, 43))
        } else {
            name.to_string()
        };
        let mut label = if is_cloud {
            format!("{} ☁", display)
        } else {
            display
        };
        if is_current {
            label.push_str(" (current)");
        }
        label
    }

    fn fetch_models_async(&mut self) {
        let url = self.ollama_url.clone();
        let (tx, rx) = mpsc::channel();
        self.models_rx = Some(rx);

        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();

            rt.block_on(async {
                let client = build_reqwest_client(&None);
                let result = match client
                    .get(format!("{}/api/tags", url))
                    .timeout(std::time::Duration::from_secs(10))
                    .send()
                    .await
                {
                    Ok(resp) => match resp.json::<serde_json::Value>().await {
                        Ok(json) => {
                            let models: Vec<String> = json["models"]
                                .as_array()
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|m| m["name"].as_str().map(String::from))
                                        .collect()
                                })
                                .unwrap_or_default();
                            Ok(models)
                        }
                        Err(e) => Err(format!("Failed to parse models: {}", e)),
                    },
                    Err(e) => Err(format!("Failed to connect to Ollama: {}", e)),
                };
                let _ = tx.send(result);
            });
        });
    }

    /// Returns true when a model/ctx response arrived (UI needs redraw).
    pub fn check_model_responses(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.models_rx {
            match rx.try_recv() {
                Ok(Ok(models)) => {
                    changed = true;
                    self.available_models = models;
                    // Pre-select the current model if it's in the list
                    // (combined list — cloud models included).
                    if let Some(idx) = self
                        .model_dialog_entries()
                        .iter()
                        .position(|(m, _)| m == &self.model_name)
                    {
                        self.model_dialog_selection = idx;
                    }
                    // Show the selected model's context size right away.
                    self.fetch_model_info_async();
                    self.models_rx = None;
                }
                Ok(Err(e)) => {
                    changed = true;
                    self.available_models = vec![format!("Error: {}", e)];
                    self.models_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    changed = true;
                    self.available_models = vec!["Failed to fetch models".to_string()];
                    self.models_rx = None;
                }
            }
        }
        if let Some(rx) = &self.model_info_rx {
            match rx.try_recv() {
                Ok(info) => {
                    changed = true;
                    self.model_info = Some(info);
                    self.model_info_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.model_info_rx = None;
                }
            }
        }
        self.check_ctx_response() || changed
    }

    /// Polls an in-flight context-length detection request and caches the
    /// result on `self.ollama_ctx_length`. Detection is only stored in
    /// memory (used as the default `num_ctx`); it never overwrites an
    /// explicit user-set `params.num_ctx`.
    fn check_ctx_response(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.ctx_rx {
            match rx.try_recv() {
                Ok(Some(len)) => {
                    changed = true;
                    self.ollama_ctx_length = Some(len);
                    self.status_message = format!(
                        "Context window detected: {} tokens ({})",
                        len, self.model_name
                    );
                    self.ctx_rx = None;
                }
                Ok(None) => {
                    changed = true;
                    self.ctx_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    changed = true;
                    self.ctx_rx = None;
                }
            }
        }
        changed
    }

    /// Asynchronously queries Ollama's `/api/show` for the current model's
    /// context window and reports it through `ctx_rx`. Non-Ollama (cloud)
    /// models and any fetch failure simply yield `None`.
    pub fn fetch_ctx_async(&mut self, model: String) {
        let url = self.ollama_url.clone();
        let (tx, rx) = mpsc::channel();
        self.ctx_rx = Some(rx);

        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();

            rt.block_on(async {
                let client = build_reqwest_client(&None);
                let ctx = match client
                    .post(format!("{}/api/show", url))
                    .json(&serde_json::json!({ "model": model }))
                    .timeout(std::time::Duration::from_secs(10))
                    .send()
                    .await
                {
                    Ok(resp) => match resp.json::<serde_json::Value>().await {
                        Ok(json) => extract_context_length(&json),
                        Err(_) => None,
                    },
                    Err(_) => None,
                };
                let _ = tx.send(ctx);
            });
        });
    }

    /// Starts an `/api/show` context-length fetch for the model
    /// currently selected in the model dialog; the result lands in
    /// `self.model_info` (polled by `check_model_responses`). Cloud
    /// models get no fetch — their ctx comes from the config.
    fn fetch_model_info_async(&mut self) {
        let Some((model, _)) = self
            .model_dialog_entries()
            .get(self.model_dialog_selection)
            .cloned()
        else {
            return;
        };
        let is_cloud = self.cloud_models.iter().any(|m| m.name == model);
        if is_cloud {
            // num_ctx from the per-model config, if set.
            let ctx = params_for_model(&model, &self.cloud_models, &self.model_params_store)
                .num_ctx;
            self.model_info = Some((model, ctx));
            self.model_info_rx = None;
            return;
        }
        let url = self.ollama_url.clone();
        let (tx, rx) = mpsc::channel();
        self.model_info_rx = Some(rx);
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let client = build_reqwest_client(&None);
                let ctx = match client
                    .post(format!("{}/api/show", url))
                    .json(&serde_json::json!({ "model": model }))
                    .timeout(std::time::Duration::from_secs(10))
                    .send()
                    .await
                {
                    Ok(resp) => match resp.json::<serde_json::Value>().await {
                        Ok(json) => extract_context_length(&json),
                        Err(_) => None,
                    },
                    Err(_) => None,
                };
                let _ = tx.send((model, ctx));
            });
        });
    }

    fn handle_model_dialog_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.show_model_dialog = false;
            }
            KeyCode::Tab => {
                self.model_dialog_focus = match self.model_dialog_focus {
                    ModelDialogFocus::List => ModelDialogFocus::Confirm,
                    ModelDialogFocus::Confirm => ModelDialogFocus::Cancel,
                    ModelDialogFocus::Cancel => ModelDialogFocus::List,
                };
            }
            KeyCode::Left => {
                if self.model_dialog_focus == ModelDialogFocus::Cancel {
                    self.model_dialog_focus = ModelDialogFocus::Confirm;
                }
            }
            KeyCode::Right => {
                if self.model_dialog_focus == ModelDialogFocus::Confirm {
                    self.model_dialog_focus = ModelDialogFocus::Cancel;
                }
            }
            KeyCode::Up => {
                let max = self.model_dialog_entries().len();
                if self.model_dialog_focus == ModelDialogFocus::List && max > 0 {
                    // Wrap around: first entry -> last.
                    self.model_dialog_selection =
                        (self.model_dialog_selection + max - 1) % max;
                    self.fetch_model_info_async();
                }
            }
            KeyCode::Down => {
                if self.model_dialog_focus == ModelDialogFocus::List {
                    let max = self.model_dialog_entries().len();
                    if max > 0 {
                        // Wrap around: last entry -> first.
                        self.model_dialog_selection = (self.model_dialog_selection + 1) % max;
                        self.fetch_model_info_async();
                    }
                }
            }
            KeyCode::Enter => match self.model_dialog_focus {
                ModelDialogFocus::List => {
                    if !self.model_dialog_entries().is_empty() {
                        self.model_dialog_focus = ModelDialogFocus::Confirm;
                    }
                }
                ModelDialogFocus::Confirm => self.confirm_model_selection(),
                ModelDialogFocus::Cancel => self.show_model_dialog = false,
            },
            _ => {}
        }
    }

    /// Reloads `self.params` from the per-model configuration after the
    /// current model changed (model dialog, /model, session load, ...).
    fn apply_model_params(&mut self) {
        self.params = params_for_model(&self.model_name, &self.cloud_models, &self.model_params_store);
    }

    fn confirm_model_selection(&mut self) {
        if let Some((model, _)) = self
            .model_dialog_entries()
            .get(self.model_dialog_selection)
        {
            let model = model.clone();
            self.model_name = model.clone();
            self.apply_model_params();
            self.ollama_ctx_length = None;
            // Re-detect the new model's context window for Ollama models.
            let is_cloud = self.cloud_models.iter().any(|m| m.name == self.model_name);
            if !is_cloud {
                self.fetch_ctx_async(self.model_name.clone());
            }
            self.status_message = format!("Model set to: {}", self.model_name);
        }
        self.show_model_dialog = false;
    }

    fn handle_model_dialog_click(
        &mut self,
        col: u16,
        row: u16,
        width: u16,
        height: u16,
        phase: ClickPhase,
    ) {
        let area = Rect::new(0, 0, width, height);
        let entries = self.model_dialog_entries();
        let model_count = entries.len() as u16;
        // Same geometry the render path uses — no duplicated constants.
        let (popup_area, list_area, _info_y, btn_y, confirm_x, cancel_x) =
            crate::ui::model_dialog_geometry(model_count, area);

        if col < popup_area.x
            || col >= popup_area.x + popup_area.width
            || row < popup_area.y
            || row >= popup_area.y + popup_area.height
        {
            if phase == ClickPhase::Press {
                self.show_model_dialog = false;
            }
            return;
        }

        // Click inside the list box selects that model (and refreshes
        // the context info shown below the list). Labels match the
        // rendered ones; hit_test only maps rows back to indices.
        let items: Vec<(String, bool, bool)> = entries
            .iter()
            .map(|(name, is_cloud)| {
                (
                    Self::model_dialog_label(name, *is_cloud, name == &self.model_name),
                    name == &self.model_name,
                    *is_cloud,
                )
            })
            .collect();
        let listbox = crate::ui::ListBox::new(
            items,
            self.model_dialog_selection,
            self.model_dialog_scroll,
            true,
            "Models",
        );
        if let Some(idx) = listbox.hit_test(row, list_area) {
            if phase == ClickPhase::Press && idx != self.model_dialog_selection {
                self.model_dialog_selection = idx;
                self.fetch_model_info_async();
            }
            if phase == ClickPhase::Press {
                self.model_dialog_focus = ModelDialogFocus::List;
            }
            return;
        }

        let confirm_btn = Button::new(
            "Confirm",
            confirm_x,
            btn_y,
            self.model_dialog_focus == ModelDialogFocus::Confirm,
            Color::Green,
            Color::Green,
        );
        let cancel_btn = Button::new(
            "Cancel",
            cancel_x,
            btn_y,
            self.model_dialog_focus == ModelDialogFocus::Cancel,
            Color::Red,
            Color::Red,
        );

        if confirm_btn.is_clicked(col, row) {
            if phase == ClickPhase::Press {
                self.model_dialog_focus = ModelDialogFocus::Confirm;
                self.pressed_button = Some(PressedButton::ModelDialogConfirm);
            } else if self.pressed_button == Some(PressedButton::ModelDialogConfirm) {
                self.confirm_model_selection();
            }
            return;
        }
        if cancel_btn.is_clicked(col, row) {
            if phase == ClickPhase::Press {
                self.model_dialog_focus = ModelDialogFocus::Cancel;
                self.pressed_button = Some(PressedButton::ModelDialogCancel);
            } else if self.pressed_button == Some(PressedButton::ModelDialogCancel) {
                self.show_model_dialog = false;
            }
        }
    }

    // ── Workflow dialog (Edit → Workflow...) ─────────────────────────

    fn open_workflow_dialog(&mut self) {
        self.show_workflow_dialog = true;
        self.workflow_dialog_selection = ChatMode::ALL
            .iter()
            .position(|m| *m == self.chat_mode)
            .unwrap_or(0);
        self.workflow_dialog_scroll = 0;
        self.workflow_dialog_focus = WorkflowDialogFocus::List;
    }

    fn confirm_workflow_selection(&mut self) {
        let mode = ChatMode::ALL[self.workflow_dialog_selection];
        if mode != self.chat_mode {
            self.chat_mode = mode;
            self.status_message = format!("Workflow mode: {}", mode.label());
        }
        self.show_workflow_dialog = false;
    }

    fn handle_workflow_dialog_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.show_workflow_dialog = false;
            }
            KeyCode::Tab => {
                self.workflow_dialog_focus = match self.workflow_dialog_focus {
                    WorkflowDialogFocus::List => WorkflowDialogFocus::Confirm,
                    WorkflowDialogFocus::Confirm => WorkflowDialogFocus::Cancel,
                    WorkflowDialogFocus::Cancel => WorkflowDialogFocus::List,
                };
            }
            KeyCode::Left => {
                if self.workflow_dialog_focus == WorkflowDialogFocus::Cancel {
                    self.workflow_dialog_focus = WorkflowDialogFocus::Confirm;
                }
            }
            KeyCode::Right => {
                if self.workflow_dialog_focus == WorkflowDialogFocus::Confirm {
                    self.workflow_dialog_focus = WorkflowDialogFocus::Cancel;
                }
            }
            KeyCode::Up => {
                if self.workflow_dialog_focus == WorkflowDialogFocus::List {
                    let max = ChatMode::ALL.len();
                    self.workflow_dialog_selection =
                        (self.workflow_dialog_selection + max - 1) % max;
                }
            }
            KeyCode::Down => {
                if self.workflow_dialog_focus == WorkflowDialogFocus::List {
                    let max = ChatMode::ALL.len();
                    self.workflow_dialog_selection = (self.workflow_dialog_selection + 1) % max;
                }
            }
            KeyCode::Enter => match self.workflow_dialog_focus {
                WorkflowDialogFocus::List => {
                    self.workflow_dialog_focus = WorkflowDialogFocus::Confirm;
                }
                WorkflowDialogFocus::Confirm => self.confirm_workflow_selection(),
                WorkflowDialogFocus::Cancel => self.show_workflow_dialog = false,
            },
            _ => {}
        }
    }

    fn handle_workflow_dialog_click(
        &mut self,
        col: u16,
        row: u16,
        width: u16,
        height: u16,
        phase: ClickPhase,
    ) {
        let area = Rect::new(0, 0, width, height);
        // Same geometry the render path uses — no duplicated constants.
        let (popup_area, list_area, _info_y, btn_y, confirm_x, cancel_x) =
            crate::ui::workflow_dialog_geometry(ChatMode::ALL.len() as u16, area);

        if col < popup_area.x
            || col >= popup_area.x + popup_area.width
            || row < popup_area.y
            || row >= popup_area.y + popup_area.height
        {
            if phase == ClickPhase::Press {
                self.show_workflow_dialog = false;
            }
            return;
        }

        let items: Vec<(String, bool, bool)> = ChatMode::ALL
            .iter()
            .map(|m| (m.label().to_string(), false, false))
            .collect();
        let listbox = crate::ui::ListBox::new(
            items,
            self.workflow_dialog_selection,
            self.workflow_dialog_scroll,
            true,
            "Mode",
        );
        if let Some(idx) = listbox.hit_test(row, list_area) {
            if phase == ClickPhase::Press {
                self.workflow_dialog_selection = idx;
                self.workflow_dialog_focus = WorkflowDialogFocus::List;
            }
            return;
        }

        let confirm_btn = Button::new(
            "OK",
            confirm_x,
            btn_y,
            self.workflow_dialog_focus == WorkflowDialogFocus::Confirm,
            Color::Green,
            Color::Green,
        );
        let cancel_btn = Button::new(
            "Cancel",
            cancel_x,
            btn_y,
            self.workflow_dialog_focus == WorkflowDialogFocus::Cancel,
            Color::Red,
            Color::Red,
        );

        if confirm_btn.is_clicked(col, row) {
            if phase == ClickPhase::Press {
                self.workflow_dialog_focus = WorkflowDialogFocus::Confirm;
                self.pressed_button = Some(PressedButton::WorkflowDialogConfirm);
            } else if self.pressed_button == Some(PressedButton::WorkflowDialogConfirm) {
                self.confirm_workflow_selection();
            }
            return;
        }
        if cancel_btn.is_clicked(col, row) {
            if phase == ClickPhase::Press {
                self.workflow_dialog_focus = WorkflowDialogFocus::Cancel;
                self.pressed_button = Some(PressedButton::WorkflowDialogCancel);
            } else if self.pressed_button == Some(PressedButton::WorkflowDialogCancel) {
                self.show_workflow_dialog = false;
            }
        }
    }

    fn open_settings_dialog(&mut self) {
        self.show_settings_dialog = true;
        self.settings_focus = SettingsFocus::Proxy;
        self.settings_cursor = 0;
        self.settings_proxy = self.proxy.clone().unwrap_or_default();
        self.settings_ollama_url = self.ollama_url.clone();
        self.settings_temperature = format!("{}", self.params.temperature);
        self.settings_top_p = format!("{}", self.params.top_p);
        self.settings_top_k = format!("{}", self.params.top_k);
        self.settings_frequency_penalty = format!("{}", self.params.frequency_penalty);
        self.settings_presence_penalty = format!("{}", self.params.presence_penalty);
        self.settings_max_tokens = self
            .params
            .max_output_tokens
            .map(|n| n.to_string())
            .unwrap_or_default();
        self.settings_reasoning_effort = self.params.reasoning_effort.clone().unwrap_or_default();
        self.settings_max_tool_rounds = self.max_tool_rounds.to_string();
        self.settings_justify = self.justify;
        self.settings_num_ctx = self
            .params
            .num_ctx
            .map(|n| n.to_string())
            .unwrap_or_default();
    }

    fn open_lsp_dialog(&mut self) {
        self.show_lsp_dialog = true;
        self.lsp_dialog_focus = LspDialogFocus::LspEnabled;
        self.lsp_dialog_cursor = 0;
        self.settings_lsp_server = self.lsp_server.clone();
        self.settings_lsp_workspace = self.lsp_workspace.clone();
        self.settings_lsp_auto_diagnostics = self.lsp_auto_diagnostics;
        self.settings_kotlin_lsp_server = self.kotlin_lsp_server.clone();
        self.settings_kotlin_lsp_workspace = self.kotlin_lsp_workspace.clone();
    }

    fn handle_settings_dialog_key(&mut self, key: KeyEvent) {
        let is_text_field = self.settings_focus.is_text_field();
        let is_toggle = matches!(self.settings_focus, SettingsFocus::Justify);

        match key.code {
            KeyCode::Esc => {
                self.show_settings_dialog = false;
            }
            KeyCode::Tab => {
                self.settings_cursor = 0;
                self.settings_focus = self.settings_focus.next();
            }
            KeyCode::BackTab => {
                self.settings_cursor = 0;
                self.settings_focus = self.settings_focus.prev();
            }
            KeyCode::Up => {
                self.settings_cursor = 0;
                self.settings_focus = self.settings_focus.prev();
            }
            KeyCode::Down => {
                self.settings_cursor = 0;
                self.settings_focus = self.settings_focus.next();
            }
            KeyCode::Left => {
                if is_text_field {
                    self.settings_cursor = self.settings_cursor.saturating_sub(1);
                } else if is_toggle {
                    self.toggle_settings_checkbox();
                } else if self.settings_focus == SettingsFocus::Save {
                    self.settings_focus = SettingsFocus::Cancel;
                } else if self.settings_focus == SettingsFocus::Cancel {
                    self.settings_focus = SettingsFocus::Save;
                }
            }
            KeyCode::Right => {
                if is_text_field {
                    let field = self.settings_field_text();
                    if self.settings_cursor < field.chars().count() {
                        self.settings_cursor += 1;
                    }
                } else if is_toggle {
                    self.toggle_settings_checkbox();
                } else if self.settings_focus == SettingsFocus::Save {
                    self.settings_focus = SettingsFocus::Cancel;
                } else if self.settings_focus == SettingsFocus::Cancel {
                    self.settings_focus = SettingsFocus::Save;
                }
            }
            KeyCode::Home => {
                if is_text_field {
                    self.settings_cursor = 0;
                }
            }
            KeyCode::End => {
                if is_text_field {
                    let field = self.settings_field_text();
                    self.settings_cursor = field.chars().count();
                }
            }
            KeyCode::Char(c) if is_text_field => {
                let cursor = self.settings_cursor;
                let field = self.settings_field_mut();
                let byte_idx = field
                    .char_indices()
                    .nth(cursor)
                    .map_or(field.len(), |(i, _)| i);
                field.insert(byte_idx, c);
                self.settings_cursor = cursor + 1;
            }
            KeyCode::Backspace if is_text_field => {
                if self.settings_cursor > 0 {
                    self.settings_cursor -= 1;
                    let cursor = self.settings_cursor;
                    let field = self.settings_field_mut();
                    let byte_idx = field
                        .char_indices()
                        .nth(cursor)
                        .map_or(field.len(), |(i, _)| i);
                    field.remove(byte_idx);
                }
            }
            KeyCode::Delete if is_text_field => {
                let cursor = self.settings_cursor;
                let field_text = self.settings_field_text();
                if cursor < field_text.chars().count() {
                    let field = self.settings_field_mut();
                    let byte_idx = field
                        .char_indices()
                        .nth(cursor)
                        .map_or(field.len(), |(i, _)| i);
                    field.remove(byte_idx);
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') if !is_text_field => {
                if is_toggle {
                    self.toggle_settings_checkbox();
                } else {
                    match self.settings_focus {
                        SettingsFocus::Save => self.confirm_settings(),
                        SettingsFocus::Cancel => self.show_settings_dialog = false,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// Handles keyboard input in the LSP dialog.
    fn handle_lsp_dialog_key(&mut self, key: KeyEvent) {
        let is_text_field = self.lsp_dialog_focus.is_text_field();
        let is_toggle = self.lsp_dialog_focus.is_toggle();

        match key.code {
            KeyCode::Esc => {
                self.show_lsp_dialog = false;
            }
            KeyCode::Tab => {
                self.lsp_dialog_cursor = 0;
                self.lsp_dialog_focus = self.lsp_dialog_focus.next();
            }
            KeyCode::BackTab => {
                self.lsp_dialog_cursor = 0;
                self.lsp_dialog_focus = self.lsp_dialog_focus.prev();
            }
            KeyCode::Up => {
                self.lsp_dialog_cursor = 0;
                self.lsp_dialog_focus = self.lsp_dialog_focus.prev();
            }
            KeyCode::Down => {
                self.lsp_dialog_cursor = 0;
                self.lsp_dialog_focus = self.lsp_dialog_focus.next();
            }
            KeyCode::Left => {
                if is_text_field {
                    self.lsp_dialog_cursor = self.lsp_dialog_cursor.saturating_sub(1);
                } else if is_toggle {
                    self.toggle_lsp_dialog_checkbox();
                } else if self.lsp_dialog_focus == LspDialogFocus::Save {
                    self.lsp_dialog_focus = LspDialogFocus::Cancel;
                } else if self.lsp_dialog_focus == LspDialogFocus::Cancel {
                    self.lsp_dialog_focus = LspDialogFocus::Save;
                }
            }
            KeyCode::Right => {
                if is_text_field {
                    let field = self.lsp_dialog_field_text();
                    if self.lsp_dialog_cursor < field.chars().count() {
                        self.lsp_dialog_cursor += 1;
                    }
                } else if is_toggle {
                    self.toggle_lsp_dialog_checkbox();
                } else if self.lsp_dialog_focus == LspDialogFocus::Save {
                    self.lsp_dialog_focus = LspDialogFocus::Cancel;
                } else if self.lsp_dialog_focus == LspDialogFocus::Cancel {
                    self.lsp_dialog_focus = LspDialogFocus::Save;
                }
            }
            KeyCode::Home => {
                if is_text_field {
                    self.lsp_dialog_cursor = 0;
                }
            }
            KeyCode::End => {
                if is_text_field {
                    let field = self.lsp_dialog_field_text();
                    self.lsp_dialog_cursor = field.chars().count();
                }
            }
            KeyCode::Char(c) if is_text_field => {
                let cursor = self.lsp_dialog_cursor;
                let field = self.lsp_dialog_field_mut();
                let byte_idx = field
                    .char_indices()
                    .nth(cursor)
                    .map_or(field.len(), |(i, _)| i);
                field.insert(byte_idx, c);
                self.lsp_dialog_cursor = cursor + 1;
            }
            KeyCode::Backspace if is_text_field => {
                if self.lsp_dialog_cursor > 0 {
                    self.lsp_dialog_cursor -= 1;
                    let cursor = self.lsp_dialog_cursor;
                    let field = self.lsp_dialog_field_mut();
                    let byte_idx = field
                        .char_indices()
                        .nth(cursor)
                        .map_or(field.len(), |(i, _)| i);
                    field.remove(byte_idx);
                }
            }
            KeyCode::Delete if is_text_field => {
                let cursor = self.lsp_dialog_cursor;
                let field_text = self.lsp_dialog_field_text();
                if cursor < field_text.chars().count() {
                    let field = self.lsp_dialog_field_mut();
                    let byte_idx = field
                        .char_indices()
                        .nth(cursor)
                        .map_or(field.len(), |(i, _)| i);
                    field.remove(byte_idx);
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') if !is_text_field => {
                if is_toggle {
                    self.toggle_lsp_dialog_checkbox();
                } else {
                    match self.lsp_dialog_focus {
                        LspDialogFocus::Save => self.confirm_lsp_dialog(),
                        LspDialogFocus::Cancel => self.show_lsp_dialog = false,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// Toggles the checkbox field currently focused in the LSP dialog.
    fn toggle_lsp_dialog_checkbox(&mut self) {
        match self.lsp_dialog_focus {
            LspDialogFocus::LspEnabled => self.lsp_enabled = !self.lsp_enabled,
            LspDialogFocus::LspAutoDiagnostics => {
                self.settings_lsp_auto_diagnostics = !self.settings_lsp_auto_diagnostics
            }
            LspDialogFocus::KotlinLspEnabled => {
                self.kotlin_lsp_enabled = !self.kotlin_lsp_enabled
            }
            _ => {}
        }
    }

    /// Toggles the checkbox field currently focused in the Settings
    /// dialog (Justify). No-op on text fields / buttons.
    fn toggle_settings_checkbox(&mut self) {
        match self.settings_focus {
            SettingsFocus::Justify => self.settings_justify = !self.settings_justify,
            _ => {}
        }
    }

    fn settings_field_text(&self) -> &str {
        match self.settings_focus {
            SettingsFocus::Proxy => &self.settings_proxy,
            SettingsFocus::OllamaUrl => &self.settings_ollama_url,
            SettingsFocus::Temperature => &self.settings_temperature,
            SettingsFocus::TopP => &self.settings_top_p,
            SettingsFocus::TopK => &self.settings_top_k,
            SettingsFocus::FrequencyPenalty => &self.settings_frequency_penalty,
            SettingsFocus::PresencePenalty => &self.settings_presence_penalty,
            SettingsFocus::MaxTokens => &self.settings_max_tokens,
            SettingsFocus::ReasoningEffort => &self.settings_reasoning_effort,
            SettingsFocus::MaxToolRounds => &self.settings_max_tool_rounds,
            SettingsFocus::MaxRetries => &self.settings_max_retries,
            SettingsFocus::NumCtx => &self.settings_num_ctx,
            _ => "",
        }
    }

    fn settings_field_mut(&mut self) -> &mut String {
        match self.settings_focus {
            SettingsFocus::Proxy => &mut self.settings_proxy,
            SettingsFocus::OllamaUrl => &mut self.settings_ollama_url,
            SettingsFocus::Temperature => &mut self.settings_temperature,
            SettingsFocus::TopP => &mut self.settings_top_p,
            SettingsFocus::TopK => &mut self.settings_top_k,
            SettingsFocus::FrequencyPenalty => &mut self.settings_frequency_penalty,
            SettingsFocus::PresencePenalty => &mut self.settings_presence_penalty,
            SettingsFocus::MaxTokens => &mut self.settings_max_tokens,
            SettingsFocus::ReasoningEffort => &mut self.settings_reasoning_effort,
            SettingsFocus::MaxToolRounds => &mut self.settings_max_tool_rounds,
            SettingsFocus::MaxRetries => &mut self.settings_max_retries,
            SettingsFocus::NumCtx => &mut self.settings_num_ctx,
            _ => unreachable!(),
        }
    }

    fn lsp_dialog_field_text(&self) -> &str {
        match self.lsp_dialog_focus {
            LspDialogFocus::LspServer => &self.settings_lsp_server,
            LspDialogFocus::LspWorkspace => &self.settings_lsp_workspace,
            LspDialogFocus::KotlinLspServer => &self.settings_kotlin_lsp_server,
            LspDialogFocus::KotlinLspWorkspace => &self.settings_kotlin_lsp_workspace,
            _ => "",
        }
    }

    fn lsp_dialog_field_mut(&mut self) -> &mut String {
        match self.lsp_dialog_focus {
            LspDialogFocus::LspServer => &mut self.settings_lsp_server,
            LspDialogFocus::LspWorkspace => &mut self.settings_lsp_workspace,
            LspDialogFocus::KotlinLspServer => &mut self.settings_kotlin_lsp_server,
            LspDialogFocus::KotlinLspWorkspace => &mut self.settings_kotlin_lsp_workspace,
            _ => unreachable!(),
        }
    }

    fn confirm_settings(&mut self) {
        let proxy_val = self.settings_proxy.trim().to_string();
        self.proxy = if proxy_val.is_empty() || proxy_val.eq_ignore_ascii_case("off") {
            None
        } else {
            Some(proxy_val)
        };
        self.ollama_url = self.settings_ollama_url.trim().to_string();
        self.params
            .apply_key("temperature", self.settings_temperature.trim());
        self.params.apply_key("top_p", self.settings_top_p.trim());
        self.params.apply_key("top_k", self.settings_top_k.trim());
        self.params
            .apply_key("frequency_penalty", self.settings_frequency_penalty.trim());
        self.params
            .apply_key("presence_penalty", self.settings_presence_penalty.trim());
        self.params
            .apply_key("max_output_tokens", self.settings_max_tokens.trim());
        // Keep the `no`/`once` send policy (prefix in front of the key)
        // when saving the dialog: the field holds only the value.
        let effort_key = match self.params.reasoning_effort_send {
            ParamSend::Always => "reasoning_effort",
            ParamSend::Never => "no reasoning_effort",
            ParamSend::Once => "once reasoning_effort",
        };
        self.params
            .apply_key(effort_key, self.settings_reasoning_effort.trim());
        self.params
            .apply_key("num_ctx", self.settings_num_ctx.trim());
        if let Ok(v) = self.settings_max_tool_rounds.trim().parse::<usize>()
            && v > 0
        {
            self.max_tool_rounds = v;
        }
        if let Ok(v) = self.settings_max_retries.trim().parse::<u32>()
            && (1..=50).contains(&v)
        {
            self.max_retries = v;
        }
        self.justify = self.settings_justify;
        let _ = self.save_config();
        self.show_settings_dialog = false;
        self.status_message = "Settings saved".to_string();
    }

    fn confirm_lsp_dialog(&mut self) {
        self.lsp_server = self.settings_lsp_server.trim().to_string();
        self.lsp_workspace = self.settings_lsp_workspace.trim().to_string();
        self.lsp_auto_diagnostics = self.settings_lsp_auto_diagnostics;
        self.kotlin_lsp_server = self.settings_kotlin_lsp_server.trim().to_string();
        self.kotlin_lsp_workspace = self.settings_kotlin_lsp_workspace.trim().to_string();

        // Apply LSP changes: start/stop rust-analyzer to match the new state.
        if self.lsp_enabled {
            let root = crate::lsp::resolve_workspace(&self.lsp_workspace, &self.save_path);
            let server = self.lsp_server.clone();
            self.start_lsp(root, server);
        } else {
            self.lsp.stop("rust");
        }

        // Apply Kotlin LSP changes: connect/disconnect the Kotlin LSP server.
        if self.kotlin_lsp_enabled {
            let root = crate::lsp::resolve_workspace(&self.kotlin_lsp_workspace, &self.save_path);
            let _ = self.lsp.start(
                "kotlin",
                root,
                crate::lsp::LspConnect::Tcp {
                    addr: self.kotlin_lsp_server.clone(),
                },
            );
        } else {
            self.lsp.stop("kotlin");
        }

        let _ = self.save_config();
        self.show_lsp_dialog = false;
        self.status_message = "LSP settings saved".to_string();
    }

    fn handle_settings_dialog_click(
        &mut self,
        col: u16,
        row: u16,
        width: u16,
        height: u16,
        phase: ClickPhase,
    ) {
        // Shared geometry: must agree with render_settings_dialog
        // (main.rs) — same popup size, same field rows, same button row.
        let layout = crate::ui::settings_dialog_layout(Rect::new(0, 0, width, height));
        let dialog_x = layout.popup.x;
        let dialog_y = layout.popup.y;
        let dialog_w = layout.popup.width;
        let dialog_h = layout.popup.height;
        let inner_x = layout.inner_x;
        let inner_y = layout.inner_y;
        let inner_w = layout.inner_w;

        if col < dialog_x
            || col >= dialog_x + dialog_w
            || row < dialog_y
            || row >= dialog_y + dialog_h
        {
            if phase == ClickPhase::Press {
                self.show_settings_dialog = false;
            }
            return;
        }

        let fields = [
            (SettingsFocus::Proxy, "Proxy URL:"),
            (SettingsFocus::OllamaUrl, "Ollama URL:"),
            (SettingsFocus::Temperature, "Temperature:"),
            (SettingsFocus::TopP, "Top-P:"),
            (SettingsFocus::TopK, "Top-K:"),
            (SettingsFocus::FrequencyPenalty, "Freq Penalty:"),
            (SettingsFocus::PresencePenalty, "Pres Penalty:"),
            (SettingsFocus::MaxTokens, "Max Tokens:"),
            (SettingsFocus::ReasoningEffort, "Effort:"),
            (SettingsFocus::MaxToolRounds, "Max Rounds:"),
            (SettingsFocus::MaxRetries, "Max Retries:"),
            (SettingsFocus::NumCtx, "Num Ctx:"),
            (SettingsFocus::Justify, "Justify:"),
        ];

        for (i, (focus, _label)) in fields.iter().enumerate() {
            let field_y = inner_y + i as u16 * 2;
            let max_w = inner_w.saturating_sub(16);
            if row == field_y {
                if matches!(*focus, SettingsFocus::Justify) {
                    if phase == ClickPhase::Press {
                        self.settings_focus = *focus;
                        self.toggle_settings_checkbox();
                    }
                    return;
                } else if col >= inner_x + 14 && col < inner_x + 14 + max_w + 2 {
                    if phase == ClickPhase::Press {
                        self.settings_focus = *focus;
                    }
                    return;
                }
            }
        }

        let btn_y = layout.btn_y;
        let save_label = "Save";
        let cancel_label = "Cancel";
        let save_w = save_label.len() as u16 + 4;
        let cancel_w = cancel_label.len() as u16 + 4;
        let gap: u16 = 4;
        let total_btn_w = save_w + gap + cancel_w;
        let btn_start_x = inner_x + (inner_w.saturating_sub(total_btn_w)) / 2;

        if row == btn_y {
            let save_hit = col >= btn_start_x && col < btn_start_x + save_w;
            let cancel_hit =
                col >= btn_start_x + save_w + gap && col < btn_start_x + total_btn_w;
            if save_hit || cancel_hit {
                let pressed_id = if save_hit {
                    PressedButton::SettingsDialogSave
                } else {
                    PressedButton::SettingsDialogCancel
                };
                if phase == ClickPhase::Press {
                    // Press: focus + pressed highlight; the action waits
                    // for mouse-up on the same button.
                    self.settings_focus = if save_hit {
                        SettingsFocus::Save
                    } else {
                        SettingsFocus::Cancel
                    };
                    self.pressed_button = Some(pressed_id);
                } else if self.pressed_button == Some(pressed_id) {
                    if save_hit {
                        self.confirm_settings();
                    } else {
                        self.show_settings_dialog = false;
                    }
                }
            }
        }
    }

    /// Handles mouse clicks in the LSP dialog. Geometry is shared with
    /// `render_lsp_dialog` (main.rs) so drawn and clickable coordinates
    /// always agree.
    fn handle_lsp_dialog_click(
        &mut self,
        col: u16,
        row: u16,
        width: u16,
        height: u16,
        phase: ClickPhase,
    ) {
        // Shared geometry: must agree with render_lsp_dialog (main.rs) —
        // same popup size, same label/input columns, buttons on the last
        // row inside the dialog.
        let layout = crate::ui::lsp_dialog_layout(Rect::new(0, 0, width, height));
        let popup = layout.popup;
        let inner_y = layout.inner_y;
        // Input box column: right after the fixed-width label column.
        let value_x = layout.inner_x + crate::ui::LSP_LABEL_W;
        let value_w = layout.inner_w.saturating_sub(crate::ui::LSP_LABEL_W);

        if col < popup.x
            || col >= popup.x + popup.width
            || row < popup.y
            || row >= popup.y + popup.height
        {
            if phase == ClickPhase::Press {
                self.show_lsp_dialog = false;
            }
            return;
        }

        let fields = [
            (LspDialogFocus::LspEnabled, "Rust-analyzer LSP:"),
            (LspDialogFocus::LspServer, "Server:"),
            (LspDialogFocus::LspWorkspace, "Workspace:"),
            (LspDialogFocus::LspAutoDiagnostics, "Auto-diagnostics:"),
            (LspDialogFocus::KotlinLspEnabled, "Kotlin LSP:"),
            (LspDialogFocus::KotlinLspServer, "Kotlin Server:"),
            (LspDialogFocus::KotlinLspWorkspace, "Kotlin Workspace:"),
        ];

        for (i, (focus, _label)) in fields.iter().enumerate() {
            let field_y = inner_y + i as u16 * 2;
            if row == field_y {
                if focus.is_toggle() {
                    if phase == ClickPhase::Press {
                        self.lsp_dialog_focus = *focus;
                        self.toggle_lsp_dialog_checkbox();
                    }
                    return;
                } else if col >= value_x && col < value_x + value_w {
                    if phase == ClickPhase::Press {
                        self.lsp_dialog_focus = *focus;
                    }
                    return;
                }
            }
        }

        let btn_y = layout.btn_y;
        let save_w = layout.save_w;
        let btn_start_x = layout.save_x;

        if row == btn_y {
            let save_hit = col >= btn_start_x && col < btn_start_x + save_w;
            let cancel_hit = col >= layout.cancel_x && col < layout.cancel_x + layout.cancel_w;
            if save_hit || cancel_hit {
                let pressed_id = if save_hit {
                    PressedButton::LspDialogConfirm
                } else {
                    PressedButton::LspDialogCancel
                };
                if phase == ClickPhase::Press {
                    self.lsp_dialog_focus = if save_hit {
                        LspDialogFocus::Save
                    } else {
                        LspDialogFocus::Cancel
                    };
                    self.pressed_button = Some(pressed_id);
                } else if self.pressed_button == Some(pressed_id) {
                    if save_hit {
                        self.confirm_lsp_dialog();
                    } else {
                        self.show_lsp_dialog = false;
                    }
                }
            }
        }
    }

    /// The single source of truth for the About dialog — both the render
    /// path (main.rs) and click hit-testing build the same box (including
    /// the logo header), so their layouts always agree.
    pub fn about_box(&self) -> crate::ui::MessageBox {
        crate::ui::MessageBox::new("About", &self.about_message)
            .with_header(crate::ui::rustama_logo_lines())
    }

    fn handle_about_dialog_click(
        &mut self,
        col: u16,
        row: u16,
        width: u16,
        height: u16,
        phase: ClickPhase,
    ) {
        let area = Rect::new(0, 0, width, height);
        let mb = self.about_box();
        if mb.hit_test(col, row, area) {
            if phase == ClickPhase::Press {
                self.pressed_button = Some(PressedButton::MessageBoxOk);
            } else if self.pressed_button == Some(PressedButton::MessageBoxOk) {
                self.show_about = false;
            }
        }
    }

    /// Retry Paused is a plain MessageBox: its OK button follows the
    /// same press/release semantics as every other button.
    fn handle_retry_paused_click(
        &mut self,
        col: u16,
        row: u16,
        width: u16,
        height: u16,
        phase: ClickPhase,
    ) {
        let area = Rect::new(0, 0, width, height);
        let mb = crate::ui::MessageBox::new("Retry Paused", &self.retry_paused_message);
        if mb.hit_test(col, row, area) {
            if phase == ClickPhase::Press {
                self.pressed_button = Some(PressedButton::MessageBoxOk);
            } else if self.pressed_button == Some(PressedButton::MessageBoxOk) {
                self.show_retry_paused = false;
            }
        }
    }

    fn open_quit_confirm(&mut self) {
        self.show_quit_confirm = true;
        // Default to the safe choice.
        self.quit_confirm_focus = crate::ui::ConfirmFocus::No;
    }

    /// The edit-mode deletion confirmation. Shared by rendering and
    /// mouse hit-testing so both always use identical geometry/text.
    pub fn delete_confirmation_box(&self) -> crate::ui::ConfirmationBox {
        let pair_note = match self.messages.get(self.edit_selection) {
            Some(ChatMessage::ToolCall { .. } | ChatMessage::ToolResult { .. }) => {
                "\nIts paired tool call/result is removed too."
            }
            _ => "",
        };
        crate::ui::ConfirmationBox::new(
            "Remove Message",
            &format!(
                "Remove message #{} from the context?{}",
                self.edit_selection + 1,
                pair_note
            ),
        )
        .with_labels("Remove", "Cancel")
    }

    /// Open the confirmation instead of deleting immediately. The
    /// selection is frozen while the modal is open.
    fn request_delete_selected_message(&mut self) {
        if self.edit_target_valid(self.edit_selection) {
            self.show_delete_confirm = true;
            self.delete_confirm_focus = crate::ui::ConfirmFocus::No;
        }
    }

    fn confirm_delete_selected_message(&mut self) {
        self.show_delete_confirm = false;
        self.delete_selected_message();
    }

    fn handle_delete_confirm_key(&mut self, key: KeyEvent) {
        use crate::ui::ConfirmFocus;
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                self.show_delete_confirm = false;
            }
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Char('d') | KeyCode::Delete => {
                self.confirm_delete_selected_message();
            }
            KeyCode::Enter => match self.delete_confirm_focus {
                ConfirmFocus::Yes => self.confirm_delete_selected_message(),
                ConfirmFocus::No => self.show_delete_confirm = false,
            },
            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                self.delete_confirm_focus = match self.delete_confirm_focus {
                    ConfirmFocus::Yes => ConfirmFocus::No,
                    ConfirmFocus::No => ConfirmFocus::Yes,
                };
            }
            _ => {}
        }
    }

    fn handle_delete_confirm_click(
        &mut self,
        col: u16,
        row: u16,
        width: u16,
        height: u16,
        phase: ClickPhase,
    ) {
        use crate::ui::ConfirmHit;
        let area = Rect::new(0, 0, width, height);
        let cb = self.delete_confirmation_box();
        match cb.hit_test(col, row, area) {
            ConfirmHit::Yes => {
                if phase == ClickPhase::Press {
                    self.delete_confirm_focus = crate::ui::ConfirmFocus::Yes;
                    self.pressed_button = Some(PressedButton::DeleteMessageYes);
                } else if self.pressed_button == Some(PressedButton::DeleteMessageYes) {
                    self.confirm_delete_selected_message();
                }
            }
            ConfirmHit::No => {
                if phase == ClickPhase::Press {
                    self.delete_confirm_focus = crate::ui::ConfirmFocus::No;
                    self.pressed_button = Some(PressedButton::DeleteMessageNo);
                } else if self.pressed_button == Some(PressedButton::DeleteMessageNo) {
                    self.show_delete_confirm = false;
                }
            }
            ConfirmHit::Outside => {
                if phase == ClickPhase::Press {
                    self.show_delete_confirm = false;
                }
            }
            ConfirmHit::None => {}
        }
    }

    fn handle_quit_confirm_key(&mut self, key: KeyEvent) {
        use crate::ui::ConfirmFocus;
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                self.show_quit_confirm = false;
            }
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.autosave_session();
                self.terminal_state.close();
                self.should_quit = true;
            }
            KeyCode::Enter => match self.quit_confirm_focus {
                ConfirmFocus::Yes => {
                    self.autosave_session();
                    self.terminal_state.close();
                    self.should_quit = true;
                }
                ConfirmFocus::No => {
                    self.show_quit_confirm = false;
                }
            },
            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                self.quit_confirm_focus = match self.quit_confirm_focus {
                    ConfirmFocus::Yes => ConfirmFocus::No,
                    ConfirmFocus::No => ConfirmFocus::Yes,
                };
            }
            _ => {}
        }
    }

    fn handle_about_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char('Q') => {
                self.show_about = false;
            }
            _ => {}
        }
    }

    fn handle_quit_confirm_click(
        &mut self,
        col: u16,
        row: u16,
        width: u16,
        height: u16,
        phase: ClickPhase,
    ) {
        use crate::ui::ConfirmHit;
        let area = Rect::new(0, 0, width, height);
        let cb = crate::ui::ConfirmationBox::new("Confirm Quit", "Are you sure you want to quit?");
        match cb.hit_test(col, row, area) {
            ConfirmHit::Yes => {
                if phase == ClickPhase::Press {
                    self.quit_confirm_focus = crate::ui::ConfirmFocus::Yes;
                    self.pressed_button = Some(PressedButton::QuitConfirmYes);
                } else if self.pressed_button == Some(PressedButton::QuitConfirmYes) {
                    self.autosave_session();
                    self.terminal_state.close();
                    self.should_quit = true;
                }
            }
            ConfirmHit::No => {
                if phase == ClickPhase::Press {
                    self.quit_confirm_focus = crate::ui::ConfirmFocus::No;
                    self.pressed_button = Some(PressedButton::QuitConfirmNo);
                } else if self.pressed_button == Some(PressedButton::QuitConfirmNo) {
                    self.show_quit_confirm = false;
                }
            }
            ConfirmHit::Outside => {
                if phase == ClickPhase::Press {
                    self.show_quit_confirm = false;
                }
            }
            ConfirmHit::None => {}
        }
    }

    fn refresh_file_list(&mut self) {
        self.file_dialog_entries.clear();
        self.file_dialog_selection = 0;
        self.file_dialog_scroll = 0;

        if let Ok(entries) = std::fs::read_dir(&self.file_dialog_path) {
            let mut dirs: Vec<(String, bool)> = Vec::new();
            let mut files: Vec<(String, bool)> = Vec::new();

            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with('.') {
                    continue;
                }
                let is_dir = entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
                if self.file_dialog_mode == FileDialogMode::LoadSession
                    && !is_dir
                    && !name.ends_with(".session.rustama")
                {
                    continue;
                }
                if is_dir {
                    dirs.push((name, true));
                } else {
                    files.push((name, false));
                }
            }

            dirs.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
            files.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));

            if self.file_dialog_path.parent().is_some() {
                self.file_dialog_entries.push(("..".to_string(), true));
            }

            self.file_dialog_entries.extend(dirs);
            self.file_dialog_entries.extend(files);
        }
    }

    fn navigate_into(&mut self, name: &str) {
        if name == ".." {
            if let Some(parent) = self.file_dialog_path.parent() {
                self.file_dialog_path = parent.to_path_buf();
            }
        } else {
            self.file_dialog_path.push(name);
        }
        self.refresh_file_list();
    }

    fn open_selected_file(&mut self) {
        if let Some((name, is_dir)) = self
            .file_dialog_entries
            .get(self.file_dialog_selection)
            .cloned()
        {
            if is_dir {
                self.navigate_into(&name);
                return;
            }

            let mut path = self.file_dialog_path.clone();
            path.push(&name);

            if self.file_dialog_mode == FileDialogMode::LoadSession {
                self.autosave_session();
                let json = match std::fs::read_to_string(&path) {
                    Ok(s) => s,
                    Err(e) => {
                        self.status_message = format!("Failed to read session: {}", e);
                        return;
                    }
                };
                let data: serde_json::Value = match serde_json::from_str(&json) {
                    Ok(v) => v,
                    Err(e) => {
                        self.status_message = format!("Invalid session file: {}", e);
                        return;
                    }
                };
                let mut msgs: Vec<ChatMessage> = match parse_messages(&data["messages"]) {
                    Ok(m) => m,
                    Err(e) => {
                        self.status_message = format!("Invalid session data: {}", e);
                        return;
                    }
                };
                patch_tool_call_ids(&mut msgs);
                self.messages = msgs;
                self.streaming_text.clear();
                if let Some(model) = data["model"].as_str() {
                    self.model_name = model.to_string();
                    self.apply_model_params();
                }
                let display_name = name.strip_suffix(".session.rustama").unwrap_or(&name);
                self.session_name = display_name.to_string();
                if let Some(sid) = data["session_id"].as_str() {
                    self.status_message = format!("Loaded session {} ({})", sid, display_name);
                } else {
                    self.status_message = format!("Session loaded as {}", display_name);
                }
                self.file_dialog_mode = FileDialogMode::AttachFile;
                self.show_file_dialog = false;
                return;
            }

            match std::fs::read_to_string(&path) {
                Ok(content) => {
                    let display_path = path.display().to_string();
                    self.messages.push(ChatMessage::file_content(display_path, content));
                    self.set_auto_scroll();
                    self.status_message = format!("Loaded: {}", name);
                }
                Err(e) => {
                    self.status_message = format!("Failed to load {}: {}", name, e);
                }
            }
        }
        self.show_file_dialog = false;
    }

    /// Moves the file-dialog selection up one entry (clamped at the top)
    /// and keeps it in view. Shared by the Up key and the mouse wheel.
    fn file_dialog_select_prev(&mut self) {
        if !self.file_dialog_entries.is_empty() {
            self.file_dialog_selection = self.file_dialog_selection.saturating_sub(1);
            self.adjust_scroll();
        }
    }

    /// Moves the file-dialog selection down one entry (clamped at the
    /// bottom) and keeps it in view. Shared by the Down key and the
    /// mouse wheel.
    fn file_dialog_select_next(&mut self) {
        let max = self.file_dialog_entries.len();
        if max > 0 && self.file_dialog_selection < max - 1 {
            self.file_dialog_selection += 1;
            self.adjust_scroll();
        }
    }

    /// Move the file-dialog selection by a signed amount, clamped to
    /// the list, and keep it visible. Used by PageUp/PageDown.
    fn file_dialog_select_by(&mut self, delta: i64) {
        if self.file_dialog_entries.is_empty() {
            return;
        }
        let last = self.file_dialog_entries.len() as i64 - 1;
        self.file_dialog_selection =
            (self.file_dialog_selection as i64 + delta).clamp(0, last) as usize;
        self.adjust_scroll();
    }

    /// Jump to the first or last file-dialog entry.
    fn file_dialog_select_edge(&mut self, last: bool) {
        if self.file_dialog_entries.is_empty() {
            return;
        }
        self.file_dialog_selection = if last {
            self.file_dialog_entries.len() - 1
        } else {
            0
        };
        self.adjust_scroll();
    }

    fn handle_file_dialog_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.show_file_dialog = false;
            }
            KeyCode::Tab => {
                self.file_dialog_focus = match self.file_dialog_focus {
                    FileDialogFocus::List => FileDialogFocus::Open,
                    FileDialogFocus::Open => FileDialogFocus::Cancel,
                    FileDialogFocus::Cancel => FileDialogFocus::List,
                };
            }
            KeyCode::Left => {
                if self.file_dialog_focus == FileDialogFocus::Open {
                    self.file_dialog_focus = FileDialogFocus::Cancel;
                }
            }
            KeyCode::Right => {
                if self.file_dialog_focus == FileDialogFocus::Cancel {
                    self.file_dialog_focus = FileDialogFocus::Open;
                }
            }
            KeyCode::Up => {
                if self.file_dialog_focus == FileDialogFocus::List {
                    self.file_dialog_select_prev();
                }
            }
            KeyCode::Down => {
                if self.file_dialog_focus == FileDialogFocus::List {
                    self.file_dialog_select_next();
                }
            }
            KeyCode::PageUp => {
                if self.file_dialog_focus == FileDialogFocus::List {
                    self.file_dialog_select_by(-(crate::ui::FILE_LIST_MAX_VISIBLE as i64));
                }
            }
            KeyCode::PageDown => {
                if self.file_dialog_focus == FileDialogFocus::List {
                    self.file_dialog_select_by(crate::ui::FILE_LIST_MAX_VISIBLE as i64);
                }
            }
            KeyCode::Home => {
                if self.file_dialog_focus == FileDialogFocus::List {
                    self.file_dialog_select_edge(false);
                }
            }
            KeyCode::End => {
                if self.file_dialog_focus == FileDialogFocus::List {
                    self.file_dialog_select_edge(true);
                }
            }
            KeyCode::Enter => match self.file_dialog_focus {
                FileDialogFocus::List => {
                    if !self.file_dialog_entries.is_empty() {
                        let is_dir = self
                            .file_dialog_entries
                            .get(self.file_dialog_selection)
                            .map(|(_, d)| *d)
                            .unwrap_or(false);
                        if is_dir {
                            let name = self
                                .file_dialog_entries
                                .get(self.file_dialog_selection)
                                .map(|(n, _)| n.clone())
                                .unwrap_or_default();
                            self.navigate_into(&name);
                        } else {
                            self.file_dialog_focus = FileDialogFocus::Open;
                        }
                    }
                }
                FileDialogFocus::Open => self.open_selected_file(),
                FileDialogFocus::Cancel => self.show_file_dialog = false,
            },
            _ => {}
        }
    }

    fn adjust_scroll(&mut self) {
        let visible = crate::ui::FILE_LIST_MAX_VISIBLE;
        if self.file_dialog_selection < self.file_dialog_scroll {
            self.file_dialog_scroll = self.file_dialog_selection;
        }
        if self.file_dialog_selection >= self.file_dialog_scroll + visible {
            self.file_dialog_scroll = self.file_dialog_selection - visible + 1;
        }
    }

    /// Pressed-look flag for button `idx` of a `FileActionDialog`: true
    /// only while that button is the one held down AND the mouse is
    /// still hovering it — dragging off un-highlights (the release
    /// position alone decides the action).
    pub fn dialog_button_pressed(
        &self,
        dlg: &FileActionDialog,
        area: Rect,
        idx: usize,
        id: PressedButton,
    ) -> bool {
        self.pressed_button == Some(id)
            && dlg.hit_test(self.mouse_pos.0, self.mouse_pos.1, area) == DialogHit::Button(idx)
    }

    /// Builds the FileActionDialog for the current file dialog state.
    /// Shared by rendering (main.rs) and mouse hit testing so the two
    /// always describe the same layout.
    pub fn build_file_action_dialog(&self, area: Rect) -> FileActionDialog {
        let is_load_session = self.file_dialog_mode == FileDialogMode::LoadSession;
        let title = if is_load_session {
            "Load Session"
        } else {
            "Load File"
        };
        let mut d = FileActionDialog::new(title);

        // Show the current directory, truncated from the left if too long.
        let (dialog_w, _) = FileActionDialog::dialog_size(area);
        let max_path_chars = dialog_w.saturating_sub(2) as usize;
        let path_display = self.file_dialog_path.display().to_string();
        let path_len = path_display.chars().count();
        let path_str = if path_len > max_path_chars && max_path_chars > 3 {
            let tail: String = path_display
                .chars()
                .skip(path_len - (max_path_chars - 3))
                .collect();
            format!("...{}", tail)
        } else {
            path_display
        };
        d.add_label_colored(&path_str, self.theme.path_fg);

        d.add_file_list(
            self.file_dialog_entries.clone(),
            self.file_dialog_selection,
            self.file_dialog_scroll,
            self.file_dialog_focus == FileDialogFocus::List,
        );

        // Buttons render right-aligned in insertion order: [ Cancel ]  [ Load/Open ]
        d.add_button("Cancel", self.file_dialog_focus == FileDialogFocus::Cancel);
        let open_label = if is_load_session { "Load" } else { "Open" };
        d.add_button(open_label, self.file_dialog_focus == FileDialogFocus::Open);
        // Pressed look: held down AND still under the pointer.
        d.set_button_pressed(
            0,
            self.dialog_button_pressed(&d, area, 0, PressedButton::FileDialogButton(0)),
        );
        d.set_button_pressed(
            1,
            self.dialog_button_pressed(&d, area, 1, PressedButton::FileDialogButton(1)),
        );
        d
    }

    fn handle_file_dialog_click(
        &mut self,
        col: u16,
        row: u16,
        width: u16,
        height: u16,
        phase: ClickPhase,
    ) {
        let area = Rect::new(0, 0, width, height);
        let dlg = self.build_file_action_dialog(area);
        match dlg.hit_test(col, row, area) {
            DialogHit::Outside => {
                if phase == ClickPhase::Press {
                    self.show_file_dialog = false;
                }
            }
            DialogHit::FileListItem(idx) => {
                if phase == ClickPhase::Press {
                    self.file_dialog_selection = idx;
                    self.file_dialog_focus = FileDialogFocus::List;
                }
            }
            DialogHit::Button(bi) => {
                let pressed_id = PressedButton::FileDialogButton(bi);
                if phase == ClickPhase::Press {
                    // Press: focus + pressed highlight; the action waits
                    // for mouse-up on the same button.
                    self.file_dialog_focus = if bi == 0 {
                        FileDialogFocus::Cancel
                    } else {
                        FileDialogFocus::Open
                    };
                    self.pressed_button = Some(pressed_id);
                } else if self.pressed_button == Some(pressed_id) {
                    if bi == 0 {
                        self.show_file_dialog = false;
                    } else {
                        self.file_dialog_focus = FileDialogFocus::Open;
                        self.open_selected_file();
                    }
                }
            }
            _ => {}
        }
    }

    // ─── Theme selection dialog (Edit → Theme...) ───────────────────

    /// Opens the theme dialog: snapshots the current theme (the restore
    /// target for Cancel) and lists `<name>.theme` files from the
    /// config directory.
    fn open_theme_dialog(&mut self) {
        self.theme_backup = self.theme.clone();
        self.theme_preview_active = false;
        self.theme_dialog_selection = 0;
        self.theme_dialog_scroll = 0;
        self.theme_dialog_focus = ThemeDialogFocus::List;
        self.theme_dialog_files.clear();
        if let Some(dir) = crate::config::conf_dir() {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                let mut names: Vec<String> = entries
                    .flatten()
                    .filter_map(|e| {
                        let name = e.file_name().to_string_lossy().to_string();
                        if name.ends_with(".theme") {
                            Some(name)
                        } else {
                            None
                        }
                    })
                    .collect();
                names.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
                self.theme_dialog_files = names;
            }
        }
        self.show_theme_dialog = true;
    }

    /// Closes the theme dialog, restoring the pre-dialog theme when a
    /// preview is active (Cancel semantics).
    fn close_theme_dialog(&mut self, restore: bool) {
        if restore && self.theme_preview_active {
            self.theme = self.theme_backup.clone();
        }
        self.theme_preview_active = false;
        self.show_theme_dialog = false;
    }

    /// The `.theme` file name currently highlighted in the list.
    fn selected_theme_file(&self) -> Option<String> {
        self.theme_dialog_files.get(self.theme_dialog_selection).cloned()
    }

    /// Applies the selected theme file to the app — preview only. The
    /// change becomes permanent via [`Self::commit_theme_selection`],
    /// and is undone via [`Self::close_theme_dialog`] with restore.
    fn preview_theme(&mut self) {
        let Some(name) = self.selected_theme_file() else {
            return;
        };
        let Some(dir) = crate::config::conf_dir() else {
            return;
        };
        if let Some(theme) = Theme::from_file(&dir.join(&name)) {
            self.theme = theme;
            self.theme_preview_active = true;
            self.status_message =
                format!("Previewing theme: {}", name.strip_suffix(".theme").unwrap_or(&name));
        } else {
            self.status_message = format!("Failed to read theme file: {}", name);
        }
    }

    /// Makes the selected theme permanent: persists `theme = <name>` in
    /// rustama.conf and keeps the (possibly previewed) theme applied.
    fn commit_theme_selection(&mut self) {
        let Some(name) = self.selected_theme_file() else {
            self.close_theme_dialog(true);
            return;
        };
        // Make sure the selected theme is the one applied (Load without
        // a prior Preview).
        let Some(dir) = crate::config::conf_dir() else {
            self.close_theme_dialog(true);
            return;
        };
        if let Some(theme) = Theme::from_file(&dir.join(&name)) {
            self.theme = theme;
        }
        let stem = name.strip_suffix(".theme").unwrap_or(&name).to_string();
        match Config::set_conf_value("theme", &stem) {
            Ok(()) => self.status_message = format!("Theme set to {}", stem),
            Err(e) => self.status_message = format!("Theme applied, but saving failed: {}", e),
        }
        self.theme_preview_active = false;
        self.show_theme_dialog = false;
    }

    /// Reverts to the built-in default theme: applies it and persists
    /// `theme = default` in rustama.conf (no matching `.theme` file,
    /// so [`Theme::selected`] falls back to the hardcoded default).
    fn reset_theme_to_default(&mut self) {
        self.theme = Theme::default();
        self.theme_preview_active = false;
        match Config::set_conf_value("theme", "default") {
            Ok(()) => self.status_message = "Theme set to default".to_string(),
            Err(e) => self.status_message = format!("Theme reset, but saving failed: {}", e),
        }
        self.show_theme_dialog = false;
    }

    fn theme_dialog_select_prev(&mut self) {
        self.theme_dialog_selection = self.theme_dialog_selection.saturating_sub(1);
        self.theme_dialog_adjust_scroll();
    }

    fn theme_dialog_select_next(&mut self) {
        if !self.theme_dialog_files.is_empty()
            && self.theme_dialog_selection + 1 < self.theme_dialog_files.len()
        {
            self.theme_dialog_selection += 1;
        }
        self.theme_dialog_adjust_scroll();
    }

    fn theme_dialog_adjust_scroll(&mut self) {
        let visible = crate::ui::FILE_LIST_MAX_VISIBLE;
        if self.theme_dialog_selection < self.theme_dialog_scroll {
            self.theme_dialog_scroll = self.theme_dialog_selection;
        }
        if self.theme_dialog_selection >= self.theme_dialog_scroll + visible {
            self.theme_dialog_scroll = self.theme_dialog_selection - visible + 1;
        }
    }

    fn handle_theme_dialog_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.close_theme_dialog(true),
            KeyCode::Tab => {
                self.theme_dialog_focus = match self.theme_dialog_focus {
                    ThemeDialogFocus::List => ThemeDialogFocus::Preview,
                    ThemeDialogFocus::Preview => ThemeDialogFocus::Load,
                    ThemeDialogFocus::Load => ThemeDialogFocus::Default,
                    ThemeDialogFocus::Default => ThemeDialogFocus::Cancel,
                    ThemeDialogFocus::Cancel => ThemeDialogFocus::List,
                };
            }
            KeyCode::Left => match self.theme_dialog_focus {
                ThemeDialogFocus::Load => self.theme_dialog_focus = ThemeDialogFocus::Preview,
                ThemeDialogFocus::Default => self.theme_dialog_focus = ThemeDialogFocus::Load,
                ThemeDialogFocus::Cancel => self.theme_dialog_focus = ThemeDialogFocus::Default,
                _ => {}
            },
            KeyCode::Right => match self.theme_dialog_focus {
                ThemeDialogFocus::Preview => self.theme_dialog_focus = ThemeDialogFocus::Load,
                ThemeDialogFocus::Load => self.theme_dialog_focus = ThemeDialogFocus::Default,
                ThemeDialogFocus::Default => self.theme_dialog_focus = ThemeDialogFocus::Cancel,
                _ => {}
            },
            KeyCode::Up => {
                if self.theme_dialog_focus == ThemeDialogFocus::List {
                    self.theme_dialog_select_prev();
                }
            }
            KeyCode::Down => {
                if self.theme_dialog_focus == ThemeDialogFocus::List {
                    self.theme_dialog_select_next();
                }
            }
            KeyCode::Char('p') | KeyCode::Char('P') => self.preview_theme(),
            KeyCode::Enter => match self.theme_dialog_focus {
                ThemeDialogFocus::List => {
                    if self.selected_theme_file().is_some() {
                        self.theme_dialog_focus = ThemeDialogFocus::Preview;
                    }
                }
                ThemeDialogFocus::Preview => self.preview_theme(),
                ThemeDialogFocus::Load => self.commit_theme_selection(),
                ThemeDialogFocus::Default => self.reset_theme_to_default(),
                ThemeDialogFocus::Cancel => self.close_theme_dialog(true),
            },
            _ => {}
        }
    }

    /// Builds the theme-selection dialog (shared by rendering in
    /// main.rs and the mouse hit test so the two always agree).
    /// Buttons in display order: Cancel / Preview / Load.
    pub fn build_theme_dialog(&self, _area: Rect) -> FileActionDialog {
        let mut d = FileActionDialog::new("Select Theme");
        let dir_str = crate::config::conf_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(config dir not found)".to_string());
        d.add_label_colored(&dir_str, self.theme.path_fg);
        d.add_file_list(
            self.theme_dialog_files
                .iter()
                .map(|n| (n.clone(), false))
                .collect(),
            self.theme_dialog_selection,
            self.theme_dialog_scroll,
            self.theme_dialog_focus == ThemeDialogFocus::List,
        );
        d.add_button(
            "Cancel",
            self.theme_dialog_focus == ThemeDialogFocus::Cancel,
        );
        d.add_button(
            "Preview",
            self.theme_dialog_focus == ThemeDialogFocus::Preview,
        );
        d.add_button("Load", self.theme_dialog_focus == ThemeDialogFocus::Load);
        d.add_button(
            "Default",
            self.theme_dialog_focus == ThemeDialogFocus::Default,
        );
        // Pressed look: held down AND still under the pointer.
        for (i, id) in [
            PressedButton::ThemeDialogButton(0),
            PressedButton::ThemeDialogButton(1),
            PressedButton::ThemeDialogButton(2),
            PressedButton::ThemeDialogButton(3),
        ]
        .into_iter()
        .enumerate()
        {
            d.set_button_pressed(i, self.dialog_button_pressed(&d, _area, i, id));
        }
        d
    }

    fn handle_theme_dialog_click(
        &mut self,
        col: u16,
        row: u16,
        width: u16,
        height: u16,
        phase: ClickPhase,
    ) {
        let area = Rect::new(0, 0, width, height);
        let dlg = self.build_theme_dialog(area);
        match dlg.hit_test(col, row, area) {
            DialogHit::Outside => {
                if phase == ClickPhase::Press {
                    self.close_theme_dialog(true)
                }
            }
            DialogHit::FileListItem(idx) => {
                if phase == ClickPhase::Press {
                    self.theme_dialog_selection = idx;
                    self.theme_dialog_focus = ThemeDialogFocus::List;
                }
            }
            DialogHit::Button(bi) => {
                let pressed_id = PressedButton::ThemeDialogButton(bi);
                if phase == ClickPhase::Press {
                    // Press: focus + pressed highlight; the action waits
                    // for mouse-up on the same button. Buttons in display
                    // order: Cancel / Preview / Load / Default.
                    self.theme_dialog_focus = match bi {
                        0 => ThemeDialogFocus::Cancel,
                        1 => ThemeDialogFocus::Preview,
                        2 => ThemeDialogFocus::Load,
                        _ => ThemeDialogFocus::Default,
                    };
                    self.pressed_button = Some(pressed_id);
                } else if self.pressed_button == Some(pressed_id) {
                    match bi {
                        0 => self.close_theme_dialog(true),
                        1 => self.preview_theme(),
                        2 => self.commit_theme_selection(),
                        _ => self.reset_theme_to_default(),
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_slash_command(&mut self, input: &str) -> Option<String> {
        if !input.starts_with('/') {
            return None;
        }
        let parts: Vec<&str> = input[1..].splitn(2, ' ').collect();
        let cmd = parts[0];
        let arg = parts.get(1).map(|s| s.trim()).filter(|s| !s.is_empty());
        match cmd {
            "help" => Some(self.slash_help()),
            "model" => Some(self.slash_model(arg)),
            "use" => Some(self.slash_use(arg)),
            "list" => Some(self.slash_list()),
            "tools" => Some(self.slash_tools()),
            "config" => Some(self.slash_config()),
            "log" => Some(self.slash_log()),
            "maxrounds" => Some(match arg {
                Some(n) => match n.parse::<usize>() {
                    Ok(v) if v > 0 => {
                        self.max_tool_rounds = v;
                        format!("Max tool rounds set to {}", v)
                    }
                    Ok(_) => "Value must be at least 1".to_string(),
                    Err(_) => "Usage: /maxrounds <number>".to_string(),
                },
                None => format!(
                    "Current max tool rounds: {} (usage: /maxrounds <number>)",
                    self.max_tool_rounds
                ),
            }),
            "temp" => Some(match arg {
                Some(n) => match n.parse::<f64>() {
                    Ok(v) if (0.0..=2.0).contains(&v) => {
                        self.params.temperature = v;
                        format!("Temperature set to {}", v)
                    }
                    Ok(_) => "Value must be between 0.0 and 2.0".to_string(),
                    Err(_) => "Usage: /temp <number>".to_string(),
                },
                None => format!(
                    "Current temperature: {} (usage: /temp <number>)",
                    self.params.temperature
                ),
            }),
            "topp" => Some(match arg {
                Some(n) => match n.parse::<f64>() {
                    Ok(v) if (0.0..=1.0).contains(&v) => {
                        self.params.top_p = v;
                        format!("Top_p set to {}", v)
                    }
                    Ok(_) => "Value must be between 0.0 and 1.0".to_string(),
                    Err(_) => "Usage: /topp <number>".to_string(),
                },
                None => format!(
                    "Current top_p: {} (usage: /topp <number>)",
                    self.params.top_p
                ),
            }),
            "topk" => Some(match arg {
                Some(n) => match n.parse::<u32>() {
                    Ok(v) if (1..=100).contains(&v) => {
                        self.params.top_k = v;
                        format!("Top_k set to {}", v)
                    }
                    Ok(_) => "Value must be between 1 and 100".to_string(),
                    Err(_) => "Usage: /topk <number>".to_string(),
                },
                None => format!(
                    "Current top_k: {} (usage: /topk <number>)",
                    self.params.top_k
                ),
            }),
            "fpen" => Some(match arg {
                Some(n) => match n.parse::<f64>() {
                    Ok(v) if (-2.0..=2.0).contains(&v) => {
                        self.params.frequency_penalty = v;
                        format!("Frequency penalty set to {}", v)
                    }
                    Ok(_) => "Value must be between -2.0 and 2.0".to_string(),
                    Err(_) => "Usage: /fpen <number>".to_string(),
                },
                None => format!(
                    "Current frequency_penalty: {} (usage: /fpen <number>)",
                    self.params.frequency_penalty
                ),
            }),
            "ppen" => Some(match arg {
                Some(n) => match n.parse::<f64>() {
                    Ok(v) if (-2.0..=2.0).contains(&v) => {
                        self.params.presence_penalty = v;
                        format!("Presence penalty set to {}", v)
                    }
                    Ok(_) => "Value must be between -2.0 and 2.0".to_string(),
                    Err(_) => "Usage: /ppen <number>".to_string(),
                },
                None => format!(
                    "Current presence_penalty: {} (usage: /ppen <number>)",
                    self.params.presence_penalty
                ),
            }),
            "effort" => Some(match arg {
                Some(level) => {
                    let before = self.params.reasoning_effort_display();
                    self.params.apply_effort_arg(level);
                    if self.params.reasoning_effort_display() != before {
                        match &self.params.reasoning_effort {
                            Some(e) => format!("Reasoning effort set to {}", e),
                            None => "Reasoning effort cleared".to_string(),
                        }
                    } else {
                        format!(
                            "Invalid effort '{}'. Use low, medium, high, on, off, none, or a no/once prefix in front (e.g. /effort once high).",
                            level
                        )
                    }
                }
                None => {
                    let cur = self.params.reasoning_effort_display();
                    format!(
                        "Current reasoning_effort: {} (usage: /effort <low|medium|high|on|off|none|no|once> [value])",
                        if cur.is_empty() { "(unset)".to_string() } else { cur }
                    )
                }
            }),
            "maxtokens" => Some(match arg {
                Some(n) => {
                    let before = self.params.max_output_tokens;
                    self.params.apply_key("max_output_tokens", n);
                    if self.params.max_output_tokens != before {
                        match self.params.max_output_tokens {
                            Some(v) => format!("Max output tokens set to {}", v),
                            None => "Max output tokens cleared (provider default)".to_string(),
                        }
                    } else {
                        "Usage: /maxtokens <number> or /maxtokens off".to_string()
                    }
                }
                None => format!(
                    "Current max_output_tokens: {} (usage: /maxtokens <number> or /maxtokens off)",
                    self.params
                        .max_output_tokens
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "(unset)".to_string())
                ),
            }),
            "seed" => Some(match arg {
                Some(n) => {
                    let before = self.params.seed;
                    self.params.apply_key("seed", n);
                    if self.params.seed != before {
                        match self.params.seed {
                            Some(v) => format!("Seed set to {}", v),
                            None => "Seed cleared".to_string(),
                        }
                    } else {
                        "Usage: /seed <number> or /seed off".to_string()
                    }
                }
                None => format!(
                    "Current seed: {} (usage: /seed <number> or /seed off)",
                    self.params
                        .seed
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "(unset)".to_string())
                ),
            }),
            "ctx" | "context" => Some(self.slash_ctx(arg)),
            "proxy" => Some(match arg {
                Some("off") | Some("none") | Some("") => {
                    self.proxy = None;
                    let _ = self.save_config();
                    "Proxy disabled".to_string()
                }
                Some(url) => {
                    self.proxy = Some(url.to_string());
                    let _ = self.save_config();
                    format!("Proxy set to {}", url)
                }
                None => match &self.proxy {
                    Some(url) => {
                        format!("Current proxy: {} (usage: /proxy <url> or /proxy off)", url)
                    }
                    None => "No proxy set (usage: /proxy <url> or /proxy off)".to_string(),
                },
            }),
            "status" => Some(self.slash_status()),
            "usage" | "cost" | "price" => Some(self.slash_usage()),
            "system" => Some(self.slash_system()),
            "setsystem" => Some(self.slash_setsystem(arg)),
            "session" => Some(match arg {
                Some("new") => {
                    self.new_session();
                    "Started new session (previous session autosaved)".to_string()
                }
                Some("save") => match self.save_session() {
                    Ok(()) => format!("Session {} saved", self.session_name),
                    Err(e) => format!("Save failed: {}", e),
                },
                Some(rename_arg) if rename_arg.starts_with("rename ") => {
                    let new_name = rename_arg[7..].trim();
                    if new_name.is_empty() {
                        "Usage: /session rename <name>".to_string()
                    } else if new_name.contains('/')
                        || new_name.contains('\\')
                        || new_name.contains("..")
                    {
                        "Invalid session name: no path separators or '..' allowed".to_string()
                    } else {
                        self.session_name = new_name.to_string();
                        format!("Session renamed to {}", new_name)
                    }
                }
                Some(load_arg) => match self.load_session(load_arg) {
                    Ok(()) => format!("Loaded session {}", load_arg),
                    Err(e) => format!("Load failed: {}", e),
                },
                _ => "Usage: /session new | /session save | /session rename <name> | /session load <name>"
                    .to_string(),
            }),
            "workspace" => Some(self.slash_workspace(arg)),
            "lsp" => Some(self.slash_lsp(arg)),
            "edit" => {
                // Same as F4: toggle context edit mode.
                self.toggle_edit_mode();
                Some(String::new())
            }
            "justify" => {
                self.justify = !self.justify;
                Some(
                    if self.justify {
                        "Justify: ON"
                    } else {
                        "Justify: OFF"
                    }
                    .to_string(),
                )
            }
            "quit" | "q" | "exit" => {
                self.open_quit_confirm();
                Some(String::new())
            }
            _ => Some(format!(
                "Unknown command: /{}. Type /help for available commands.",
                cmd
            )),
        }
    }

    fn slash_help(&self) -> String {
        let commands = [
            ("/help", "Show this help message"),
            ("/model", "Show current model's config"),
            ("/model <name>", "Set model"),
            ("/use <name>", "Set model (no arg opens dialog)"),
            ("/list", "List available models"),
            ("/tools", "List agentic tools"),
            ("/config", "Show configuration and model defaults"),
            ("/system", "Show current system prompt"),
            ("/setsystem <text>", "Set system prompt (no arg clears)"),
            ("/log", "Toggle logging on/off"),
            ("/maxrounds <n>", "Max agentic tool rounds (default: 100)"),
            ("/temp <n>", "Temperature 0.0-2.0 (default: 1.0)"),
            ("/topp <n>", "Top_p 0.0-1.0 (default: 0.9)"),
            ("/topk <n>", "Top_k 1-100 (default: 40)"),
            ("/fpen <n>", "Frequency penalty -2.0-2.0 (default: 0.0)"),
            ("/ppen <n>", "Presence penalty -2.0-2.0 (default: 0.0)"),
            (
                "/effort <level>",
                "Reasoning effort low/medium/high/on/off",
            ),
            ("/maxtokens <n>", "Max output tokens (or /maxtokens off)"),
            ("/seed <n>", "Sampling seed (or /seed off)"),
            ("/ctx <n>", "Context window / num_ctx (auto | off)"),
            ("/proxy <url>", "Set HTTP proxy (e.g. http://proxy:8080)"),
            ("/proxy off", "Disable proxy"),
            ("/session new", "Start a new session (autosaves current)"),
            ("/session save", "Save current session"),
            ("/session rename <name>", "Rename current session"),
            ("/session load <name>", "Load a session by name"),
            ("/workspace <dir>", "LSP workspace root (restarts rust-analyzer)"),
            ("/lsp [on|off|status]", "Show or control the rust-analyzer LSP server"),
            ("/edit", "Edit/remove context messages (same as F4)"),
            ("/justify", "Toggle paragraph justification"),
            ("/status", "Show app status"),
            ("/usage", "Session token usage & cost estimate"),
            ("/quit", "Exit the app"),
            ("/q", "Exit the app"),
            ("/exit", "Exit the app"),
        ];
        let mut out = String::from("Available commands:\n");
        for (name, desc) in &commands {
            out.push_str(&format!("  {:<18} {}\n", name, desc));
        }
        out
    }

    /// `/ctx` shows or sets the Ollama context window (`options.num_ctx`).
    ///
    /// - `/ctx` → show the effective value (explicit or auto-detected).
    /// - `/ctx <n>` → set an explicit context window (persisted via config).
    /// - `/ctx off` → clear the explicit value (back to auto-detect/default).
    /// - `/ctx auto` → re-query Ollama `/api/show` for the model's native
    ///   context window and use it.
    fn slash_ctx(&mut self, arg: Option<&str>) -> String {
        let is_cloud = self.cloud_models.iter().any(|m| m.name == self.model_name);
        match arg {
            Some("auto") | Some("detect") => {
                if is_cloud {
                    "Context window is managed by the cloud provider — not applicable.".to_string()
                } else {
                    self.ollama_ctx_length = None;
                    self.fetch_ctx_async(self.model_name.clone());
                    "Querying Ollama for the model's context window…".to_string()
                }
            }
            Some("off") | Some("none") | Some("") => {
                self.params.num_ctx = None;
                let _ = self.save_config();
                "num_ctx cleared (auto-detected or Ollama default will be used)".to_string()
            }
            Some(n) => match n.parse::<u32>() {
                Ok(v) if v > 0 => {
                    self.params.num_ctx = Some(v);
                    let _ = self.save_config();
                    format!("num_ctx set to {} tokens", v)
                }
                _ => "Usage: /ctx <number> or /ctx auto | off".to_string(),
            },
            None => {
                let explicit = self.params.num_ctx;
                let effective = explicit.or_else(|| {
                    if is_cloud {
                        None
                    } else {
                        self.ollama_ctx_length
                    }
                });
                match effective {
                    Some(v) => {
                        let tag = if explicit.is_some() {
                            "explicit"
                        } else {
                            "auto-detected"
                        };
                        format!(
                            "Context window: {} tokens ({}) (usage: /ctx <n> | auto | off)",
                            v, tag
                        )
                    }
                    None => {
                        if is_cloud {
                            "Context window is managed by the cloud provider.".to_string()
                        } else {
                            format!(
                                "Context window: unknown (use /ctx auto or /ctx <n>)"
                            )
                        }
                    }
                }
            }
        }
    }

    /// `/model <name>` switches the model; `/model` with no argument shows
    /// the current model's configuration from the models*conf files.
    fn slash_model(&mut self, arg: Option<&str>) -> String {
        match arg {
            Some(name) => self.set_model(name),
            None => self.slash_model_info(),
        }
    }

    /// `/use` is the classic alias: with a name it switches, without one it
    /// opens the model picker dialog.
    fn slash_use(&mut self, arg: Option<&str>) -> String {
        match arg {
            Some(name) => self.set_model(name),
            None => {
                let total = self.available_models.len() + self.cloud_models.len();
                if total == 0 {
                    "No models loaded yet. Wait a moment or check Ollama connection.".to_string()
                } else {
                    self.show_model_dialog = true;
                    self.model_dialog_focus = ModelDialogFocus::List;
                    self.model_dialog_selection = self
                        .model_dialog_entries()
                        .iter()
                        .position(|(m, _)| m == &self.model_name)
                        .unwrap_or(0);
                    format!(
                        "Current model: {}. Select a new one in the dialog.",
                        self.model_name
                    )
                }
            }
        }
    }

    fn set_model(&mut self, name: &str) -> String {
        if self.available_models.iter().any(|m| m == name) {
            self.model_name = name.to_string();
            self.apply_model_params();
            self.ollama_ctx_length = None;
            self.fetch_ctx_async(self.model_name.clone());
            format!("Model set to: {}", name)
        } else if self.cloud_models.iter().any(|m| m.name == name) {
            self.model_name = name.to_string();
            self.apply_model_params();
            format!("Model set to: {} (cloud)", name)
        } else {
            let mut all: Vec<&str> =
                self.available_models.iter().map(|s| s.as_str()).collect();
            for m in &self.cloud_models {
                all.push(&m.name);
            }
            format!(
                "Model '{}' not found. Available: {}",
                name,
                if all.is_empty() {
                    "none loaded yet".to_string()
                } else {
                    all.join(", ")
                }
            )
        }
    }

    /// `/model` with no argument: the current model's config as stored in
    /// `models_ollama.conf` / `models_cloud.conf` (re-read from disk), plus
    /// the effective session parameters.
    fn slash_model_info(&self) -> String {
        let files = read_models_conf_files();
        let store = files
            .as_ref()
            .and_then(|f| f.ollama.clone())
            .unwrap_or_else(|| self.model_params_store.clone());
        let cloud_models = files
            .as_ref()
            .and_then(|f| f.cloud_models.clone())
            .unwrap_or_else(|| self.cloud_models.clone());
        self.render_model_info(&store, &cloud_models)
    }

    fn render_model_info(&self, store: &ModelParamsStore, cloud_models: &[CloudModel]) -> String {
        let mut out = format!("Current model: {}", self.model_name);
        if let Some(cm) = cloud_models.iter().find(|m| m.name == self.model_name) {
            out.push_str(" [cloud]\n");
            out.push_str(&format!(
                "  api_url   = {}\n  api_model = {}\n",
                cm.api_url, cm.api_model
            ));
            if let Some(s) = cm.pricing.short_summary() {
                out.push_str(&format!("  pricing   = {s}\n"));
            }
            out.push_str("\nFrom models_cloud.conf:\n");
            out.push_str(&format_model_params_lines(&cm.params, 2));
        } else {
            out.push_str(" [ollama]\n");
            let section = if store.per_model.contains_key(&self.model_name) {
                format!("[{}]", self.model_name)
            } else {
                "[default]".to_string()
            };
            out.push_str(&format!("\nFrom models_ollama.conf {section}:\n"));
            out.push_str(&format_model_params_lines(&store.params_for(&self.model_name), 2));
        }
        out.push_str("\nEffective this session (slash-command overrides applied):\n");
        out.push_str(&format_model_params_lines(&self.params, 2));
        out
    }

    fn slash_list(&self) -> String {
        let ollama_count = self.available_models.len();
        let cloud_count = self.cloud_models.len();

        if ollama_count == 0 && cloud_count == 0 {
            "No models loaded yet. Wait a moment or check Ollama connection.".to_string()
        } else {
            let mut out = String::new();

            if ollama_count > 0 {
                out.push_str(&format!("Ollama models ({}):\n", ollama_count));
                for m in &self.available_models {
                    let marker = if *m == self.model_name { " *" } else { "" };
                    out.push_str(&format!("  {}{}\n", m, marker));
                }
            }

            if cloud_count > 0 {
                if ollama_count > 0 {
                    out.push('\n');
                }
                out.push_str(&format!("Cloud models ({}):\n", cloud_count));
                for m in &self.cloud_models {
                    let marker = if m.name == self.model_name { " *" } else { "" };
                    out.push_str(&format!("  {} [cloud]{}\n", m.name, marker));
                }
            }

            out.push_str("\n* = current model");
            out
        }
    }

    fn slash_tools(&self) -> String {
        let tools = get_tool_definitions();
        let mut out = format!("Agentic tools ({}):\n\n", tools.len());
        for t in &tools {
            let name = t["function"]["name"].as_str().unwrap_or("?");
            let desc = t["function"]["description"].as_str().unwrap_or("");
            out.push_str(&format!("{}\n{}\n\n", name, desc));
        }
        out
    }

    fn slash_config(&self) -> String {
        let conf_path = find_conf_file()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(not found)".to_string());
        // Re-read the model-param files read-only so /config shows what is
        // on disk right now; missing files fall back to the startup values.
        let files = read_models_conf_files();
        self.render_config(&conf_path, files.as_ref())
    }

    /// Renders the `/config` summary: the main config, then the `[default]`
    /// sections of `models_ollama.conf` / `models_cloud.conf` (from the fresh
    /// read-only `files` snapshot when available), then the effective
    /// parameters of the current model.
    fn render_config(&self, conf_path: &str, files: Option<&ModelsConfFiles>) -> String {
        let (ollama_path, ollama_default) = match files {
            Some(f) => (
                f.ollama_path.display().to_string(),
                f.ollama
                    .as_ref()
                    .map(|s| s.default.clone())
                    .unwrap_or_else(|| self.model_params_store.default.clone()),
            ),
            None => (
                "(config dir not found)".to_string(),
                self.model_params_store.default.clone(),
            ),
        };
        let (cloud_path, cloud_default) = match files {
            Some(f) => (
                f.cloud_path.display().to_string(),
                f.cloud_default.clone(),
            ),
            None => ("(config dir not found)".to_string(), None),
        };

        let mut out = format!(
            "Config file: {conf_path}\n\n  ollama_url     = {}\n  model          = {}\n  save_path      = {}\n  mode           = {}\n  max_rounds     = {}\n  max_retries    = {}\n  timeout_secs   = {}\n  logging        = {}\n  logfile        = {}\n  justify        = {}\n",
            self.ollama_url,
            self.model_name,
            self.save_path,
            self.chat_mode.label(),
            self.max_tool_rounds,
            self.max_retries,
            self.timeout_secs,
            self.is_logging,
            self.log_file,
            self.justify,
        );

        out.push_str(&format!(
            "\nOllama model defaults ({ollama_path}):\n  [default]\n"
        ));
        out.push_str(&format_model_params_lines(&ollama_default, 4));

        out.push_str(&format!("\nCloud model defaults ({cloud_path}):\n"));
        match &cloud_default {
            Some((p, pricing)) => {
                out.push_str("  [default]\n");
                out.push_str(&format_model_params_lines(p, 4));
                if let Some(summary) = pricing.short_summary() {
                    out.push_str(&format!("    pricing        = {summary}\n"));
                }
            }
            None => out.push_str("  [default] (not set)\n"),
        }

        out.push_str(&format!(
            "\nEffective parameters for current model '{}' (session slash-command overrides applied):\n",
            self.model_name
        ));
        out.push_str(&format_model_params_lines(&self.params, 2));
        out
    }

    fn slash_log(&mut self) -> String {
        self.is_logging = !self.is_logging;
        if self.is_logging {
            format!("Logging enabled. Writing to: {}", self.log_file)
        } else {
            format!("Logging disabled. Last log file: {}", self.log_file)
        }
    }

    /// `/workspace` shows or sets the LSP workspace root.
    /// - `/workspace` → show the current root and server status.
    /// - `/workspace <dir>` → switch roots; restarts rust-analyzer there
    ///   (implicitly enables LSP for the session). Missing `Cargo.toml`
    ///   only warns — single-file analysis still works.
    /// - `/workspace off` → stop the LSP server.
    fn slash_workspace(&mut self, arg: Option<&str>) -> String {
        match arg {
            None => {
                let rust_status = match self.lsp.status_for("rust") {
                    crate::lsp::LspStatus::Running => {
                        let (e, w) = self.lsp.diagnostics_summary();
                        format!("running ({} errors, {} warnings cached)", e, w)
                    }
                    crate::lsp::LspStatus::Starting => "starting…".to_string(),
                    crate::lsp::LspStatus::Stopped => "stopped".to_string(),
                    crate::lsp::LspStatus::Failed(err) => format!("failed: {}", err),
                };
                let kt_status = match self.lsp.status_for("kotlin") {
                    crate::lsp::LspStatus::Running => {
                        let (e, w) = self.lsp.diagnostics_summary();
                        format!("running ({} errors, {} warnings cached)", e, w)
                    }
                    crate::lsp::LspStatus::Starting => "starting…".to_string(),
                    crate::lsp::LspStatus::Stopped => "stopped".to_string(),
                    crate::lsp::LspStatus::Failed(err) => format!("failed: {}", err),
                };
                let rust_root = self
                    .lsp
                    .root_for_path(Path::new("."))
                    .map_or("(not set)".to_string(), |r| {
                        if r.as_os_str().is_empty() {
                            "(not set)".to_string()
                        } else {
                            r.display().to_string()
                        }
                    });
                let kt_root = self
                    .lsp
                    .root_for_path(Path::new("src/main.kt"))
                    .map_or("(not set)".to_string(), |r| {
                        if r.as_os_str().is_empty() {
                            "(not set)".to_string()
                        } else {
                            r.display().to_string()
                        }
                    });
                format!(
                    "LSP workspace: {}\nLSP server:    {} ({})\nStatus:        {}\nKotlin LSP:    {}\nKotlin server: {} ({})\nKotlin status: {}",
                    rust_root,
                    self.lsp_server,
                    if self.lsp_enabled { "enabled" } else { "disabled" },
                    rust_status,
                    kt_root,
                    self.kotlin_lsp_server,
                    if self.kotlin_lsp_enabled { "enabled" } else { "disabled" },
                    kt_status
                )
            }
            Some("off") => {
                self.stop_lsp();
                self.lsp_enabled = false;
                "LSP: server stopped (re-enable with /workspace <dir>)".to_string()
            }
            Some(dir) => {
                let root = PathBuf::from(dir);
                if !root.is_dir() {
                    return format!("No such directory: {}", dir);
                }
                self.start_lsp(root.clone(), self.lsp_server.clone());
                if self.lsp.status_for("rust") == crate::lsp::LspStatus::Running {
                    format!("LSP workspace: {} (rust-analyzer running)", root.display())
                } else {
                    format!("LSP failed to start in {}: {}", root.display(), self.status_message)
                }
            }
        }
    }

    /// `/lsp` controls LSP servers (rust-analyzer for .rs, Kotlin LSP for .kt/.kts).
    /// - `/lsp` → show current server state (same as `/lsp status`).
    /// - `/lsp on` → start rust-analyzer in the configured/default workspace root.
    /// - `/lsp off` → stop rust-analyzer.
    /// - `/lsp status` → show server status (same as `/workspace`).
    /// Use `/kotlin-lsp on|off|status` for the Kotlin LSP server.
    fn slash_lsp(&mut self, arg: Option<&str>) -> String {
        let running = self.lsp.status_for("rust") == crate::lsp::LspStatus::Running;
        match arg {
            Some("on") => {
                if running {
                    let root = self
                        .lsp
                        .root_for_path(Path::new("."))
                        .map_or_else(|| "(unknown)".to_string(), |r| r.display().to_string());
                    return format!("LSP: already running (workspace: {root})");
                }
                let root = crate::lsp::resolve_workspace(&self.lsp_workspace, &self.save_path);
                self.start_lsp(root.clone(), self.lsp_server.clone());
                if self.lsp.status_for("rust") == crate::lsp::LspStatus::Running {
                    format!("LSP: on — rust-analyzer running ({})", root.display())
                } else {
                    format!("LSP failed to start: {}", self.status_message)
                }
            }
            Some("off") => {
                if !running
                    && self.lsp.status_for("rust") == crate::lsp::LspStatus::Stopped
                    && !self.lsp_enabled
                {
                    return "LSP: already off".to_string();
                }
                self.stop_lsp();
                self.lsp_enabled = false;
                "LSP: off — server stopped (re-enable with /lsp on)".to_string()
            }
            Some("status") => self.slash_workspace(None),
            None => self.slash_workspace(None),
            Some(other) => format!("Unknown /lsp argument '{}' — use: /lsp [on|off|status]", other),
        }
    }

    /// Latest context usage, preferring provider counts and falling back to
    /// local estimates when a streaming provider omits usage. The boolean is
    /// true when either component is estimated.
    fn context_usage(&self) -> (u64, bool) {
        let prompt_estimated = self.token_stats.prompt_tokens == 0 && self.last_prompt_estimate > 0;
        let response_estimated =
            self.token_stats.response_tokens == 0 && self.last_response_estimate > 0;
        let prompt = if prompt_estimated {
            self.last_prompt_estimate
        } else {
            self.token_stats.prompt_tokens
        };
        let response = if response_estimated {
            self.last_response_estimate
        } else {
            self.token_stats.response_tokens
        };
        (prompt + response, prompt_estimated || response_estimated)
    }

    /// Effective context window for the current model, preferring an explicit
    /// Ollama `num_ctx` override over the auto-detected native limit.
    fn effective_context_length(&self) -> Option<u32> {
        if self.cloud_models.iter().any(|m| m.name == self.model_name) {
            None
        } else {
            self.params.num_ctx.or(self.ollama_ctx_length)
        }
    }

    fn slash_status(&self) -> String {
        let model_count = self.available_models.len();
        let msg_count = self.messages.len();
        let tool_calls = self.tool_call_log.len();
        let (context_used, estimated) = self.context_usage();
        let estimate_note = if estimated { " (estimated)" } else { "" };
        let context = match self.effective_context_length() {
            Some(max) => format!(
                "{} / {} tokens ({:.0}%){}",
                context_used,
                max,
                context_used as f64 / max as f64 * 100.0,
                estimate_note
            ),
            None => format!("{} tokens{}", context_used, estimate_note),
        };
        let p = &self.params;
        format!(
            "Status:\n  Session ID:    {}\n  Session Name:  {}\n  Model:         {}\n  Messages:      {}\n  Context:       {}\n  Logging:       {}\n  Log file:      {}\n  Mode:          {}\n  Available:     {} model(s)\n  Tool calls:    {}\n  System prompt: {}\n  Temperature:   {}\n  Top_p:         {}\n  Top_k:         {}\n  Freq penalty:  {}\n  Pres penalty:  {}\n  Max tokens:    {}\n  Effort:        {}\n  Seed:          {}\n  Justify:       {}",
            self.session_id,
            self.session_name,
            self.model_name,
            msg_count,
            context,
            if self.is_logging { "ON" } else { "OFF" },
            self.log_file,
            self.chat_mode.label(),
            model_count,
            tool_calls,
            if self.system_prompt.is_empty() {
                "(none)".to_string()
            } else {
                format!("{} chars", self.system_prompt.len())
            },
            p.temperature,
            p.top_p,
            p.top_k,
            p.frequency_penalty,
            p.presence_penalty,
            p.max_output_tokens
                .map(|n| n.to_string())
                .unwrap_or_else(|| "(unset)".to_string()),
            p.reasoning_effort.as_deref().unwrap_or("(unset)"),
            p.seed
                .map(|n| n.to_string())
                .unwrap_or_else(|| "(unset)".to_string()),
            if self.justify { "ON" } else { "OFF" },
        )
    }

    /// "/status" line for usage & cost: session totals plus the
    /// estimated price when the current model has pricing configured.
    fn slash_usage(&self) -> String {
        let pricing_note = match self
            .cloud_models
            .iter()
            .find(|m| m.name == self.model_name)
        {
            Some(m) if m.pricing.is_configured() => {
                let p = &m.pricing;
                let fmt = |v: Option<f64>| {
                    v.map(|r| format!("${}/M", r))
                        .unwrap_or_else(|| "-".to_string())
                };
                format!(
                    "rates in/out/cached: {}/{}/{}",
                    fmt(p.input_per_mtok),
                    fmt(p.output_per_mtok),
                    fmt(p.cached_read_per_mtok)
                )
            }
            Some(_) => "cloud model, no pricing configured".to_string(),
            None => "local model (free)".to_string(),
        };
        format!(
            "Usage (session):\n  {}\n  Cost estimate: {}\n  Pricing:       {}",
            self.format_session_usage(),
            self.session_cost()
                .map(|c| format!("${:.4}", c))
                .unwrap_or_else(|| "n/a".to_string()),
            pricing_note,
        )
    }

    fn slash_system(&self) -> String {
        let prompt = match self.chat_mode {
            ChatMode::Chat => {
                return "Chat mode has no system prompt. Switch to Coder/Assistant via Edit → Workflow...".to_string();
            }
            ChatMode::Coder => &self.system_prompt,
            ChatMode::Assistant => &self.system_prompt_assistant,
        };
        if prompt.is_empty() {
            "No system prompt set. Use /setsystem <prompt> to set one.".to_string()
        } else {
            format!(
                "Current system prompt ({} mode):\n{}",
                self.chat_mode.label(),
                prompt
            )
        }
    }

    fn slash_setsystem(&mut self, arg: Option<&str>) -> String {
        let (key, current) = match self.chat_mode {
            ChatMode::Chat => {
                return "Chat mode has no system prompt. Switch to Coder/Assistant via Edit → Workflow...".to_string();
            }
            ChatMode::Coder => ("system_prompt_coder", &mut self.system_prompt),
            ChatMode::Assistant => ("system_prompt_assistant", &mut self.system_prompt_assistant),
        };
        match arg {
            Some(prompt) => {
                *current = prompt.to_string();
                match Config::set_system_prompt_key(key, prompt) {
                    Ok(_) => format!("System prompt set and saved: {}", prompt),
                    Err(e) => format!("System prompt set (save failed: {}): {}", e, prompt),
                }
            }
            None => {
                current.clear();
                match Config::set_system_prompt_key(key, "") {
                    Ok(_) => "System prompt cleared and saved.".to_string(),
                    Err(e) => format!("System prompt cleared (save failed: {}).", e),
                }
            }
        }
    }

    fn log_event(&self, kind: &str, content: &str) {
        log_to_file(
            self.is_logging,
            &self.log_file,
            &self.session_id,
            kind,
            content,
        );
    }

    pub fn format_token_stats(&self) -> String {
        let s = &self.token_stats;
        let output_estimated =
            s.response_tokens == 0 && self.last_response_estimate > 0;
        let response_tokens = if output_estimated {
            self.last_response_estimate
        } else {
            s.response_tokens
        };
        let output_note = if output_estimated { "~" } else { "" };
        let mut parts = Vec::new();

        // Output tokens with max and percentage for cloud models
        let model = &self.model_name;
        let max_output = self
            .cloud_models
            .iter()
            .find(|m| m.name == *model)
            .and_then(|m| m.params.max_output_tokens);

        if let Some(max) = max_output {
            if max > 0 {
                let pct = response_tokens as f64 / max as f64 * 100.0;
                parts.push(format!("{}{}/{} ({:.0}%)", output_note, response_tokens, max, pct));
            } else {
                parts.push(format!("out:{}{}", output_note, response_tokens));
            }
        } else {
            // Ollama or unknown — just show count
            parts.push(format!("out:{}{}", output_note, response_tokens));
        }

        if s.prompt_tokens > 0 {
            parts.push(format!("prompt:{}", s.prompt_tokens));
        } else if self.last_prompt_estimate > 0 {
            parts.push(format!("prompt:~{}", self.last_prompt_estimate));
        }

        if s.cached_tokens > 0 {
            parts.push(format!("cached:{}", s.cached_tokens));
        }
        if s.reasoning_tokens > 0 {
            parts.push(format!("reason:{}", s.reasoning_tokens));
        }
        if s.tokens_per_sec > 0.0 {
            parts.push(format!("{:.1} tok/s", s.tokens_per_sec));
        }

        // Context window usage, estimated locally if the provider omits usage.
        let (used, estimated) = self.context_usage();
        if let Some(ctx_max) = self.effective_context_length() {
            let note = if estimated { " est." } else { "" };
            let pct = used as f64 / ctx_max as f64 * 100.0;
            parts.push(format!("ctx:{}/{} ({:.0}%){}", used, ctx_max, pct, note));
        } else if used > 0 || estimated {
            let note = if estimated { " est." } else { "" };
            parts.push(format!("ctx:{}{}", used, note));
        }

        // Running session cost once the model has pricing configured and
        // at least one request completed.
        if let Some(cost) = self.session_cost()
            && self.session_usage.has_usage()
        {
            parts.push(format!("${:.4}", cost));
        }

        if parts.is_empty() {
            return String::new();
        }
        format!("Tokens: {}", parts.join(" | "))
    }

    /// Estimated cost of the whole session in USD, from the cumulative
    /// usage and the current model's configured pricing. `None` for
    /// Ollama (local, free) and for cloud models without pricing.
    pub fn session_cost(&self) -> Option<f64> {
        let cloud = self
            .cloud_models
            .iter()
            .find(|m| m.name == self.model_name)?;
        let u = &self.session_usage;
        cloud
            .pricing
            .cost(u.prompt_tokens, u.response_tokens, u.cached_tokens)
    }

    /// Human-readable session totals, e.g. for /status:
    /// `session: 120.5k in (98.0k cached) | 4.2k out | $0.0123`
    pub fn format_session_usage(&self) -> String {
        let u = &self.session_usage;
        if !u.has_usage() {
            return "no usage yet".to_string();
        }
        let k = |n: u64| {
            if n >= 1000 {
                format!("{:.1}k", n as f64 / 1000.0)
            } else {
                n.to_string()
            }
        };
        let mut s = format!("{} in", k(u.prompt_tokens));
        if u.cached_tokens > 0 {
            s.push_str(&format!(" ({} cached)", k(u.cached_tokens)));
        }
        s.push_str(&format!(" | {} out", k(u.response_tokens)));
        if let Some(cost) = self.session_cost() {
            s.push_str(&format!(" | ${:.4}", cost));
        }
        s
    }
}

fn rotate_log_file(log_file: &str) {
    use std::fs;
    let mut highest = 0;
    while std::path::Path::new(&format!("{}.{}", log_file, highest + 1)).exists() {
        highest += 1;
    }
    for i in (1..=highest).rev() {
        let from = format!("{}.{}", log_file, i);
        let to = format!("{}.{}", log_file, i + 1);
        let _ = fs::rename(&from, &to);
    }
    if std::path::Path::new(log_file).exists() {
        let _ = fs::rename(log_file, format!("{}.1", log_file));
    }
}

pub(crate) fn log_to_file(
    is_logging: bool,
    log_file: &str,
    session_id: &str,
    kind: &str,
    content: &str,
) {
    if !is_logging {
        return;
    }
    use std::fs::OpenOptions;
    use std::io::Write;
    let ts = chrono_now();
    let mut file = match OpenOptions::new().create(true).append(true).open(log_file) {
        Ok(f) => f,
        Err(_) => return,
    };
    let _ = writeln!(file, "[{} {}] {}: {}", ts, session_id, kind, content);
}

fn parse_token_stats(json: &serde_json::Value) -> TokenStats {
    let response_tokens = json["eval_count"].as_u64().unwrap_or(0);
    let eval_duration_ns = json["eval_duration"].as_u64().unwrap_or(0);
    let tokens_per_sec = if eval_duration_ns > 0 {
        response_tokens as f64 / (eval_duration_ns as f64 / 1_000_000_000.0)
    } else {
        0.0
    };
    TokenStats {
        prompt_tokens: json["prompt_eval_count"].as_u64().unwrap_or(0),
        response_tokens,
        cached_tokens: 0,
        // Ollama reports reasoning tokens in `prompt_eval_count` when
        // thinking is on but not as a separate counter; the closest
        // available signal is the thinking length. We leave it 0 here and
        // let the UI count reasoning tokens from streamed thinking text.
        reasoning_tokens: 0,
        total_duration_ms: json["total_duration"].as_u64().unwrap_or(0) / 1_000_000,
        tokens_per_sec,
    }
}

/// Locates the `usage` object in an OpenAI-compatible chunk.
///
/// Two layouts exist in the wild:
/// - top-level `usage` on a usage-only final chunk (OpenAI spec: `choices` is
///   empty and `usage` is a sibling of `choices`),
/// - `usage` nested inside `choices[i]` (e.g. Kimi K3 attaches it to the final
///   chunk that carries `finish_reason`).
fn usage_from_json(json: &serde_json::Value) -> Option<&serde_json::Value> {
    if !json["usage"].is_null() {
        return Some(&json["usage"]);
    }
    json["choices"].as_array().and_then(|choices| {
        choices.iter().find_map(|c| {
            if c["usage"].is_null() {
                None
            } else {
                Some(&c["usage"])
            }
        })
    })
}

fn parse_usage_stats(json: &serde_json::Value) -> TokenStats {
    let usage = match usage_from_json(json) {
        Some(u) => u,
        None => return TokenStats::default(),
    };
    TokenStats {
        prompt_tokens: usage["prompt_tokens"].as_u64().unwrap_or(0),
        response_tokens: usage["completion_tokens"].as_u64().unwrap_or(0),
        cached_tokens: usage["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0),
        reasoning_tokens: usage["completion_tokens_details"]["reasoning_tokens"]
            .as_u64()
            .unwrap_or(0),
        total_duration_ms: 0,
        tokens_per_sec: 0.0,
    }
}

#[cfg(test)]
mod usage_tests {
    use super::*;

    fn test_app() -> App {
        let cfg = crate::config::Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..crate::config::Config::default()
        };
        App::new(cfg)
    }

    #[test]
    fn accumulate_sums_token_fields() {
        let mut total = TokenStats {
            prompt_tokens: 100,
            response_tokens: 10,
            cached_tokens: 50,
            reasoning_tokens: 5,
            total_duration_ms: 1000,
            tokens_per_sec: 20.0,
        };
        let req = TokenStats {
            prompt_tokens: 200,
            response_tokens: 20,
            cached_tokens: 60,
            reasoning_tokens: 7,
            total_duration_ms: 500,
            tokens_per_sec: 40.0,
        };
        total.accumulate(&req);
        assert_eq!(total.prompt_tokens, 300);
        assert_eq!(total.response_tokens, 30);
        assert_eq!(total.cached_tokens, 110);
        assert_eq!(total.reasoning_tokens, 12);
        assert_eq!(total.total_duration_ms, 1500);
        // Rates are not summable — left untouched.
        assert_eq!(total.tokens_per_sec, 20.0);
        assert!(total.has_usage());
        assert!(!TokenStats::default().has_usage());
    }

    #[test]
    fn session_cost_uses_current_model_pricing() {
        use crate::config::{CloudModel, CloudProvider, ModelParams, ModelPricing};
        let mut app = test_app();
        app.session_usage = TokenStats {
            prompt_tokens: 2_000_000,
            response_tokens: 100_000,
            cached_tokens: 1_000_000,
            ..TokenStats::default()
        };
        // Local model: no cost.
        assert_eq!(app.session_cost(), None);
        app.cloud_models.push(CloudModel {
            name: app.model_name.clone(),
            api_url: "https://x".to_string(),
            api_key: "sk".to_string(),
            api_model: "m".to_string(),
            params: ModelParams::default(),
            pricing: ModelPricing {
                input_per_mtok: Some(3.0),
                output_per_mtok: Some(15.0),
                cached_read_per_mtok: Some(0.30),
                cache_write_per_mtok: None,
            },
            reasoning_param: ReasoningParam::ReasoningEffort,
            provider_api: CloudProvider::default(),
        });
        // 1M fresh in * $3 + 1M cached * $0.30 + 100k out * $15
        // = 3.0 + 0.3 + 1.5 = 4.8
        let c = app.session_cost().unwrap();
        assert!((c - 4.8).abs() < 1e-9, "got {}", c);
        let s = app.format_session_usage();
        assert!(s.contains("2000.0k in"), "{}", s);
        assert!(s.contains("1000.0k cached"), "{}", s);
        assert!(s.contains("100.0k out"), "{}", s);
        assert!(s.contains("$4.8000"), "{}", s);
    }

    #[test]
    fn session_usage_formats_empty() {
        let app = test_app();
        assert_eq!(app.format_session_usage(), "no usage yet");
        assert!(app.slash_status().contains("Context:       0 tokens"));
    }

    #[test]
    fn status_shows_latest_context_usage_and_limit() {
        let mut app = test_app();
        app.token_stats = TokenStats {
            prompt_tokens: 700,
            response_tokens: 50,
            ..TokenStats::default()
        };
        app.ollama_ctx_length = Some(2_000);

        let status = app.slash_status();
        assert!(
            status.contains("Context:       750 / 2000 tokens (38%)"),
            "{status}"
        );
        assert!(app.format_token_stats().contains("ctx:750/2000 (38%)"));
    }

    #[test]
    fn status_estimates_context_when_provider_omits_usage() {
        let mut app = test_app();
        app.last_prompt_estimate = 123;
        app.last_response_estimate = 17;

        assert_eq!(app.context_usage(), (140, true));
        assert!(app.slash_status().contains("Context:       140 tokens (estimated)"));
        assert!(app.format_token_stats().contains("ctx:140 est."));
        // Estimated context is not usage suitable for cost accounting.
        assert!(!app.session_usage.has_usage());
    }

    #[test]
    fn provider_usage_takes_precedence_over_estimates() {
        let mut app = test_app();
        app.last_prompt_estimate = 999;
        app.last_response_estimate = 999;
        app.token_stats = TokenStats {
            prompt_tokens: 700,
            response_tokens: 50,
            ..TokenStats::default()
        };

        assert_eq!(app.context_usage(), (750, false));
        assert!(!app.slash_status().contains("estimated"));
    }

    #[test]
    fn request_estimate_includes_messages_and_tool_definitions() {
        let messages = vec![serde_json::json!({"role": "user", "content": "hello world"})];
        let chat = estimate_request_tokens(&messages, ChatMode::Chat);
        let coder = estimate_request_tokens(&messages, ChatMode::Coder);

        assert!(chat > 1);
        assert!(coder > chat);
    }

    #[test]
    fn status_context_prefers_explicit_ollama_limit() {
        let mut app = test_app();
        app.params.num_ctx = Some(1_000);
        app.ollama_ctx_length = Some(2_000);

        assert!(app.slash_status().contains("Context:       0 / 1000 tokens (0%)"));
        assert!(app.format_token_stats().contains("ctx:0/1000 (0%)"));
    }

    #[test]
    fn usage_top_level_openai_style() {
        // OpenAI spec: usage-only final chunk, empty choices, top-level usage.
        let json = serde_json::json!({
            "id": "chatcmpl-1",
            "object": "chat.completion.chunk",
            "choices": [],
            "usage": {
                "prompt_tokens": 120,
                "completion_tokens": 42,
                "total_tokens": 162,
                "prompt_tokens_details": {"cached_tokens": 100},
                "completion_tokens_details": {"reasoning_tokens": 10}
            }
        });
        let stats = parse_usage_stats(&json);
        assert_eq!(stats.prompt_tokens, 120);
        assert_eq!(stats.response_tokens, 42);
        assert_eq!(stats.cached_tokens, 100);
        assert_eq!(stats.reasoning_tokens, 10);
    }

    #[test]
    fn usage_nested_in_choices_kimi_style() {
        // Kimi K3: usage nested inside choices[0] on the finish chunk.
        let json = serde_json::json!({
            "id": "chatcmpl-2",
            "object": "chat.completion.chunk",
            "choices": [{
                "index": 0,
                "delta": {},
                "finish_reason": "tool_calls",
                "usage": {
                    "prompt_tokens": 56525,
                    "completion_tokens": 338,
                    "total_tokens": 56863,
                    "cached_tokens": 55808,
                    "completion_tokens_details": {"reasoning_tokens": 218},
                    "prompt_tokens_details": {"cached_tokens": 55808}
                }
            }]
        });
        let stats = parse_usage_stats(&json);
        assert_eq!(stats.prompt_tokens, 56525);
        assert_eq!(stats.response_tokens, 338);
        assert_eq!(stats.cached_tokens, 55808);
        assert_eq!(stats.reasoning_tokens, 218);
    }

    #[test]
    fn usage_absent_yields_default() {
        let json = serde_json::json!({
            "choices": [{"index": 0, "delta": {"content": "hi"}, "finish_reason": null}]
        });
        assert!(usage_from_json(&json).is_none());
        let stats = parse_usage_stats(&json);
        assert_eq!(stats.prompt_tokens, 0);
        assert_eq!(stats.response_tokens, 0);
    }

    #[test]
    fn maybe_auto_continue_works_without_tools() {
        // After removing the `uses_tools()` guard, auto-continue should
        // proceed even in plain Chat mode (no tools). Start one below the
        // configured limit to avoid tripping the guard (the function still
        // spawns a background
        // request thread, which is fine in a test — it will just fail to
        // connect and log an error).
        let mut app = test_app();
        app.chat_mode = ChatMode::Chat;
        app.max_auto_continues = 2;
        app.auto_continue_count = app.max_auto_continues - 1;
        assert!(app.maybe_auto_continue("Empty response from model"));
        assert_eq!(app.auto_continue_count, app.max_auto_continues);
    }

    #[test]
    fn maybe_auto_continue_resends_history_without_a_user_prompt() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            let header_end = loop {
                let n = stream.read(&mut buf).unwrap();
                assert!(n > 0, "connection closed before request headers");
                request.extend_from_slice(&buf[..n]);
                if let Some(pos) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let headers = String::from_utf8_lossy(&request[..header_end]);
            let content_length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            while request.len() < header_end + content_length {
                let n = stream.read(&mut buf).unwrap();
                assert!(n > 0, "connection closed before request body");
                request.extend_from_slice(&buf[..n]);
            }
            let body: serde_json::Value =
                serde_json::from_slice(&request[header_end..header_end + content_length]).unwrap();
            let response = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n",
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.len(),
                response
            )
            .unwrap();
            body
        });

        let mut app = test_app();
        app.ollama_url = format!("http://{}", addr);
        app.chat_mode = ChatMode::Chat;
        app.cloud_models.push(CloudModel {
            name: app.model_name.clone(),
            api_url: format!("http://{}/v1/chat/completions", addr),
            api_key: "test".to_string(),
            api_model: "mistral-test".to_string(),
            params: app.params.clone(),
            pricing: crate::config::ModelPricing::default(),
            reasoning_param: ReasoningParam::ReasoningEffort,
            provider_api: CloudProvider::OpenAI,
        });
        assert!(app.params.apply_key("once reasoning_effort", "high"));
        app.cloud_models[0].params = app.params.clone();
        app.request_count = 3; // A later restart, not the session's first request.
        app.max_retries = 0;
        app.messages.push(ChatMessage::user("original request".to_string()));
        app.messages
            .push(ChatMessage::assistant("partial answer".to_string()));

        assert!(app.maybe_auto_continue("Stream ended unexpectedly"));
        assert_eq!(
            app.messages
                .iter()
                .filter(|m| matches!(m, ChatMessage::User { .. }))
                .count(),
            1,
            "a silent retry must not add a user message to the session"
        );
        let body = server.join().unwrap();
        assert_eq!(
            body["messages"],
            serde_json::json!([
                {"role": "user", "content": "original request"},
                {"role": "assistant", "content": "partial answer"}
            ])
        );
        assert_eq!(
            body["reasoning_effort"], "high",
            "a silent restart must re-enable once reasoning_effort for Mistral"
        );
        assert!(body.get("think").is_none());

        // Drain the background stream so the app does not auto-retry again.
        for _ in 0..50 {
            if !app.is_loading {
                break;
            }
            app.check_responses();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!app.is_loading);
        assert!(app.messages.iter().any(
            |m| matches!(m, ChatMessage::Assistant { text, .. } if text == "ok")
        ));
    }

    #[test]
    fn maybe_auto_continue_respects_configured_limit() {
        let mut app = test_app();
        app.max_auto_continues = 3;
        app.auto_continue_count = app.max_auto_continues;
        assert!(!app.maybe_auto_continue("Stream ended unexpectedly"));
        assert!(app.messages.iter().any(|m| matches!(
            m,
            ChatMessage::App { text, .. } if text.contains("Auto-continue limit (3)")
        )));
    }

    #[test]
    fn manual_continue_resends_history_without_using_auto_budget() {
        let mut app = test_app();
        app.ollama_url = "http://127.0.0.1:9".to_string();
        app.max_retries = 0;
        app.max_auto_continues = 0;
        app.auto_continue_count = 7;
        app.messages.push(ChatMessage::user("original request".to_string()));
        app.messages
            .push(ChatMessage::assistant("partial answer".to_string()));

        app.handle_global_key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE));

        assert!(app.is_loading);
        assert_eq!(app.auto_continue_count, 7);
        assert_eq!(
            app.messages
                .iter()
                .filter(|message| matches!(message, ChatMessage::User { .. }))
                .count(),
            1,
            "F5 must resend history, not add a 'continue' user message"
        );
        assert!(app.messages.iter().any(
            |message| matches!(message, ChatMessage::App { text, .. } if text == "▶ Continuing (F5)")
        ));
        app.stop_request();
    }

    #[test]
    fn manual_continue_requires_history_and_an_idle_request_slot() {
        let mut app = test_app();
        app.continue_request();
        assert!(!app.is_loading);
        assert_eq!(app.status_message, "Nothing to continue — send a message first");

        app.messages.push(ChatMessage::user("request".to_string()));
        let history_len = app.messages.len();
        app.is_loading = true;
        app.continue_request();
        assert_eq!(app.status_message, "⚠ Request in progress…");
        assert_eq!(app.messages.len(), history_len);
    }

    #[test]
    fn f5_continues_and_f6_still_opens_workflow() {
        let mut app = test_app();
        app.messages.push(ChatMessage::user("request".to_string()));
        app.handle_global_key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE));
        assert!(app.is_loading);
        app.stop_request();

        app.handle_global_key(KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE));
        assert!(app.show_workflow_dialog);
    }

    #[test]
    fn autosave_session_is_debounced() {
        let mut app = test_app();
        app.messages.push(ChatMessage::user("test".to_string()));

        // Seed last_autosave to "now" so the next call is within the
        // debounce window.
        app.last_autosave = Some(std::time::Instant::now());
        let before = app.last_autosave.unwrap();

        // Should be debounced — last_autosave unchanged.
        app.autosave_session();
        let after = app.last_autosave.unwrap();
        assert_eq!(before, after, "second autosave should be debounced");
    }
}

#[cfg(test)]
mod scrollbar_tests {
    use super::scrollbar_scroll_offset;

    // Terminal 40 rows tall -> input_start = 34, output area rows 1..=33,
    // visible content height = 31. 131 total lines -> max_scroll = 100.
    const INPUT_START: u16 = 34;
    const TOTAL: usize = 131;
    const MAX: u16 = 100;

    #[test]
    fn top_row_reaches_absolute_top() {
        // Regression: the top row used to only nudge one line up.
        assert_eq!(scrollbar_scroll_offset(1, INPUT_START, TOTAL), Some(0));
    }

    #[test]
    fn bottom_row_reaches_absolute_bottom() {
        // Regression: the bottom row used to only nudge one line down.
        assert_eq!(scrollbar_scroll_offset(33, INPUT_START, TOTAL), Some(MAX));
    }

    #[test]
    fn dragging_past_edges_clamps() {
        assert_eq!(scrollbar_scroll_offset(0, INPUT_START, TOTAL), Some(0));
        assert_eq!(scrollbar_scroll_offset(39, INPUT_START, TOTAL), Some(MAX));
        assert_eq!(scrollbar_scroll_offset(u16::MAX, INPUT_START, TOTAL), Some(MAX));
    }

    #[test]
    fn middle_maps_linearly() {
        // Row 17 of track 1..=33 is exactly halfway -> half of max_scroll.
        assert_eq!(scrollbar_scroll_offset(17, INPUT_START, TOTAL), Some(50));
    }

    #[test]
    fn no_overflow_means_no_scroll() {
        // 20 lines fit into 31 visible rows — nothing to scroll.
        assert_eq!(scrollbar_scroll_offset(10, INPUT_START, 20), None);
    }

    #[test]
    fn degenerate_track_is_safe() {
        assert_eq!(scrollbar_scroll_offset(1, 2, TOTAL), None);
        assert_eq!(scrollbar_scroll_offset(1, 0, TOTAL), None);
    }
}

/// Maps a mouse row on the output scrollbar track to a scroll offset.
///
/// The geometry mirrors `render_output` (main.rs): the output area spans rows
/// `1 ..= input_start - 1`, so its height is `input_start - 1` and the visible
/// content height is that minus the 2 border rows. The track occupies the full
/// area height, so the click row maps linearly onto `0 ..= max_scroll`.
///
/// The row is clamped into the track range first, so dragging to (or past)
/// the very top/bottom row pins to the first/last position — the previous
/// implementation treated the edge rows as "nudge by one line" zones, which
/// made the ends of the history unreachable by dragging.
///
/// Returns `None` when scrolling is impossible (no overflow / no track).
fn scrollbar_scroll_offset(row: u16, input_start: u16, total_lines: usize) -> Option<u16> {
    let area_height = input_start.saturating_sub(1);
    let visible_height = area_height.saturating_sub(2) as usize;
    let max_scroll = total_lines.saturating_sub(visible_height);
    if area_height < 2 || max_scroll == 0 {
        return None;
    }

    let track_row = row.clamp(1, area_height);
    let ratio = (track_row - 1) as f64 / (area_height - 1) as f64;
    Some((ratio * max_scroll as f64).round() as u16)
}

fn chrono_now() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Returns the longest prefix of `s` that is at most `max` *bytes* long,
/// backing off to the previous char boundary so multibyte UTF-8 is never
/// split (plain `&s[..max]` panics when `max` lands inside a char).
pub(crate) fn safe_prefix(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let end = s
        .char_indices()
        .map(|(i, _)| i)
        .take_while(|&i| i <= max)
        .last()
        .unwrap_or(0);
    &s[..end]
}

/// Truncates to at most `max` *bytes*, backing off to the previous char
/// boundary so multibyte UTF-8 (box-drawing chars from TUIs, emoji, CJK)
/// is never split — `&s[..max]` panics in that case.
pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    format!("{}... ({} bytes)", safe_prefix(s, max), s.len())
}

#[cfg(test)]
mod truncate_tests {
    use super::truncate;

    #[test]
    fn short_strings_pass_through() {
        assert_eq!(truncate("hello", 500), "hello");
        assert_eq!(truncate("", 500), "");
    }

    #[test]
    fn ascii_truncates_at_max() {
        let s = "x".repeat(1000);
        let out = truncate(&s, 500);
        assert!(out.starts_with(&"x".repeat(500)));
        assert!(out.contains("1000 bytes"));
    }

    #[test]
    fn multibyte_chars_are_never_split() {
        // '─' is 3 bytes; byte 500 lands inside the char at 499..502 —
        // the exact panic from the wild. Must back off to 499.
        let mut s = "a".repeat(499);
        s.push('─');
        s.push_str(&"b".repeat(600));
        assert_eq!(s.len(), 1102);
        let out = truncate(&s, 500);
        let prefix = out.strip_suffix("... (1102 bytes)").unwrap();
        assert_eq!(prefix.len(), 499);
        assert!(prefix.chars().all(|c| c == 'a'));
    }

    #[test]
    fn multibyte_at_exact_boundary_is_kept() {
        let mut s = "a".repeat(497);
        s.push('─'); // bytes 497..500, ends exactly at 500
        s.push_str(&"b".repeat(600));
        let out = truncate(&s, 500);
        let prefix = out.split("... (").next().unwrap();
        assert_eq!(prefix.len(), 500);
        assert!(prefix.ends_with('─'));
    }

    #[test]
    fn truncate_tiny_max_on_multibyte_start() {
        // Max smaller than the first char: yields an empty prefix, not a panic.
        let out = truncate("───", 1);
        assert!(out.starts_with("... ("));
    }
}

/// Deserializes a session's `messages` array, upgrading legacy
/// tuple-style payloads (`{"User": "text"}`) to the struct form with an
/// empty `ts` (rendered without a timestamp).
fn parse_messages(value: &serde_json::Value) -> Result<Vec<ChatMessage>, serde_json::Error> {
    let upgraded = upgrade_legacy_messages(value.clone());
    serde_json::from_value(upgraded)
}

/// Rewrites pre-timestamp session payloads (tuple variants) into the
/// struct-variant shape. New-format files pass through untouched.
fn upgrade_legacy_messages(mut value: serde_json::Value) -> serde_json::Value {
    let Some(arr) = value.as_array_mut() else {
        return value;
    };
    for msg in arr.iter_mut() {
        let Some(obj) = msg.as_object_mut() else { continue };
        // One key per message (externally tagged enum).
        let Some((kind, payload)) = obj.iter().next() else { continue };
        let legacy_text = match payload {
            serde_json::Value::String(_) => true,
            serde_json::Value::Array(items) => items.iter().all(|i| i.is_string()),
            _ => false,
        };
        if !legacy_text {
            continue;
        }
        let kind = kind.clone();
        let payload = obj.get(&kind).cloned().unwrap_or_default();
        let fields = match payload {
            // {"User": "text"} -> {"User": {"text": ..., "ts": ""}}
            serde_json::Value::String(text) => serde_json::json!({ "text": text, "ts": "" }),
            // {"ToolCall": ["name", "args", null]} -> struct form
            serde_json::Value::Array(items) => {
                let name = items.first().cloned().unwrap_or_default();
                let second = items.get(1).cloned().unwrap_or_default();
                let third = items.get(2).cloned().unwrap_or_default();
                match kind.as_str() {
                    "ToolCall" => serde_json::json!({
                        "name": name,
                        "arguments": second,
                        "tool_call_id": third,
                        "ts": "",
                    }),
                    "ToolResult" => serde_json::json!({
                        "name": name,
                        "content": second,
                        "tool_call_id": third,
                        "ts": "",
                    }),
                    "FileContent" => serde_json::json!({
                        "name": name,
                        "content": second,
                        "ts": "",
                    }),
                    _ => serde_json::Value::Array(items.clone()),
                }
            }
            _ => payload,
        };
        obj.clear();
        obj.insert(kind, fields);
    }
    value
}

fn patch_tool_call_ids(msgs: &mut [ChatMessage]) {
    for msg in msgs.iter_mut() {
        match msg {
            ChatMessage::ToolCall {
                name, tool_call_id, ..
            }
            | ChatMessage::ToolResult {
                name, tool_call_id, ..
            } if tool_call_id.is_none() => {
                *tool_call_id = Some(format!("call_{}", name));
            }
            _ => {}
        }
    }
}

fn common_prefix(items: &[String]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let first = &items[0];
    let mut end = first.len();
    for item in &items[1..] {
        end = end.min(item.len());
        for i in 0..end {
            if first.as_bytes()[i] != item.as_bytes()[i] {
                end = i;
                break;
            }
        }
    }
    // `end` comes from byte comparisons and can land inside a multibyte
    // char — back off to a boundary rather than panic on the slice.
    safe_prefix(first, end).to_string()
}

fn dirs_home() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

/// Rewrites the `path` argument of a tool-call JSON with a leading `~`
/// expanded to the home directory (`crate::tools::expand_tilde`). Used
/// by [`App::execute_tool`] as the dispatch-time safety net for tools
/// Autogenerated session id: 16 hex chars from the current unix
/// timestamp in nanoseconds. Also serves as the default session name,
/// so a session is autosaved under a unique, collision-free file name.
fn generate_session_id() -> String {
    format!(
        "{:016x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            & 0xffff_ffff_ffff_ffff
    )
}

/// Default directory for storing and loading session files.
///
/// Resolves to `<DOCUMENTS>/rustama` where `<DOCUMENTS>` comes from
/// `xdg-user-dir DOCUMENTS` (XDG user dirs). Falls back to `~/rustama`
/// when the tool is missing, fails, or returns an empty/non-absolute path.
fn sessions_dir() -> PathBuf {
    if let Some(docs) = xdg_documents_dir() {
        return docs.join("rustama");
    }
    dirs_home().join("rustama")
}

/// Runs `xdg-user-dir DOCUMENTS` and returns the parsed directory.
fn xdg_documents_dir() -> Option<PathBuf> {
    let output = std::process::Command::new("xdg-user-dir")
        .arg("DOCUMENTS")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if path.is_empty() {
        return None;
    }
    let path = PathBuf::from(path);
    // xdg-user-dir prints $HOME when the dir is not configured; an
    // absolute path is the only thing we can sanity-check here.
    if path.is_absolute() { Some(path) } else { None }
}

#[cfg(test)]
mod sessions_dir_tests {
    use super::*;

    #[test]
    fn sessions_dir_ends_with_rustama() {
        let dir = sessions_dir();
        assert_eq!(dir.file_name().unwrap().to_string_lossy(), "rustama");
    }

    #[test]
    fn sessions_dir_is_absolute() {
        assert!(sessions_dir().is_absolute());
    }

    #[test]
    fn xdg_documents_dir_returns_absolute_path_or_none() {
        if let Some(docs) = xdg_documents_dir() {
            assert!(docs.is_absolute());
        }
    }

    #[test]
    fn sessions_dir_prefers_documents_when_available() {
        // When xdg-user-dir works, sessions live under <DOCUMENTS>/rustama;
        // otherwise under ~/rustama.
        let dir = sessions_dir();
        if let Some(docs) = xdg_documents_dir() {
            assert_eq!(dir, docs.join("rustama"));
        } else {
            assert_eq!(dir, dirs_home().join("rustama"));
        }
    }
}

/// Aligned `key = value` lines describing a [`ModelParams`], each line
/// indented by `indent` spaces. Shared by `/config`'s model-default blocks
/// and the effective current-model block.
fn format_model_params_lines(p: &ModelParams, indent: usize) -> String {
    let pad = " ".repeat(indent);
    let unset = || "(unset)".to_string();
    format!(
        "{pad}temperature    = {}\n\
         {pad}top_p          = {}\n\
         {pad}top_k          = {}\n\
         {pad}frequency_pen. = {}\n\
         {pad}presence_pen.  = {}\n\
         {pad}max_tokens     = {}\n\
         {pad}effort         = {}\n\
         {pad}tool_choice    = {}\n\
         {pad}seed           = {}\n\
         {pad}num_ctx        = {}",
        p.temperature,
        p.top_p,
        p.top_k,
        p.frequency_penalty,
        p.presence_penalty,
        p.max_output_tokens.map(|n| n.to_string()).unwrap_or_else(unset),
        p.reasoning_effort.clone().unwrap_or_else(unset),
        p.tool_choice.clone().unwrap_or_else(unset),
        p.seed.map(|n| n.to_string()).unwrap_or_else(unset),
        p.num_ctx.map(|n| n.to_string()).unwrap_or_else(unset),
    )
}

/// Resolves the effective generation parameters for a model: cloud models
/// carry their own (from `models_cloud.conf`); Ollama models look up
/// `models_ollama.conf` (named section, then `[default]`, then built-ins).
fn params_for_model(
    model: &str,
    cloud_models: &[CloudModel],
    store: &ModelParamsStore,
) -> ModelParams {
    if let Some(cm) = cloud_models.iter().find(|m| m.name == model) {
        return cm.params.clone();
    }
    store.params_for(model)
}

/* Tool names available in Assistant mode — general-purpose, non-coding
tools only (no file editing, shell, terminal, or LSP). CURRENTLY NOT USED IN
the future this will be conigurable
const ASSISTANT_TOOLS: &[&str] = &[
    "read_file",
    "list_files",
    "search_files",
    "search_content",
    "fetch_url",
    "web_search",
];
*/

/// Estimates the number of prompt tokens in a serialized JSON value.
/// Model tokenizers differ, so this deliberately remains a lightweight
/// approximation: non-whitespace characters plus word boundaries, with
/// roughly four characters per token as a ceiling.
fn estimate_json_tokens(value: &serde_json::Value) -> u64 {
    fn walk(value: &serde_json::Value, chars: &mut u64, words: &mut u64) {
        match value {
            serde_json::Value::String(s) => {
                *chars += s.chars().count() as u64;
                *words += s.split_whitespace().count() as u64;
            }
            serde_json::Value::Array(values) => {
                *chars += values.len() as u64 * 4;
                for value in values {
                    walk(value, chars, words);
                }
            }
            serde_json::Value::Object(values) => {
                *chars += values.len() as u64 * 12;
                for (key, value) in values {
                    *chars += key.chars().count() as u64;
                    walk(value, chars, words);
                }
            }
            _ => *chars += value.to_string().chars().count() as u64,
        }
    }

    let mut chars = 0;
    let mut words = 0;
    walk(value, &mut chars, &mut words);
    (chars / 4).max(words).max(1)
}

fn estimate_request_tokens(api_messages: &[serde_json::Value], mode: ChatMode) -> u64 {
    let messages = serde_json::Value::Array(api_messages.to_vec());
    let tools = tools_for_mode(mode).map(serde_json::Value::Array);
    estimate_json_tokens(&messages).saturating_add(tools.as_ref().map_or(0, estimate_json_tokens))
}

// The tool definitions for a workflow mode. `Chat` gets none,
// `Assistant` `Coder` the full set.
fn tools_for_mode(mode: ChatMode) -> Option<Vec<serde_json::Value>> {
    match mode {
        ChatMode::Chat => None,
        ChatMode::Coder => Some(get_tool_definitions()),
        ChatMode::Assistant => Some(get_tool_definitions()),
    }
}


fn build_reqwest_client(proxy: &Option<String>) -> reqwest::Client {
    let mut builder = reqwest::Client::builder();
    builder = builder.connect_timeout(std::time::Duration::from_secs(30));
    if let Some(proxy_url) = proxy
        && let Ok(proxy) = reqwest::Proxy::all(proxy_url)
    {
        builder = builder.proxy(proxy);
    }
    builder.build().unwrap_or_else(|_| reqwest::Client::new())
}

#[allow(clippy::too_many_arguments)]
/// Waits out a retry backoff, ticking the countdown into the status
/// bar once per second. Returns `true` when the wait was cut short by
/// the cancel flag (F7 "Stop") — the caller must abort the retry loop.
#[allow(clippy::too_many_arguments)]
fn retry_countdown(
    label: &str,
    delay_secs: u64,
    retry_after: Option<u64>,
    attempt: u32,
    max_retries: u32,
    tx: &mpsc::Sender<StreamChunk>,
    is_logging: bool,
    log_file: &str,
    session_id: &str,
    cancel: &AtomicBool,
) -> bool {
    // In tests, cap the real-time wait: the production backoffs (20/40/60s)
    // would otherwise make every retry test take minutes. 3s keeps the
    // countdown/cancel semantics observable (see retry_countdown_* tests)
    // without slowing the suite down.
    #[cfg(test)]
    let delay_secs = delay_secs.min(3);
    let ra_str = retry_after.map_or("none".to_string(), |v| format!("{}s", v));
    let attempt_str = if max_retries > 0 {
        format!("{}/{}", attempt + 1, max_retries)
    } else {
        format!("{}", attempt + 1)
    };
    log_to_file(
        is_logging,
        log_file,
        session_id,
        "RETRY",
        &format!(
            "{}, retry-after: {}, waiting: {}s (attempt {})",
            label,
            ra_str,
            delay_secs,
            attempt_str
        ),
    );
    for sec in 1..=delay_secs {
        if cancel.load(Ordering::Relaxed) {
            return true;
        }
        let _ = tx.send(StreamChunk::StatusTick(format!(
            "⏳ {} — {}/{}s (attempt {})",
            label,
            sec,
            delay_secs,
            attempt_str
        )));
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    false
}

/// Outcome of [`send_with_retry`] — unlike a plain `Result`, it can
/// also report that the user interrupted the request (F7 "Stop").
enum SendOutcome {
    Response(reqwest::Response),
    Error(reqwest::Error),
    HttpError {
        status: reqwest::StatusCode,
        body: String,
    },
    Cancelled,
}

#[allow(clippy::too_many_arguments)]
async fn send_with_retry(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    headers: Option<reqwest::header::HeaderMap>,
    body: &serde_json::Value,
    max_retries: u32,
    tx: &mpsc::Sender<StreamChunk>,
    is_logging: bool,
    log_file: &str,
    session_id: &str,
    cancel: &AtomicBool,
) -> SendOutcome {
    let mut attempt = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return SendOutcome::Cancelled;
        }
        let mut req = client.request(method.clone(), url).json(body);
        if let Some(ref h) = headers {
            req = req.headers(h.clone());
        }
        match req.send().await {
            Ok(resp) if resp.status().as_u16() == 503 => {
                let response_body = resp.text().await.unwrap_or_default();
                let overloaded = serde_json::from_str::<serde_json::Value>(&response_body)
                    .ok()
                    .and_then(|json| json.get("type")?.as_str().map(str::to_owned))
                    .as_deref()
                    == Some("Overloaded");
                if overloaded
                {
                    // Router overload is transient and distinct from an
                    // ordinary server failure. Always wait two minutes and
                    // resend the exact same body, regardless of max_retries.
                    // retry_countdown polls F7 once per second.
                    if retry_countdown(
                        "Model overloaded (503)",
                        120,
                        Some(120),
                        attempt,
                        max_retries,
                        tx,
                        is_logging,
                        log_file,
                        session_id,
                        cancel,
                    ) {
                        return SendOutcome::Cancelled;
                    }
                    continue;
                }
                if attempt >= max_retries {
                    return SendOutcome::HttpError {
                        status: reqwest::StatusCode::SERVICE_UNAVAILABLE,
                        body: response_body,
                    };
                }
                if retry_countdown(
                    "Server error (503 Service Unavailable)",
                    if attempt == 0 { 10 } else { 2u64.pow(attempt) + 1 },
                    None,
                    attempt,
                    max_retries,
                    tx,
                    is_logging,
                    log_file,
                    session_id,
                    cancel,
                ) {
                    return SendOutcome::Cancelled;
                }
                attempt = attempt.saturating_add(1);
            }
            Ok(resp) if resp.status().as_u16() == 429 && attempt < max_retries => {
                let retry_after = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok());
                let delay_secs = match attempt {
                    0 => 20u64,
                    1 => 40,
                    2 => 60,
                    _ => 60,
                };
                let delay_secs = retry_after.map_or(delay_secs, |ra| delay_secs.max(ra));
                let _ = resp.text().await;
                if retry_countdown(
                    "Rate limited (429)",
                    delay_secs,
                    retry_after,
                    attempt,
                    max_retries,
                    tx,
                    is_logging,
                    log_file,
                    session_id,
                    cancel,
                ) {
                    return SendOutcome::Cancelled;
                }
                attempt = attempt.saturating_add(1);
                continue;
            }
            Ok(resp) if resp.status().is_server_error() && attempt < max_retries => {
                let status = resp.status();
                let delay_secs = if attempt == 0 {
                    10
                } else {
                    2u64.pow(attempt) + 1
                };
                let _ = resp.text().await;
                if retry_countdown(
                    &format!("Server error ({})", status),
                    delay_secs,
                    None,
                    attempt,
                    max_retries,
                    tx,
                    is_logging,
                    log_file,
                    session_id,
                    cancel,
                ) {
                    return SendOutcome::Cancelled;
                }
                attempt = attempt.saturating_add(1);
                continue;
            }
            Ok(resp) => return SendOutcome::Response(resp),
            Err(e) => {
                if attempt < max_retries {
                    let delay_secs = if attempt == 0 {
                        10
                    } else {
                        2u64.pow(attempt) + 1
                    };
                    if retry_countdown(
                        "Request error",
                        delay_secs,
                        None,
                        attempt,
                        max_retries,
                        tx,
                        is_logging,
                        log_file,
                        session_id,
                        cancel,
                    ) {
                        return SendOutcome::Cancelled;
                    }
                    attempt = attempt.saturating_add(1);
                    continue;
                }
                return SendOutcome::Error(e);
            }
        }
    }
}

/// Heuristic: does this assistant text look like the model stopped right
/// before the tool call it announced?
///
/// Cloud models (Kimi-K3 in particular) occasionally emit
/// `finish_reason="stop"` immediately after a transitional preamble —
/// "All 3 tests pass. Let me run the full suite:" — with no `tool_calls`
/// delta. The agentic loop only continues on tool calls, so the run
/// stalled until the user prompted it again. When this returns true we
/// resend the existing conversation without adding a user message.
///
/// Two independent signal families:
///
/// 1. **Right-edge punctuation/phrase** (the original rule) — the text
///    literally ends mid-thought: `:` / `,`, or a trailing action phrase
///    ("let me", "i'll", ...).
///
/// 2. **First-person future intent in the closing sentence** — the model
///    *announces* the work it is about to do and then stops:
///    "I'm upgrading the regression test to simulate a later restart."
///    That is a grammatically complete sentence ending in a period, so
///    rule 1 misses it, yet no tool call followed. Observed repeatedly
///    with Kimi-K3, which yields the turn after stating its plan.
///    Requires an intent verb ("upgrading", "adding", "running", ...)
///    *and* the absence of any completion signal in that sentence
///    ("tests pass", "done", "fixed", ...) — otherwise genuine summaries
///    like "I fixed the bug and all 45 tests pass." would loop forever.
fn needs_continuation(text: &str) -> bool {
    let t = text.trim_end();
    if t.is_empty() {
        return false;
    }
    // Strip markdown decoration that often trails a preamble ("**X:**", "`X`:").
    let t = t.trim_end_matches(['*', '_', '`']).trim_end();
    if t.ends_with(':') || t.ends_with(',') {
        return true;
    }
    // Cloud models emit the typographic apostrophe (U+2019, "I’ll") — the
    // patterns below are written with ASCII `'`, so normalize first or every
    // intent sentence silently fails to match.
    let normalized = t.replace('’', "'").replace('\u{2018}', "'");
    let lower = normalized.to_lowercase();
    const PHRASES: &[&str] = &[
        "let me",
        "let's",
        "i'll",
        "i will",
        "i need to",
        "i want to",
        "going to",
        "i should",
        "let me check",
        "checking",
        "i'm",
    ];
    if PHRASES.iter().any(|p| lower.ends_with(p)) {
        return true;
    }
    closing_sentence_announces_work(&lower)
}

/// The last sentence of `lower` (already lowercased, trimmed) declares
/// upcoming work rather than reporting a result.
fn closing_sentence_announces_work(lower: &str) -> bool {
    // Only look at the final sentence: an earlier "I'll fix X" followed by
    // a real result must not re-trigger.
    let sentence = last_sentence(lower);
    if sentence.is_empty() {
        return false;
    }
    // A sentence that reports a finished outcome is a result, not a plan.
    if RESULT_SIGNALS.iter().any(|s| sentence.contains(s)) {
        return false;
    }
    // Unambiguous future tense: "I'll run X", "Let me check Y".
    if INTENT_OPENERS.iter().any(|o| sentence.contains(o)) {
        return true;
    }
    // First-person progressive: "I'm <gerund> ..." — the gerund must be the
    // first word, so "I'm seeing the output above" is not mistaken for a plan.
    let rest = sentence
        .strip_prefix("i'm ")
        .or_else(|| sentence.strip_prefix("i am "));
    match rest {
        Some(rest) => PROGRESSIVE_VERBS.iter().any(|v| rest.starts_with(v)),
        None => false,
    }
}

/// Splits on sentence terminators and returns the last non-empty chunk.
///
/// `rsplit` (not `rfind`): a text ending in "." has its last terminator as
/// the final character, so "everything after the last terminator" would be
/// empty. Walking the chunks from the right and taking the first non-empty
/// one yields the real closing sentence.
fn last_sentence(lower: &str) -> &str {
    lower
        .rsplit(['.', '!', '?', '\n'])
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or(lower)
}

/// Future-tense openers: unambiguously announce upcoming work.
const INTENT_OPENERS: &[&str] = &[
    "i'll ",
    "i will ",
    "i'd ",
    "i would ",
    "let me ",
    "let's ",
    "i'm going to ",
    "i am going to ",
    "now i'll",
    "next i'll",
    "then i'll",
    "now i'm",
    "next i'm",
    "then i'm",
];

/// Gerunds that turn "I'm X" into a statement of work in progress.
/// A false positive only costs one bounded silent retry; a false negative
/// stalls the agentic run until the user types something.
const PROGRESSIVE_VERBS: &[&str] = &[
    "upgrading",
    "adding",
    "removing",
    "running",
    "extending",
    "updating",
    "checking",
    "creating",
    "writing",
    "reading",
    "looking",
    "starting",
    "applying",
    "fixing",
    "switching",
    "moving",
    "replacing",
    "refactoring",
    "cleaning",
    "testing",
    "verifying",
    "reviewing",
    "investigating",
    "making",
    "doing",
    "going",
    "trying",
    "building",
    "implementing",
    "introducing",
    "wiring",
    "patching",
    "bumping",
    "renaming",
    "splitting",
    "merging",
    "reverting",
    "installing",
    "debugging",
];

/// Completion signals: the sentence reports something that already
/// happened, so it is a result rather than an announcement.
///
/// Only past-tense/completed forms count. "the completed result" describes
/// something still to be produced, so "completed"/"complete" must not be
/// bare substrings — they would block the very announcements we want.
const RESULT_SIGNALS: &[&str] = &[
    "tests pass",
    "test pass",
    "tests passed",
    "all pass",
    "build clean",
    "compiles",
    "compiled",
    "succeeded",
    "successful",
    "is fixed",
    "are fixed",
    "bug is fixed",
    "now works",
    "it works",
    "is done",
    "are done",
    "was done",
    "finished",
    "is complete",
    "are complete",
    "here is",
    "here's",
    "summary above",
    "as shown",
    "confirmed",
    "verified",
    "validated",
    "in place",
    "applied",
    "saved",
    "written",
    "no errors",
    "no failures",
    "zero failures",
];

#[cfg(test)]
mod continuation_tests {
    use super::needs_continuation;

    #[test]
    fn trailing_colon_needs_continuation() {
        // The exact shapes observed in rustama.log.test before the user had
        // to type "continue" by hand.
        assert!(needs_continuation(
            "All 3 new tests pass. Let me run the full suite to make sure nothing regressed:"
        ));
        assert!(needs_continuation(
            "Let me see how the scrollbar is actually rendered, and how `handle_click`/`handle_mouse_drag` get called:"
        ));
        assert!(needs_continuation(
            "...worth confirming I haven't broken any shared assumption):"
        ));
        assert!(needs_continuation("Applying all four:"));
    }

    #[test]
    fn colon_with_trailing_decoration() {
        assert!(needs_continuation("Let me check X:  \n"));
        assert!(needs_continuation("**Let me check X:**"));
        assert!(needs_continuation("`cargo test`:"));
    }

    #[test]
    fn action_phrase_endings() {
        assert!(needs_continuation("Build clean. Let me"));
        assert!(needs_continuation("Now I'll"));
        assert!(needs_continuation("First I'm going to"));
        assert!(needs_continuation("First,"));
    }

    #[test]
    fn finished_answers_do_not_continue() {
        assert!(!needs_continuation("The drag bug is fixed."));
        assert!(!needs_continuation("All **45 tests pass** (39 + 6 new)."));
        assert!(!needs_continuation("Done — summary above."));
        assert!(!needs_continuation(""));
        assert!(!needs_continuation("   \n "));
        assert!(!needs_continuation("```rust\nfn main() {}\n```"));
    }

    #[test]
    fn intent_announcements_in_a_closing_sentence_need_continuation() {
        // The exact Kimi-K3 stalls from rustama-18ed1057e51a2656.log: a
        // grammatically complete sentence ending in a period that only
        // *describes* the next step, followed by finish_reason=stop and
        // no tool call. The user had to type "go for it!" each time.
        assert!(needs_continuation(
            "The restart now explicitly bypasses the session's “already sent once” state. I'm upgrading the regression test to simulate a later Mistral restart and assert that the outgoing body includes `think: \"high\"` again."
        ));
        assert!(needs_continuation(
            "I'll make the new silent auto-restart path count as a fresh request for `once` parameters, while leaving normal follow-ups and tool rounds unchanged."
        ));
        assert!(needs_continuation(
            "I'll introduce a separate “restart request” flag through the existing sender, so silent retries explicitly re-enable one-shot parameters."
        ));
        assert!(needs_continuation(
            "Compilation caught the change in the wrong sender. I'll keep tool rounds unchanged and apply the restart flag in `send_to_ollama_async_with`, where `override_prompt` is available."
        ));
        assert!(needs_continuation(
            "The restart regression now passes. I'll add a cloud-protocol assertion for Mistral's `reasoning_effort` field, update the docs, then run the final build and full suite."
        ));
        assert!(needs_continuation(
            "The mock now exercises Mistral's OpenAI-compatible protocol. I'm running it before the final full validation."
        ));
        assert!(needs_continuation(
            "Validation is green. I'm doing one final diff review to ensure the fix affects only silent auto-restarts."
        ));
        assert!(needs_continuation(
            "The final diff looks correct. I'm removing an unused dual-protocol branch from the mock test."
        ));
        // "Now/Next/Then I'll" — a plan pivot at the very end.
        assert!(needs_continuation("Build clean. Now I'll run the full suite."));
    }

    #[test]
    fn curly_apostrophes_from_real_model_output_match() {
        // Regression: Kimi emits the typographic apostrophe (U+2019, "I’ll"),
        // while the patterns are written with ASCII `'`. Without normalizing,
        // every intent sentence silently failed to match and the stalls
        // slipped through — the harness against the real session log caught it.
        assert!(needs_continuation(
            "The restart now explicitly bypasses the session’s “already sent once” state. I’m upgrading the regression test to simulate a later Mistral restart and assert that the outgoing body includes `think: \"high\"` again."
        ));
        assert!(needs_continuation(
            "I’ll make the new silent auto-restart path count as a fresh request for `once` parameters, while leaving normal follow-ups and tool rounds unchanged."
        ));
        assert!(needs_continuation(
            "The `once` check is currently tied only to `request_count == 0`. I’ll introduce a separate “restart request” flag through the existing sender."
        ));
        assert!(needs_continuation(
            "Validation is green. I’m doing one final diff review to ensure the fix affects only silent auto-restarts."
        ));
    }

    #[test]
    fn results_that_merely_mention_intent_do_not_continue() {
        // A real result whose closing sentence also names the action:
        // the completion signal must win, or these would loop forever.
        assert!(!needs_continuation(
            "I'm adding the guard clause and all 45 tests pass."
        ));
        assert!(!needs_continuation("The build is clean and all 45 tests pass."));
        assert!(!needs_continuation(
            "I fixed the off-by-one and the diff is in place."
        ));
        // A completion report must not be re-triggered by the tightened
        // result signals.
        assert!(!needs_continuation("All 274 tests pass, 0 failed."));
        assert!(!needs_continuation(
            "The edit is applied and the file is saved."
        ));
        assert!(!needs_continuation("The refactor is done and the build is clean."));
        assert!(!needs_continuation(
            "Implemented both restart fixes. **274 tests passed, 0 failed, 3 ignored**."
        ));
        // Earlier intent + later result: only the closing sentence counts.
        assert!(!needs_continuation(
            "I'll start by reading the parser. The bug is fixed and all tests pass."
        ));
        assert!(!needs_continuation("Let me check X. Done — summary above."));
    }

    #[test]
    fn last_sentence_splits_on_terminators() {
        use super::last_sentence;
        assert_eq!(last_sentence("one two. three four"), "three four");
        assert_eq!(last_sentence("a! b? c"), "c");
        assert_eq!(last_sentence("line one\nline two"), "line two");
        assert_eq!(last_sentence("no terminator"), "no terminator");
        assert_eq!(last_sentence(""), "");
        // Regression: `rfind` returned everything AFTER the final ".",
        // which is empty for a text ending in a period — the real closing
        // sentence was never inspected, so every Kimi stall slipped through.
        assert_eq!(last_sentence("state. i'm upgrading the test again."), "i'm upgrading the test again");
        assert_eq!(last_sentence("a. b."), "b");
    }
}

#[cfg(test)]
mod menu_focus_tests {
    use super::{App, ChatMessage, Focus, InputMode, common_prefix};
    use crate::config::Config;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn test_app() -> App {
        let cfg = Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..Config::default()
        };
        App::new(cfg)
    }

    #[test]
    fn esc_leaves_menu_input_mode() {
        // Regression (found by pty_acid_rustama_in_rustama): Esc closed
        // the menu widget but left input_mode on Menu — keystrokes kept
        // being routed to the invisible menu and typed text was
        // swallowed while the keybar kept showing the menu hints.
        let mut app = test_app();
        app.handle_global_key(KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE));
        assert_eq!(app.input_mode, InputMode::Menu);
        assert!(app.main_menu.is_open());
        app.handle_global_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.main_menu.is_open());
        assert_ne!(app.input_mode, InputMode::Menu);
        // Typed text reaches the input box again.
        app.handle_global_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(app.textarea.lines().join(""), "x");
    }


    #[test]
    fn common_prefix_never_splits_chars() {
        // '₹' and '─' share the leading byte E2 but differ at byte 1 —
        // the byte-level match length lands inside '₹'. Must back off to
        // a char boundary instead of panicking on the slice.
        let items = vec!["₹abc".to_string(), "─xyz".to_string()];
        assert_eq!(common_prefix(&items), "");
        let items = vec!["model-a".to_string(), "model-b".to_string()];
        assert_eq!(common_prefix(&items), "model-");
    }

    #[test]
    fn stop_request_commits_partial_and_unblocks() {
        // F7 "Stop": partial streamed text is committed to history with
        // a stopped marker, the turn is unblocked immediately, and the
        // cancel flag is raised for the request thread.
        let mut app = test_app();
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (_tx, rx) = std::sync::mpsc::channel();
        app.response_rx = Some(rx);
        app.request_cancel = Some(flag.clone());
        app.is_loading = true;
        app.retrying = true;
        app.streaming_text = "partial answer".to_string();
        app.streaming_thinking = "partial thinking".to_string();

        app.stop_request();

        assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!app.is_loading);
        assert!(!app.retrying);
        assert!(app.response_rx.is_none());
        assert!(app.request_cancel.is_none());
        assert!(app.streaming_text.is_empty());
        assert!(app.streaming_thinking.is_empty());
        let has_assistant = app
            .messages
            .iter()
            .any(|m| matches!(m, ChatMessage::Assistant { text: t, .. } if t == "partial answer"));
        let has_thinking = app
            .messages
            .iter()
            .any(|m| matches!(m, ChatMessage::Thinking { text: t, .. } if t == "partial thinking"));
        let has_marker = app
            .messages
            .iter()
            .any(|m| matches!(m, ChatMessage::App { text: t, .. } if t.contains("Stopped by user")));
        assert!(has_assistant, "partial answer committed");
        assert!(has_thinking, "partial thinking committed");
        assert!(has_marker, "stopped marker pushed");
    }

    #[test]
    fn stop_request_idle_is_noop() {
        // F7 with nothing in flight must not touch history or state.
        let mut app = test_app();
        let msg_count = app.messages.len();
        app.stop_request();
        assert_eq!(app.messages.len(), msg_count);
        assert!(app.status_message.contains("Nothing to stop"));
        assert!(!app.is_loading);
    }

    #[test]
    fn f7_stops_in_flight_request() {
        // The F7 key routes to stop_request even while busy.
        let mut app = test_app();
        let (_tx, rx) = std::sync::mpsc::channel();
        app.response_rx = Some(rx);
        app.is_loading = true;
        app.handle_global_key(KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE));
        assert!(!app.is_loading);
        assert!(app.response_rx.is_none());
        assert!(
            app.messages
                .iter()
                .any(|m| matches!(m, ChatMessage::App { text: t, .. } if t.contains("Stopped by user")))
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{StreamChunk, retry_countdown, send_with_retry};
    use std::sync::atomic::AtomicBool;

    #[test]
    fn retry_countdown_sends_correct_messages() {
        use std::sync::mpsc;
        let (tx, rx) = mpsc::channel();
        retry_countdown("Test error", 3, Some(5), 0, 3, &tx, false, "", "", &AtomicBool::new(false));
        drop(tx);
        let msgs: Vec<String> = rx
            .iter()
            .filter_map(|m| match m {
                StreamChunk::StatusTick(s) => Some(s),
                _ => None,
            })
            .collect();
        assert_eq!(
            msgs.len(),
            3,
            "should have 3 ticks for 3s delay: {:?}",
            msgs
        );
        assert!(msgs[0].contains("1/3s (attempt 1/3)"), "got: {}", msgs[0]);
        assert!(msgs[1].contains("2/3s (attempt 1/3)"), "got: {}", msgs[1]);
        assert!(msgs[2].contains("3/3s (attempt 1/3)"), "got: {}", msgs[2]);
    }

    #[test]
    fn retry_countdown_no_detail() {
        use std::sync::mpsc;
        let (tx, rx) = mpsc::channel();
        retry_countdown("Rate limited (429)", 2, None, 1, 3, &tx, false, "", "", &AtomicBool::new(false));
        drop(tx);
        let msgs: Vec<String> = rx
            .iter()
            .filter_map(|m| match m {
                StreamChunk::StatusTick(s) => Some(s),
                _ => None,
            })
            .collect();
        assert!(
            msgs.iter().any(|m| m.contains("attempt 2/3")),
            "should show correct attempt: {:?}",
            msgs
        );
    }

    #[test]
    fn mock_server_429_flow() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        std::thread::spawn(move || {
            for i in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                assert!(n > 0, "expected a request from the client");
                if i < 2 {
                    let body = r#"{"error": {"message": "quota exceeded"}}"#;
                    // `Connection: close` forces the client to dial a fresh
                    // connection per attempt — otherwise reqwest's connection
                    // pooling races with this scripted accept loop and the
                    // outcome of attempt 2 becomes nondeterministic.
                    let resp = format!(
                        "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nRetry-After: 1\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                } else {
                    drop(stream);
                }
            }
        });

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            let client = reqwest::Client::new();
            let (tx, rx) = std::sync::mpsc::channel();
            let body = serde_json::json!({"model": "test"});
            let url = format!("http://{}/api/chat", addr);
            let result = send_with_retry(
                &client,
                reqwest::Method::POST,
                &url,
                None,
                &body,
                2,
                &tx,
                false,
                "",
                "test",
                &AtomicBool::new(false),
            )
            .await;
            drop(tx);
            let msgs: Vec<String> = rx
                .iter()
                .filter_map(|m| match m {
                    StreamChunk::StatusTick(s) => Some(s),
                    _ => None,
                })
                .collect();
            assert!(
                matches!(result, super::SendOutcome::Error(_)),
                "should fail after retries + server error"
            );
            assert!(
                msgs.iter().any(|m| m.contains("attempt 1/2")),
                "should show attempt count: {:?}",
                msgs
            );
            assert!(
                msgs.iter().any(|m| m.contains("attempt 2/2")),
                "should show second attempt: {:?}",
                msgs
            );
        });
    }

    #[test]
    fn overloaded_503_waits_two_minutes_and_resends_same_request() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut bodies = Vec::new();
            for attempt in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut buf = [0u8; 4096];
                let header_end = loop {
                    let n = stream.read(&mut buf).unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&buf[..n]);
                    if let Some(pos) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let headers = String::from_utf8_lossy(&request[..header_end]);
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap();
                while request.len() < header_end + content_length {
                    let n = stream.read(&mut buf).unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&buf[..n]);
                }
                bodies.push(request[header_end..header_end + content_length].to_vec());
                let (status, response_body) = if attempt == 0 {
                    ("503 Service Unavailable", r#"{"message":"router queue max_wait_ms limit reached","type":"Overloaded","code":503}"#)
                } else {
                    ("200 OK", r#"{"done":true}"#)
                };
                write!(
                    stream,
                    "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status,
                    response_body.len(),
                    response_body
                )
                .unwrap();
            }
            bodies
        });

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (tx, rx) = std::sync::mpsc::channel();
            let result = send_with_retry(
                &reqwest::Client::new(),
                reqwest::Method::POST,
                &format!("http://{}/v1/chat/completions", addr),
                None,
                &serde_json::json!({"model": "test", "messages": [{"role": "user", "content": "continue"}]}),
                0,
                &tx,
                false,
                "",
                "test",
                &AtomicBool::new(false),
            )
            .await;
            assert!(matches!(result, super::SendOutcome::Response(_)), "result was not a response");
            drop(tx);
            let ticks: Vec<String> = rx
                .iter()
                .filter_map(|message| match message {
                    StreamChunk::StatusTick(text) => Some(text),
                    _ => None,
                })
                .collect();
            assert!(ticks.iter().any(|text| text.contains("Model overloaded (503)")), "{ticks:?}");
            // cfg(test) caps the actual sleep at 3s; production requests
            // use the full 120-second countdown.
            assert_eq!(ticks.first().map(String::as_str), Some("⏳ Model overloaded (503) — 1/3s (attempt 1)"));
        });
        let bodies = server.join().unwrap();
        assert_eq!(bodies.len(), 2);
        assert_eq!(bodies[0], bodies[1], "overload retry must resend the same body");
    }

    #[test]
    fn retry_countdown_actually_waits() {
        use std::sync::mpsc;
        use std::time::Instant;
        let (tx, rx) = mpsc::channel();
        let start = Instant::now();
        retry_countdown("Test", 3, None, 0, 3, &tx, false, "", "", &AtomicBool::new(false));
        let elapsed = start.elapsed().as_secs();
        drop(tx);
        let _: Vec<_> = rx.iter().collect();
        assert!(elapsed >= 2, "expected >=2s wait, got {}s", elapsed);
        assert!(elapsed <= 4, "expected <=4s wait, got {}s", elapsed);
    }

    #[test]
    fn retry_countdown_aborts_on_cancel() {
        // F7 "Stop" during retry backoff: the countdown returns within
        // ~1s of the flag being raised and reports the cancellation.
        use std::sync::Arc;
        use std::sync::atomic::Ordering;
        use std::sync::mpsc;
        use std::time::Instant;
        let (tx, _rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            flag.store(true, Ordering::Relaxed);
        });
        let start = Instant::now();
        let cancelled = retry_countdown("Test", 60, None, 0, 3, &tx, false, "", "", &cancel);
        let elapsed = start.elapsed();
        assert!(cancelled, "countdown must report the cancellation");
        assert!(
            elapsed >= std::time::Duration::from_secs(1) && elapsed.as_secs() <= 4,
            "should abort ~1 tick after the flag: {:?}",
            elapsed
        );
    }

    // --- TerminalBuffer cursor arithmetic tests ---

    use super::TerminalBuffer;

    fn make_buffer(content: &str, total: u64, start_offset: u64) -> TerminalBuffer {
        TerminalBuffer {
            content: content.to_string(),
            total_bytes_written: total,
            buffer_start_offset: start_offset,
        }
    }

    #[test]
    fn cursor_empty_read_no_cursor() {
        let b = make_buffer("", 0, 0);
        let result = b.read_incremental(None);
        assert_eq!(result["output"].as_str().unwrap(), "");
        assert_eq!(result["cursor"].as_u64().unwrap(), 0);
        assert!(!result["gap"].as_bool().unwrap());
    }

    #[test]
    fn cursor_empty_read_with_cursor() {
        let b = make_buffer("", 0, 0);
        let result = b.read_incremental(Some(0));
        assert_eq!(result["output"].as_str().unwrap(), "");
        assert_eq!(result["cursor"].as_u64().unwrap(), 0);
    }

    #[test]
    fn cursor_read_no_cursor_returns_tail() {
        let b = make_buffer("hello world", 11, 0);
        let result = b.read_incremental(None);
        assert_eq!(result["output"].as_str().unwrap(), "hello world");
        assert_eq!(result["cursor"].as_u64().unwrap(), 11);
    }

    #[test]
    fn cursor_incremental_returns_only_new() {
        let b = make_buffer("abcxyz", 6, 0);
        let result = b.read_incremental(Some(3));
        assert_eq!(result["output"].as_str().unwrap(), "xyz");
        assert_eq!(result["cursor"].as_u64().unwrap(), 6);
        assert!(!result["gap"].as_bool().unwrap());
    }

    #[test]
    fn cursor_at_end_returns_empty() {
        let b = make_buffer("abc", 3, 0);
        let result = b.read_incremental(Some(3));
        assert_eq!(result["output"].as_str().unwrap(), "");
        assert_eq!(result["cursor"].as_u64().unwrap(), 3);
    }

    #[test]
    fn cursor_past_end_returns_error() {
        let b = make_buffer("abc", 3, 0);
        let result = b.read_incremental(Some(100));
        assert_eq!(result["output"].as_str().unwrap(), "");
        assert_eq!(result["cursor"].as_u64().unwrap(), 3);
        assert!(
            result["error"].as_str().is_some(),
            "should have error for out-of-range cursor"
        );
    }

    #[test]
    fn cursor_evicted_returns_gap() {
        // Buffer started at offset 1000, content is "xyz" (3 bytes), total written 1003
        // Asking for cursor=500 which is before buffer_start_offset=1000
        let b = make_buffer("xyz", 1003, 1000);
        let result = b.read_incremental(Some(500));
        assert_eq!(result["output"].as_str().unwrap(), "xyz");
        assert_eq!(result["cursor"].as_u64().unwrap(), 1003);
        assert!(result["gap"].as_bool().unwrap());
    }

    #[test]
    fn cursor_at_buffer_start_returns_all() {
        let b = make_buffer("abc", 1003, 1000);
        let result = b.read_incremental(Some(1000));
        assert_eq!(result["output"].as_str().unwrap(), "abc");
        assert!(!result["gap"].as_bool().unwrap());
    }

    #[test]
    fn cursor_exact_boundary_after_drain() {
        // Simulate: wrote 10000 bytes, drained 5000 from front
        // Buffer now holds bytes 5000..10000, content length = 5000
        let content = "x".repeat(5000);
        let b = make_buffer(&content, 10000, 5000);
        let result = b.read_incremental(Some(5000));
        assert_eq!(result["output"].as_str().unwrap().len(), 5000);
        assert_eq!(result["cursor"].as_u64().unwrap(), 10000);
        assert!(!result["gap"].as_bool().unwrap());
    }

    #[test]
    fn cursor_just_before_buffer_start_is_gap() {
        let content = "x".repeat(5000);
        let b = make_buffer(&content, 10000, 5000);
        let result = b.read_incremental(Some(4999));
        assert!(result["gap"].as_bool().unwrap());
        assert_eq!(result["cursor"].as_u64().unwrap(), 10000);
    }

    #[test]
    fn cursor_monotonic_across_multiple_reads() {
        let mut b = make_buffer("aaaa", 4, 0);
        let r1 = b.read_incremental(None);
        let c1 = r1["cursor"].as_u64().unwrap();

        b.content.push_str("bbbb");
        b.total_bytes_written = 8;
        let r2 = b.read_incremental(Some(c1));
        let c2 = r2["cursor"].as_u64().unwrap();

        assert_eq!(r2["output"].as_str().unwrap(), "bbbb");
        assert!(c2 > c1, "cursor must be monotonic: {} <= {}", c2, c1);
    }

    #[test]
    fn terminal_open_output_captured() {
        use super::TerminalState;
        let mut ts = TerminalState::new();
        let result = ts.open("echo CAPTURE_MARKER_42");
        assert!(
            result.contains("Terminal opened"),
            "open should succeed: {}",
            result
        );

        // Wait for the command to finish (echo is fast, but give it time)
        std::thread::sleep(std::time::Duration::from_millis(700));

        let r = ts.read_buffer_incremental(None);
        let output = r["output"].as_str().unwrap();
        assert!(
            output.contains("CAPTURE_MARKER_42"),
            "terminal_open command output should be in buffer, got: {}",
            output
        );
        assert!(
            r["cursor"].as_u64().unwrap() > 0,
            "cursor should have advanced past the output"
        );
        // The rendered screen must also carry the marker.
        assert!(
            r["screen"].as_str().unwrap().contains("CAPTURE_MARKER_42"),
            "screen should contain marker: {}",
            r["screen"].as_str().unwrap()
        );

        // Read again with cursor — should get empty (nothing new)
        let cursor = r["cursor"].as_u64().unwrap();
        let r2 = ts.read_buffer_incremental(Some(cursor));
        assert_eq!(r2["output"].as_str().unwrap(), "");

        ts.close();
    }

    #[test]
    fn terminal_cursor_continuous_across_send() {
        use super::TerminalState;
        let mut ts = TerminalState::new();
        let result = ts.open("echo BEFORE_SEND");
        assert!(result.contains("Terminal opened"), "open: {}", result);

        std::thread::sleep(std::time::Duration::from_millis(700));

        let r1 = ts.read_buffer_incremental(None);
        let cursor_before = r1["cursor"].as_u64().unwrap();
        assert!(cursor_before > 0, "should have output from open command");
        assert!(
            r1["output"].as_str().unwrap().contains("BEFORE_SEND"),
            "open command output: {}",
            r1["output"].as_str().unwrap()
        );

        // Send more input (with an explicit Enter — send_input appends
        // nothing) — same process, same buffer, cursor must remain valid
        let send_result = ts.send_input("echo AFTER_SEND\r");
        assert!(send_result.starts_with("Sent:"), "send: {}", send_result);

        std::thread::sleep(std::time::Duration::from_millis(700));

        // Incremental read from old cursor — must return only new bytes
        let r2 = ts.read_buffer_incremental(Some(cursor_before));
        let new_output = r2["output"].as_str().unwrap();
        assert!(
            new_output.contains("AFTER_SEND"),
            "incremental read after send should contain AFTER_SEND, got: {}",
            new_output
        );

        // Cursor must have advanced — never reset to 0
        let cursor_after = r2["cursor"].as_u64().unwrap();
        assert!(
            cursor_after > cursor_before,
            "cursor must advance: {} <= {}",
            cursor_after,
            cursor_before
        );

        // Full snapshot must contain both outputs
        let r3 = ts.read_buffer_incremental(None);
        let full = r3["output"].as_str().unwrap();
        assert!(
            full.contains("BEFORE_SEND"),
            "full snapshot missing open output: {}",
            full
        );
        assert!(
            full.contains("AFTER_SEND"),
            "full snapshot missing send output: {}",
            full
        );

        ts.close();
    }

    #[test]
    fn pty_interactive_readline_editing() {
        // A PTY honours readline control characters: type garbage, erase it
        // with backspace (0x7f), then run the real command. With pipes this
        // would send the literal bytes to the program.
        use super::TerminalState;
        let mut ts = TerminalState::new();
        let result = ts.open("");
        assert!(result.contains("Terminal opened"), "open: {}", result);
        std::thread::sleep(std::time::Duration::from_millis(500));

        ts.send_raw("echo GARBAGE\x7f\x7f\x7f\x7f\x7f\x7f\x7fPTY_OK")
            .expect("send_raw");
        std::thread::sleep(std::time::Duration::from_millis(700));

        let r = ts.read_buffer_incremental(None);
        let screen = r["screen"].as_str().unwrap();
        assert!(
            screen.contains("PTY_OK"),
            "screen should show the edited command result: {}",
            screen
        );
        ts.close();
    }

    #[test]
    fn pty_answers_cursor_query_without_ui_loop() {
        // Regression: crossterm-based children (Rustama itself!) query
        // the cursor position (ESC[6n) at startup and abort if no reply
        // arrives within their 2s window. The reply must be written by
        // the READER thread as soon as it parses the query — the UI
        // loop's flush_replies() cannot be relied upon (it is blocked
        // while tool calls execute on the main thread). This test never
        // calls flush_replies().
        use super::TerminalState;
        let mut ts = TerminalState::new();
        // bash sends ESC[6n, then reads the reply (up to the 'R'
        // terminator) with a 3s timeout. The OK marker prints only if
        // the reply arrived; the MISSING marker if it did not.
        let result = ts.open(
            "printf '\\033[6n'; read -r -t 3 -d 'R' reply && \
             echo CURSOR_REPLY_OK || echo CURSOR_REPLY_MISSING",
        );
        assert!(result.contains("Terminal opened"), "open: {}", result);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut screen = String::new();
        while std::time::Instant::now() < deadline {
            // NB: no flush_replies() — the reader thread answers alone.
            let r = ts.read_buffer_incremental(None);
            screen = r["screen"].as_str().unwrap_or("").to_string();
            if screen.contains("CURSOR_REPLY_OK") || screen.contains("CURSOR_REPLY_MISSING") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(
            screen.contains("CURSOR_REPLY_OK"),
            "ESC[6n reply must come from the reader thread, got: {:?}",
            screen
        );
        ts.close();
    }

    #[test]
    fn pty_reports_tty_to_child() {
        // Programs check isatty() to decide on interactivity. Inside our PTY
        // the answer must be yes — this is what makes REPLs and TUIs work.
        use super::TerminalState;
        let mut ts = TerminalState::new();
        let result = ts.open("[ -t 0 ] && echo STDIN_IS_TTY || echo STDIN_NOT_TTY");
        assert!(result.contains("Terminal opened"), "open: {}", result);
        std::thread::sleep(std::time::Duration::from_millis(700));

        let r = ts.read_buffer_incremental(None);
        let screen = r["screen"].as_str().unwrap();
        assert!(
            screen.contains("STDIN_IS_TTY"),
            "child stdin should be a tty: {}",
            screen
        );
        ts.close();
    }

    #[test]
    fn pty_fullscreen_app_screen_model() {
        // Full-screen apps draw with cursor-positioning escapes; the vt100
        // screen model must resolve them into placed text (a linear log
        // cannot). `clear` + absolute cursor addressing is the minimal case.
        use super::TerminalState;
        let mut ts = TerminalState::new();
        let result = ts.open("clear; printf '\\033[3;10HTOP_LEFT_MARK'");
        assert!(result.contains("Terminal opened"), "open: {}", result);
        std::thread::sleep(std::time::Duration::from_millis(700));

        let r = ts.read_buffer_incremental(None);
        let screen = r["screen"].as_str().unwrap();
        assert!(
            screen.contains("TOP_LEFT_MARK"),
            "screen should contain positioned text: {:?}",
            screen
        );
        // Row 2 (0-based) must hold the mark starting at col 9 — proof the
        // cursor positioning was interpreted, not just logged.
        let line3 = screen.lines().nth(2).unwrap_or("");
        assert!(
            line3.contains("TOP_LEFT_MARK"),
            "mark must be on screen row 3: {:?}",
            line3
        );
        ts.close();
    }

    #[test]
    fn pty_resize_keeps_screen() {
        use super::TerminalState;
        let mut ts = TerminalState::new();
        let result = ts.open("echo RESIZE_MARKER");
        assert!(result.contains("Terminal opened"), "open: {}", result);
        std::thread::sleep(std::time::Duration::from_millis(700));

        ts.resize(60, 20);
        let r = ts.read_buffer_incremental(None);
        assert!(
            r["screen"].as_str().unwrap().contains("RESIZE_MARKER"),
            "screen must survive resize: {}",
            r["screen"].as_str().unwrap()
        );
        ts.close();
    }

    #[test]
    fn key_events_map_to_terminal_bytes() {
        use super::key_to_pty_bytes;
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let ev = |code, modifiers| KeyEvent::new(code, modifiers);
        // Normal (shell) mode: arrows/Home/End use the CSI forms.
        let k = |code, modifiers| key_to_pty_bytes(&ev(code, modifiers), false);
        assert_eq!(k(KeyCode::Char('a'), KeyModifiers::NONE).as_deref(), Some("a"));
        assert_eq!(
            k(KeyCode::Char('c'), KeyModifiers::CONTROL).as_deref(),
            Some("\x03"),
            "Ctrl+C -> ETX"
        );
        assert_eq!(
            k(KeyCode::Char('d'), KeyModifiers::CONTROL).as_deref(),
            Some("\x04"),
            "Ctrl+D -> EOT"
        );
        assert_eq!(k(KeyCode::Enter, KeyModifiers::NONE).as_deref(), Some("\r"));
        assert_eq!(
            k(KeyCode::Backspace, KeyModifiers::NONE).as_deref(),
            Some("\x7f")
        );
        assert_eq!(k(KeyCode::Up, KeyModifiers::NONE).as_deref(), Some("\x1b[A"));
        assert_eq!(k(KeyCode::Down, KeyModifiers::NONE).as_deref(), Some("\x1b[B"));
        assert_eq!(
            k(KeyCode::Right, KeyModifiers::NONE).as_deref(),
            Some("\x1b[C")
        );
        assert_eq!(k(KeyCode::Left, KeyModifiers::NONE).as_deref(), Some("\x1b[D"));
        assert_eq!(k(KeyCode::Home, KeyModifiers::NONE).as_deref(), Some("\x1b[H"));
        assert_eq!(k(KeyCode::End, KeyModifiers::NONE).as_deref(), Some("\x1b[F"));
        assert_eq!(k(KeyCode::F(1), KeyModifiers::NONE).as_deref(), Some("\x1bOP"));
        assert_eq!(
            k(KeyCode::Delete, KeyModifiers::NONE).as_deref(),
            Some("\x1b[3~")
        );
        assert_eq!(
            k(KeyCode::Char('x'), KeyModifiers::ALT).as_deref(),
            Some("\x1bx"),
            "Alt prefixes ESC"
        );
        assert_eq!(
            k(KeyCode::Tab, KeyModifiers::SHIFT).as_deref(),
            Some("\x1b[Z"),
            "Shift+Tab -> backtab"
        );
    }

    #[test]
    fn decode_terminal_escapes_converts_control_sequences() {
        use super::decode_terminal_escapes;

        // Arrow keys, control chars, and F-keys encoded as \uXXXX must turn
        // into real bytes — otherwise terminal_send writes the literal text.
        assert_eq!(decode_terminal_escapes("\\u001b[A"), "\x1b[A");
        assert_eq!(decode_terminal_escapes("\\u001b[B"), "\x1b[B");
        assert_eq!(decode_terminal_escapes("\\u001b[C"), "\x1b[C");
        assert_eq!(decode_terminal_escapes("\\u001b[D"), "\x1b[D");
        assert_eq!(decode_terminal_escapes("\\u0003"), "\x03");
        assert_eq!(decode_terminal_escapes("\\u0004"), "\x04");
        assert_eq!(decode_terminal_escapes("\\u001bOP"), "\x1bOP");
        assert_eq!(decode_terminal_escapes("\\u001b[5~"), "\x1b[5~");
        assert_eq!(decode_terminal_escapes("\\u001b[15~"), "\x1b[15~");
    }

    #[test]
    fn decode_terminal_escapes_handles_basic_and_literal() {
        use super::decode_terminal_escapes;

        // Simple escapes.
        assert_eq!(decode_terminal_escapes("a\\tb"), "a\tb");
        assert_eq!(decode_terminal_escapes("a\\nb"), "a\nb");
        assert_eq!(decode_terminal_escapes("a\\rb"), "a\rb");
        assert_eq!(decode_terminal_escapes("a\\\\b"), "a\\b");
        // Plain text passes through unchanged.
        assert_eq!(decode_terminal_escapes("hello world"), "hello world");
        // Unknown escape is left as-is (backslash + char).
        assert_eq!(decode_terminal_escapes("a\\zb"), "a\\zb");
        // Braced form.
        assert_eq!(decode_terminal_escapes("\\u{1f600}"), "😀");
    }

    #[test]
    fn key_events_application_cursor_mode() {
        // The CSI forms either do nothing or decode as unrelated keys
        // (CSI Right decodes as F2/Setup inside htop).
        use super::key_to_pty_bytes;
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let ev = |code, modifiers| KeyEvent::new(code, modifiers);
        let k = |code, modifiers| key_to_pty_bytes(&ev(code, modifiers), true);
        assert_eq!(k(KeyCode::Up, KeyModifiers::NONE).as_deref(), Some("\x1bOA"));
        assert_eq!(k(KeyCode::Down, KeyModifiers::NONE).as_deref(), Some("\x1bOB"));
        assert_eq!(
            k(KeyCode::Right, KeyModifiers::NONE).as_deref(),
            Some("\x1bOC")
        );
        assert_eq!(k(KeyCode::Left, KeyModifiers::NONE).as_deref(), Some("\x1bOD"));
        assert_eq!(k(KeyCode::Home, KeyModifiers::NONE).as_deref(), Some("\x1bOH"));
        assert_eq!(k(KeyCode::End, KeyModifiers::NONE).as_deref(), Some("\x1bOF"));
        // Application mode only changes the six cursor-editing keys.
        assert_eq!(k(KeyCode::Char('a'), KeyModifiers::NONE).as_deref(), Some("a"));
        assert_eq!(k(KeyCode::Enter, KeyModifiers::NONE).as_deref(), Some("\r"));
        assert_eq!(k(KeyCode::F(2), KeyModifiers::NONE).as_deref(), Some("\x1bOQ"));
        assert_eq!(
            k(KeyCode::Delete, KeyModifiers::NONE).as_deref(),
            Some("\x1b[3~")
        );
    }

    #[test]
    fn pty_send_input_appends_nothing() {
        // Regression: send_input must write exactly the bytes given —
        // the caller (the terminal_send tool, i.e. the model) decides
        // whether to press Enter. Previously a "\r" was auto-appended
        // whenever the input contained printable bytes, which turned
        // batched arrow keys (ESC O B — 'O' and 'B' are printable!)
        // into an unwanted Enter press in TUI apps like mc.
        use super::TerminalState;
        let mut ts = TerminalState::new();
        let result = ts.open("");
        assert!(result.contains("Terminal opened"), "open: {}", result);
        std::thread::sleep(std::time::Duration::from_millis(500));

        // Type a command without Enter: it must sit on the command line
        // (tty echo shows it once) and NOT execute (which would print
        // the marker a second time as command output).
        ts.send_input("echo NO_AUTO_ENTER");
        std::thread::sleep(std::time::Duration::from_millis(700));
        let r = ts.read_buffer_incremental(None);
        let output = r["output"].as_str().unwrap();
        let count = output.matches("NO_AUTO_ENTER").count();
        assert_eq!(
            count, 1,
            "command must not execute without an explicit Enter (marker x{}): {}",
            count, output
        );

        // An explicit Enter runs it: the marker now appears twice (the
        // echoed command line plus the echo output).
        ts.send_input("\r");
        std::thread::sleep(std::time::Duration::from_millis(700));
        let r = ts.read_buffer_incremental(None);
        let output = r["output"].as_str().unwrap();
        let count = output.matches("NO_AUTO_ENTER").count();
        assert!(
            count >= 2,
            "explicit Enter must run the command (marker x{}): {}",
            count, output
        );
        ts.close();
    }

    #[test]
    fn application_cursor_tracks_decckm() {
        // The flag must follow the child's own mode change: ESC[?1h on,
        // ESC[?1l back off. Feed the mode change through the real PTY so
        // the vt100 parser sees exactly what a full-screen app emits.
        use super::TerminalState;
        let mut ts = TerminalState::new();
        let result = ts.open("");
        assert!(result.contains("Terminal opened"), "open: {}", result);
        std::thread::sleep(std::time::Duration::from_millis(500));

        assert!(
            !ts.application_cursor(),
            "shell must start in normal cursor mode"
        );
        ts.send_input("printf '\\033[?1h'\r");
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(
            ts.application_cursor(),
            "ESC[?1h must switch the parser to application cursor mode"
        );
        ts.send_input("printf '\\033[?1l'\r");
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(
            !ts.application_cursor(),
            "ESC[?1l must switch back to normal cursor mode"
        );
        ts.close();
    }

    /// Full acid test: real interactive programs through the PTY — a REPL,
    /// readline history, a full-screen pager, and Rustama itself driven
    /// with raw keystrokes. Ignored by default (slow, spawns processes);
    /// run with: cargo test --release pty_acid -- --ignored --nocapture
    #[test]
    #[ignore]
    fn pty_acid_interactive_programs() {
        use super::TerminalState;
        let wait = |ms: u64| std::thread::sleep(std::time::Duration::from_millis(ms));
        let mut ts = TerminalState::new();
        ts.resize(100, 30);

        let r = ts.open("");
        assert!(r.contains("Terminal opened"), "{}", r);
        wait(500);

        // 1. python3 REPL — impossible with pipes
        ts.send_input("python3 -q\r");
        wait(900);
        ts.send_input("print('REPL_' + 'WORKS')\r");
        wait(900);
        let screen = ts.read_buffer_incremental(None);
        let screen = screen["screen"].as_str().unwrap().to_string();
        assert!(screen.contains("REPL_WORKS"), "python repl failed:\n{}", screen);

        // 2. Ctrl+C interrupt, then leave the REPL
        ts.send_raw("\x03").unwrap();
        wait(300);
        ts.send_input("exit()\r");
        wait(500);

        // 3. readline up-arrow history in bash
        ts.send_input("echo HISTORY_ONE\r");
        wait(400);
        ts.send_raw("\x1b[A").unwrap();
        wait(300);
        let screen = ts.read_buffer_incremental(None);
        let screen = screen["screen"].as_str().unwrap().to_string();
        assert!(
            screen.matches("HISTORY_ONE").count() >= 2,
            "up-arrow history failed:\n{}",
            screen
        );
        ts.send_raw("\x03").unwrap();
        wait(300);

        // 4. full-screen pager
        ts.send_input("seq 1 100 > /tmp/seq_rustama_test.txt; less /tmp/seq_rustama_test.txt\r");
        wait(800);
        let screen = ts.read_buffer_incremental(None);
        let screen = screen["screen"].as_str().unwrap().to_string();
        assert!(
            screen.contains("seq_rustama_test.txt"),
            "less didn't open:\n{}",
            screen
        );
        ts.send_raw("q").unwrap();
        wait(400);

        ts.close();
    }

    /// Rustama running inside its own embedded terminal: verifies the whole
    /// stack (PTY + vt100 + key encoding) can host a full-screen crossterm
    /// TUI and drive it with keystrokes. Needs a release binary; run with:
    ///   cargo build --release && cargo test --release pty_acid_rustama -- --ignored --nocapture
    #[test]
    #[ignore]
    fn pty_acid_rustama_in_rustama() {
        use super::TerminalState;
        let wait = |ms: u64| std::thread::sleep(std::time::Duration::from_millis(ms));
        let bin = format!("{}/target/release/rustama", env!("CARGO_MANIFEST_DIR"));
        assert!(
            std::path::Path::new(&bin).exists(),
            "build the release binary first: cargo build --release"
        );

        let mut ts = TerminalState::new();
        ts.resize(100, 30);
        let r = ts.open("");
        assert!(r.contains("Terminal opened"), "{}", r);
        wait(500);

        // Launch the inner Rustama. Wait until its UI is actually on
        // screen before sending anything else: crossterm drains pending
        // input while enabling raw mode, so keystrokes sent during init
        // are silently lost (the "typed text didn't land" race).
        ts.send_input(&format!("{}\r", bin));
        let screen = ts.wait_for_screen("Rustama", std::time::Duration::from_secs(10));
        assert!(
            screen.contains("F9") || screen.contains("Menu") || screen.contains("Rustama"),
            "inner rustama didn't render its UI:\n{}",
            screen
        );

        // F9 opens the inner menu.
        ts.send_raw("\x1b[20~").unwrap();
        let screen = ts.wait_for_screen("Load", std::time::Duration::from_secs(3));
        assert!(
            screen.contains("Load") || screen.contains("Save") || screen.contains("Exit"),
            "F9 menu didn't open in inner rustama:\n{}",
            screen
        );

        // A bare ESC closes the menu. Regression test: send_input must
        // write exactly these bytes — a glued-on trailing newline would
        // break the key (and decode as Ctrl+J elsewhere).
        ts.send_input("\x1b");
        let screen = ts.wait_for_screen("Enter:Send", std::time::Duration::from_secs(3));
        assert!(
            !screen.contains("Export..."),
            "ESC didn't close the inner rustama menu:\n{}",
            screen
        );

        // Plain text lands in the input box and stays there — no Enter
        // is appended, so the message is typed but not sent.
        ts.send_input("hi from the acid test");
        let screen = ts.wait_for_screen("hi from the acid test", std::time::Duration::from_secs(5));
        assert!(
            screen.contains("hi from the acid test"),
            "typed text didn't land in the inner rustama input:\n{}",
            screen
        );

        // F10 asks to quit, 'y' confirms.
        ts.send_raw("\x1b[21~").unwrap();
        let screen = ts.wait_for_screen("uit", std::time::Duration::from_secs(3));
        assert!(
            screen.contains("uit"),
            "F10 quit dialog didn't show:\n{}",
            screen
        );
        ts.send_raw("y").unwrap();
        wait(1000);
        let screen = ts.read_buffer_incremental(None);
        let screen = screen["screen"].as_str().unwrap().to_string();
        assert!(
            !screen.contains("Confirm Quit"),
            "inner rustama didn't exit:\n{}",
            screen
        );

        ts.close();
    }
}

#[cfg(test)]
mod reasoning_tests {
    use super::*;

    fn msgs_with_thinking() -> Vec<ChatMessage> {
        vec![
            ChatMessage::user("hi".to_string()),
            ChatMessage::thinking("let me think".to_string()),
            ChatMessage::assistant("answer".to_string()),
            ChatMessage::user("again".to_string()),
        ]
    }

    #[test]
    fn assistant_thinking_of_finds_preceding_thinking() {
        let msgs = msgs_with_thinking();
        let assistant = msgs.iter().find(|m| matches!(m, ChatMessage::Assistant { .. })).unwrap();
        assert_eq!(
            assistant_thinking_of(&msgs, assistant).as_deref(),
            Some("let me think")
        );
    }

    #[test]
    fn assistant_thinking_of_none_without_thinking() {
        let msgs = vec![
            ChatMessage::user("hi".to_string()),
            ChatMessage::assistant("answer".to_string()),
        ];
        let assistant = msgs.iter().find(|m| matches!(m, ChatMessage::Assistant { .. })).unwrap();
        assert_eq!(assistant_thinking_of(&msgs, assistant), None);
    }

    #[test]
    fn ollama_body_has_think_field_for_levels_and_toggles() {
        let msgs = || vec![serde_json::json!({"role": "user", "content": "hi"})];
        let mut p = ModelParams::default();

        p.reasoning_effort = Some("high".to_string());
        let body = build_chat_body("m", None, ChatMode::Chat, &msgs(), &p, true);
        assert_eq!(body["think"], "high");

        p.reasoning_effort = Some("on".to_string());
        let body = build_chat_body("m", None, ChatMode::Chat, &msgs(), &p, true);
        assert_eq!(body["think"], true);

        p.reasoning_effort = Some("off".to_string());
        let body = build_chat_body("m", None, ChatMode::Chat, &msgs(), &p, true);
        assert_eq!(body["think"], false);

        p.reasoning_effort = None;
        let body = build_chat_body("m", None, ChatMode::Chat, &msgs(), &p, true);
        assert!(body.get("think").is_none(), "unset effort must not send think");
    }

    #[test]
    fn cloud_body_sends_reasoning_effort_levels_only() {
        let msgs = || vec![serde_json::json!({"role": "user", "content": "hi"})];
        let cloud = CloudModel {
            name: "c".to_string(),
            api_url: "https://x/api/chat".to_string(),
            api_model: "m".to_string(),
            api_key: "k".to_string(),
            params: ModelParams::default(),
            pricing: crate::config::ModelPricing::default(),
            reasoning_param: ReasoningParam::ReasoningEffort,
            provider_api: CloudProvider::default(),
        };
        let mut p = ModelParams::default();
        p.reasoning_effort = Some("medium".to_string());
        let body = build_chat_body("c", Some(&cloud), ChatMode::Chat, &msgs(), &p, true);
        assert_eq!(body["reasoning_effort"], "medium");

        // "on" is an Ollama-style toggle, not a cloud level — must not be sent.
        p.reasoning_effort = Some("on".to_string());
        let body = build_chat_body("c", Some(&cloud), ChatMode::Chat, &msgs(), &p, true);
        assert!(body.get("reasoning_effort").is_none());

        // reasoning_param=none → never sent, regardless of effort.
        let mut cloud2 = cloud.clone();
        cloud2.reasoning_param = ReasoningParam::None;
        p.reasoning_effort = Some("high".to_string());
        let body = build_chat_body("c", Some(&cloud2), ChatMode::Chat, &msgs(), &p, true);
        assert!(body.get("reasoning_effort").is_none());
        assert!(body.get("think").is_none());
    }

    #[test]
    fn reasoning_param_think_sends_boolean_think() {
        // Config-driven: any model with `reasoning_param = think` gets a
        // top-level `think` boolean instead of `reasoning_effort`.
        let msgs = || vec![serde_json::json!({"role": "user", "content": "hi"})];
        let cloud = CloudModel {
            name: "m".to_string(),
            api_url: "https://api.example.com/v1/chat/completions".to_string(),
            api_model: "some-reasoning-model".to_string(),
            api_key: "k".to_string(),
            params: ModelParams::default(),
            pricing: crate::config::ModelPricing::default(),
            reasoning_param: ReasoningParam::Think,
            provider_api: CloudProvider::default(),
        };
        let mut p = ModelParams::default();

        p.reasoning_effort = Some("high".to_string());
        let body = build_chat_body("m", Some(&cloud), ChatMode::Chat, &msgs(), &p, true);
        assert_eq!(body["think"], true, "got: {}", body);
        assert!(body.get("reasoning_effort").is_none());

        p.reasoning_effort = Some("off".to_string());
        let body = build_chat_body("m", Some(&cloud), ChatMode::Chat, &msgs(), &p, true);
        assert_eq!(body["think"], false);

        p.reasoning_effort = Some("on".to_string());
        let body = build_chat_body("m", Some(&cloud), ChatMode::Chat, &msgs(), &p, true);
        assert_eq!(body["think"], true);

        p.reasoning_effort = None;
        let body = build_chat_body("m", Some(&cloud), ChatMode::Chat, &msgs(), &p, true);
        assert!(body.get("think").is_none(), "unset effort sends nothing");
    }
}

#[cfg(test)]
mod mouse_encoding_tests {
    use super::{
        MouseButton, MouseEventKind, MouseEventSpec, MouseModifiers, encode_mouse_event,
        parse_mouse_args,
    };
    use vt100::{MouseProtocolEncoding as Enc, MouseProtocolMode as Mode};

    fn ev(kind: MouseEventKind, button: MouseButton, x: u32, y: u32) -> MouseEventSpec {
        MouseEventSpec {
            kind,
            button,
            x,
            y,
            modifiers: MouseModifiers::default(),
        }
    }

    #[test]
    fn sgr_left_click_is_press_then_release() {
        let press = encode_mouse_event(
            &ev(MouseEventKind::Press, MouseButton::Left, 10, 5),
            Mode::PressRelease,
            Enc::Sgr,
            10,
            5,
        );
        let release = encode_mouse_event(
            &ev(MouseEventKind::Release, MouseButton::Left, 10, 5),
            Mode::PressRelease,
            Enc::Sgr,
            10,
            5,
        );
        assert_eq!(press, b"\x1b[<0;10;5M".to_vec());
        assert_eq!(release, b"\x1b[<0;10;5m".to_vec());
    }

    #[test]
    fn sgr_right_click_and_modifiers() {
        let mut e = ev(MouseEventKind::Press, MouseButton::Right, 3, 8);
        e.modifiers.ctrl = true;
        e.modifiers.shift = true;
        let out = encode_mouse_event(&e, Mode::ButtonMotion, Enc::Sgr, 3, 8);
        // right = 2, shift = +4, ctrl = +16 → b = 22
        assert_eq!(out, b"\x1b[<22;3;8M".to_vec());
    }

    #[test]
    fn sgr_wheel_up_down() {
        let up = encode_mouse_event(
            &ev(MouseEventKind::Wheel, MouseButton::WheelUp, 40, 20),
            Mode::AnyMotion,
            Enc::Sgr,
            40,
            20,
        );
        let down = encode_mouse_event(
            &ev(MouseEventKind::Wheel, MouseButton::WheelDown, 40, 20),
            Mode::AnyMotion,
            Enc::Sgr,
            40,
            20,
        );
        assert_eq!(up, b"\x1b[<64;40;20M".to_vec());
        assert_eq!(down, b"\x1b[<65;40;20M".to_vec());
    }

    #[test]
    fn sgr_drag_motion_includes_motion_bit() {
        let drag = encode_mouse_event(
            &ev(MouseEventKind::Move, MouseButton::Left, 12, 6),
            Mode::ButtonMotion,
            Enc::Sgr,
            12,
            6,
        );
        // left(0) + motion(32) = 32
        assert_eq!(drag, b"\x1b[<32;12;6M".to_vec());
    }

    #[test]
    fn x10_encoding_uses_offset_bytes_and_release_code_3() {
        let press = encode_mouse_event(
            &ev(MouseEventKind::Press, MouseButton::Left, 10, 5),
            Mode::PressRelease,
            Enc::Default,
            10,
            5,
        );
        // ESC[M, b=0+32=32 (space), x=10+32=42 '*', y=5+32=37 '%'
        assert_eq!(press, vec![b'\x1b', b'[', b'M', 32, 42, 37]);

        let release = encode_mouse_event(
            &ev(MouseEventKind::Release, MouseButton::Left, 10, 5),
            Mode::PressRelease,
            Enc::Default,
            10,
            5,
        );
        // release → button code 3 → 3+32 = 35 '#'
        assert_eq!(release, vec![b'\x1b', b'[', b'M', 35, 42, 37]);
    }

    #[test]
    fn x10_high_coordinates_stay_single_byte() {
        // x=200 → 200+32=232 (≥128) must remain ONE raw byte, not UTF-8.
        let out = encode_mouse_event(
            &ev(MouseEventKind::Press, MouseButton::Left, 200, 100),
            Mode::PressRelease,
            Enc::Default,
            200,
            100,
        );
        assert_eq!(out.len(), 6, "X10 sequence is exactly 6 bytes");
        assert_eq!(out, vec![b'\x1b', b'[', b'M', 32, 232, 132]);
    }

    #[test]
    fn motion_degrades_under_press_release_mode() {
        // Under ?1000 (press-release only) a move should drop the motion
        // bit so the app sees a plain button event rather than nothing.
        let out = encode_mouse_event(
            &ev(MouseEventKind::Move, MouseButton::Left, 7, 7),
            Mode::PressRelease,
            Enc::Sgr,
            7,
            7,
        );
        assert_eq!(out, b"\x1b[<0;7;7M".to_vec());
    }

    #[test]
    fn parse_mouse_args_defaults_and_modifiers() {
        let args = serde_json::json!({"x": 4, "y": 9, "modifiers": ["ctrl", "alt"]});
        let spec = parse_mouse_args(&args, MouseEventKind::Press);
        assert_eq!(spec.x, 4);
        assert_eq!(spec.y, 9);
        assert_eq!(spec.button, MouseButton::Left, "default button is left");
        assert!(spec.modifiers.ctrl && spec.modifiers.alt && !spec.modifiers.shift);

        let move_args = serde_json::json!({"x": 1, "y": 1, "button": "right"});
        let m = parse_mouse_args(&move_args, MouseEventKind::Move);
        assert_eq!(m.button, MouseButton::Right);

        let wheel_args = serde_json::json!({"x": 2, "y": 3, "button": "down"});
        let w = parse_mouse_args(&wheel_args, MouseEventKind::Wheel);
        assert_eq!(w.button, MouseButton::WheelDown);
    }

    #[test]
    fn tool_schema_and_names_include_mouse_tools() {
        use crate::tools::{TOOL_NAMES, get_tool_definitions};
        let defs = get_tool_definitions();
        let names: Vec<&str> = defs
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        for tool in [
            "terminal_mouse_click",
            "terminal_mouse_press",
            "terminal_mouse_release",
            "terminal_mouse_move",
            "terminal_mouse_wheel",
        ] {
            assert!(names.contains(&tool), "schema missing {}", tool);
            assert!(TOOL_NAMES.contains(&tool), "TOOL_NAMES missing {}", tool);
            let def = defs
                .iter()
                .find(|t| t["function"]["name"].as_str() == Some(tool))
                .unwrap();
            assert_eq!(
                def["function"]["parameters"]["required"],
                serde_json::json!(["x", "y"]),
                "{} must require x,y",
                tool
            );
        }
    }

    #[test]
    fn terminal_read_reports_mouse_state_field() {
        use super::TerminalState;
        let mut ts = TerminalState::new();
        let r = ts.open("true");
        assert!(r.contains("Terminal opened"), "open: {}", r);
        std::thread::sleep(std::time::Duration::from_millis(400));
        let out = ts.read_buffer_incremental(None);
        // Even with no app mouse mode, the field must be present.
        assert!(out.get("mouse").is_some(), "mouse field missing: {}", out);
        assert_eq!(out["mouse"]["enabled"].as_bool().unwrap(), false);
        assert_eq!(out["mouse"]["encoding"].as_str().unwrap(), "x10");
        ts.close();
    }

    #[test]
    fn mouse_event_not_delivered_when_app_disabled_mouse() {
        use super::TerminalState;
        let mut ts = TerminalState::new();
        ts.open("true").contains("Terminal opened");
        std::thread::sleep(std::time::Duration::from_millis(400));
        // bash does not enable mouse reporting → encode returns None.
        let ev = MouseEventSpec {
            kind: MouseEventKind::Press,
            button: MouseButton::Left,
            x: 5,
            y: 5,
            modifiers: MouseModifiers::default(),
        };
        assert!(ts.encode_mouse_event(&ev).is_none());
        let out = ts.send_mouse_event(&ev);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["delivered"].as_bool().unwrap(), false);
        ts.close();
    }

    #[test]
    fn mouse_event_delivered_after_app_enables_sgr() {
        use super::TerminalState;
        let mut ts = TerminalState::new();
        ts.open("printf '\\033[?1000h\\033[?1006h'").contains("Terminal opened");
        // Give the child time to emit the DECSET sequences and the reader
        // thread time to parse them into the vt100 screen model.
        std::thread::sleep(std::time::Duration::from_millis(600));
        let state = ts.mouse_state();
        assert_eq!(
            state["encoding"].as_str().unwrap(),
            "sgr (?1006)",
            "vt100 should have tracked ?1006: {}",
            state
        );
        assert_eq!(state["enabled"].as_bool().unwrap(), true);

        let ev = MouseEventSpec {
            kind: MouseEventKind::Press,
            button: MouseButton::Left,
            x: 10,
            y: 5,
            modifiers: MouseModifiers::default(),
        };
        let encoded = ts.encode_mouse_event(&ev).expect("should encode");
        assert_eq!(encoded, b"\x1b[<0;10;5M".to_vec());

        let out = ts.send_mouse_event(&ev);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["delivered"].as_bool().unwrap(), true, "{}", out);
        ts.close();
    }
}

/// Extracts the model's native context window (tokens) from an Ollama
/// `/api/show` response.
///
/// Ollama reports the value under `model_info.<architecture>.context_length`
/// (e.g. `deepseek2.context_length`), where the architecture prefix comes
/// from `model_info.general.architecture`. Falls back to the `llama` prefix.
fn extract_context_length(json: &serde_json::Value) -> Option<u32> {
    let mi = json.get("model_info")?;
    let arch = mi
        .get("general.architecture")
        .and_then(|a| a.as_str())
        .unwrap_or("llama");
    let value = mi
        .get(format!("{}.context_length", arch))
        .or_else(|| mi.get("llama.context_length"));
    value.and_then(|v| v.as_u64()).and_then(|n| u32::try_from(n).ok())
}

/// Builds the JSON request body for a chat request, translating the
/// per-model [`ModelParams`] into the dialect the backend speaks:
/// OpenAI-style top-level fields for cloud models, Ollama `options` map +
/// top-level `think` for Ollama.
///
fn build_chat_body(
    model: &str,
    cloud_model: Option<&CloudModel>,
    mode: ChatMode,
    api_messages: &[serde_json::Value],
    params: &ModelParams,
    first_request: bool,
) -> serde_json::Value {
    // Determine the model name and whether to speak the Ollama protocol.
    // Pure Ollama models (cloud_model == None) always use Ollama format.
    // Cloud models with `provider_api = ollama` also use Ollama format.
    let model_name = cloud_model.map_or_else(|| model.to_string(), |c| c.api_model.clone());
    let is_ollama = cloud_model.map_or(true, |c| c.provider_api == CloudProvider::Ollama);

    // Cisco-style send policy for reasoning_effort (`no` / `once` prefix in
    // front of the key in the model config): `no` never sends it, `once`
    // only on the session's first request. Strict gateways like NVIDIA NIM
    // reject reasoning_effort on follow-up requests that replay reasoning
    // history (hard 400), so Mistral Large via NVIDIA is configured
    // `once reasoning_effort = high`.
    let effort: Option<&str> = match params.reasoning_effort_send {
        ParamSend::Never => None,
        ParamSend::Once if !first_request => None,
        _ => params.reasoning_effort.as_deref(),
    };

    if is_ollama {
        // Ollama protocol: `options` map + top-level `think`.
        let mut body = serde_json::json!({
            "model": model_name,
            "messages": api_messages,
            "stream": true,
        });
        if let Some(tools) = tools_for_mode(mode) {
            body["tools"] = serde_json::json!(tools);
        }
        let mut options = serde_json::json!({});
        options["temperature"] = serde_json::json!(params.temperature);
        options["top_p"] = serde_json::json!(params.top_p);
        if params.top_k > 0 {
            options["top_k"] = serde_json::json!(params.top_k);
        }
        if params.frequency_penalty != 0.0 {
            options["frequency_penalty"] = serde_json::json!(params.frequency_penalty);
        }
        if params.presence_penalty != 0.0 {
            options["presence_penalty"] = serde_json::json!(params.presence_penalty);
        }
        if let Some(seed) = params.seed {
            options["seed"] = serde_json::json!(seed);
        }
        if let Some(num_predict) = params.max_output_tokens {
            options["num_predict"] = serde_json::json!(num_predict);
        }
        if let Some(num_ctx) = params.num_ctx {
            options["num_ctx"] = serde_json::json!(num_ctx);
        }
        body["options"] = options;
        // Ollama `think`: bool toggle, or a level string for models
        // that support graded thinking (e.g. gpt-oss).
        match effort {
            Some("off" | "none" | "false") => {
                body["think"] = serde_json::json!(false);
            }
            Some("on" | "true") => {
                body["think"] = serde_json::json!(true);
            }
            Some(level @ ("low" | "medium" | "high")) => {
                body["think"] = serde_json::json!(level);
            }
            _ => {}
        }
        body
    } else {
        let cloud = cloud_model.unwrap();
        let mut body = serde_json::json!({
            "model": cloud.api_model,
            "messages": api_messages,
            "stream": true,
        });
        if let Some(max_tokens) = params.max_output_tokens {
            body["max_tokens"] = serde_json::json!(max_tokens);
        }
        if let Some(tools) = tools_for_mode(mode) {
            body["tools"] = serde_json::json!(tools);
            body["tool_choice"] =
                serde_json::json!(params.tool_choice.as_deref().unwrap_or("auto"));
        }
        body["temperature"] = serde_json::json!(params.temperature);
        body["top_p"] = serde_json::json!(params.top_p);
        if params.frequency_penalty != 0.0 {
            body["frequency_penalty"] = serde_json::json!(params.frequency_penalty);
        }
        if params.presence_penalty != 0.0 {
            body["presence_penalty"] = serde_json::json!(params.presence_penalty);
        }
        if let Some(seed) = params.seed {
            body["seed"] = serde_json::json!(seed);
        }
        // Reasoning control for cloud APIs. Which request field carries it
        // is per-model config (`reasoning_param` in models_cloud.conf):
        // `reasoning_effort` (default, levels only) or `think` (boolean).
        if let Some(effort) = effort {
            match cloud.reasoning_param {
                ReasoningParam::ReasoningEffort => {
                    if matches!(effort, "low" | "medium" | "high") {
                        body["reasoning_effort"] = serde_json::json!(effort);
                    }
                }
                ReasoningParam::Think => match effort {
                    "off" | "none" | "false" => {
                        body["think"] = serde_json::json!(false);
                    }
                    "on" | "true" | "low" | "medium" | "high" => {
                        body["think"] = serde_json::json!(true);
                    }
                    _ => {}
                },
                ReasoningParam::None => {}
            }
        }
        body
    }
}

/// Shared HTTP-send + SSE/Ollama-JSON stream-parse machinery.
///
/// Sends `api_messages` to the cloud or Ollama chat endpoint (with tools
/// attached when `agentic`), spawns a background thread with its own tokio
/// runtime, and forwards parsed `StreamChunk`s over the returned channel.
///
/// Both `send_to_ollama_async_with` (user prompt) and `send_tool_results_async`
/// (agentic tool round) build their message list and then delegate here — the
/// request/response plumbing was previously duplicated in both.
#[allow(clippy::too_many_arguments)]
fn stream_chat_request(
    api_messages: Vec<serde_json::Value>,
    mode: ChatMode,
    model: String,
    url: String,
    cloud_model: Option<CloudModel>,
    is_logging: bool,
    log_file: String,
    session_id: String,
    params: ModelParams,
    proxy: Option<String>,
    max_retries: u32,
    first_request: bool,
    cancel: Arc<AtomicBool>,
) -> mpsc::Receiver<StreamChunk> {
    let (tx, rx) = mpsc::channel();

    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            let client = build_reqwest_client(&proxy);

            let body = build_chat_body(&model, cloud_model.as_ref(), mode, &api_messages, &params, first_request);
            let (api_url, headers) = if let Some(ref cloud) = cloud_model {
                let mut headers = reqwest::header::HeaderMap::new();
                headers.insert(
                    "Authorization",
                    reqwest::header::HeaderValue::from_str(&format!("Bearer {}", cloud.api_key)).unwrap(),
                );
                headers.insert(
                    "Content-Type",
                    reqwest::header::HeaderValue::from_static("application/json"),
                );
                (cloud.api_url.clone(), Some(headers))
            } else {
                (format!("{}/api/chat", url), None)
            };

            log_to_file(is_logging, &log_file, &session_id, "REQUEST", &format!("{} {}", api_url, serde_json::to_string(&body).unwrap_or_default()));

            let result = send_with_retry(&client, reqwest::Method::POST, &api_url, headers, &body, max_retries, &tx, is_logging, &log_file, &session_id, &cancel).await;

            let is_openai = cloud_model.map_or(false, |c| c.provider_api == CloudProvider::OpenAI);
            match result {
                SendOutcome::Cancelled => {
                    // F7 "Stop" during connect/retry backoff — nothing
                    // was streamed; just give up quietly (the app side
                    // already committed the stopped state).
                    log_to_file(is_logging, &log_file, &session_id, "REQUEST_CANCELLED", "stopped by user (F7)");
                }
                SendOutcome::HttpError { status, body } => {
                    let msg = format!("HTTP {}: {}", status, truncate(&body, 200));
                    log_to_file(is_logging, &log_file, &session_id, "HTTP_ERROR", &msg);
                    let _ = tx.send(StreamChunk::Error(msg));
                }
                SendOutcome::Response(mut resp) => {
                    if !resp.status().is_success() {
                        let status = resp.status();
                        let body = resp.text().await.unwrap_or_default();
                        let msg = format!("HTTP {}: {}", status, truncate(&body, 200));
                        log_to_file(is_logging, &log_file, &session_id, "HTTP_ERROR", &msg);
                        if status.as_u16() == 429 {
                            let _ = tx.send(StreamChunk::RetryPaused(format!("Max retries ({}) reached. Request paused.", max_retries)));
                        } else {
                            let _ = tx.send(StreamChunk::Error(msg));
                        }
                        return;
                    }
                    let mut buffer = String::new();
                    let mut tool_call_map: std::collections::HashMap<u32, serde_json::Value> = std::collections::HashMap::new();
                    loop {
                        // F7 "Stop": the app flagged cancellation (and
                        // dropped the receiver) — abort the HTTP stream
                        // right away instead of reading another chunk.
                        if cancel.load(Ordering::Relaxed) {
                            log_to_file(is_logging, &log_file, &session_id, "STREAM_CANCELLED", "stopped by user (F7)");
                            return;
                        }
                        match resp.chunk().await {
                            Ok(Some(chunk)) => {
                                buffer.push_str(&String::from_utf8_lossy(&chunk));
                                while let Some(pos) = buffer.find('\n') {
                                    let raw = buffer[..pos].trim().to_string();
                                    buffer = buffer[pos + 1..].to_string();
                                    if raw.is_empty() {
                                        continue;
                                    }
                                    let line = if is_openai {
                                        raw.strip_prefix("data: ").unwrap_or(&raw).trim().to_string()
                                    } else {
                                        raw
                                    };
                                    log_to_file(is_logging, &log_file, &session_id, "RESPONSE", &line);
                                    if line == "[DONE]" {
                                        log_to_file(is_logging, &log_file, &session_id, "STREAM_END", "DONE sentinel");
                                        let _ = tx.send(StreamChunk::Done(TokenStats::default()));
                                        return;
                                    }
                                    if line.is_empty() {
                                        continue;
                                    }
                                    if let Ok(json) = serde_json::from_str::<serde_json::Value>(&line) {
                                        if is_openai {
                                            // Usage can ride on any chunk (nested under
                                            // choices[i] or top-level); forward it whenever present.
                                            if usage_from_json(&json).is_some() {
                                                let _ = tx.send(StreamChunk::Stats(parse_usage_stats(&json)));
                                            }
                                            // Skip reasoning only when the user explicitly turned
                                            // it off (reasoning_param=none models never requested it,
                                            // so they simply won't emit any).
                                            let reasoning_disabled =
                                                params.reasoning_effort.as_deref() == Some("off");
                                            // Reasoning arrives under several field names depending on
                                            // the provider: `reasoning_content` (DeepSeek/Kimi/Moonshot),
                                            // `reasoning` (some OpenAI-compatible gateways), `thinking`
                                            // (others). Forward whichever is present.
                                            let reasoning = ["reasoning_content", "reasoning", "thinking"]
                                                .iter()
                                                .find_map(|f| json["choices"][0]["delta"][f].as_str())
                                                .filter(|s| !s.is_empty());
                                            if let Some(reasoning) = reasoning
                                                && !reasoning_disabled {
                                                    let _ = tx.send(StreamChunk::Thinking(reasoning.to_string()));
                                                }
                                            if let Some(delta) = json["choices"][0]["delta"]["content"].as_str()
                                                && !delta.is_empty() {
                                                    let _ = tx.send(StreamChunk::Text(delta.to_string()));
                                                }
                                            if let Some(tc_array) = json["choices"][0]["delta"]["tool_calls"].as_array() {
                                                for tc in tc_array {
                                                    let idx = tc["index"].as_u64().unwrap_or(0) as u32;
                                                    let entry = tool_call_map.entry(idx).or_insert_with(|| {
                                                        let mut base = serde_json::json!({
                                                            "index": idx,
                                                            "type": "function",
                                                            "function": {"name": "", "arguments": ""}
                                                        });
                                                        if let Some(id) = tc["id"].as_str() {
                                                            base["id"] = serde_json::json!(id);
                                                        }
                                                        base
                                                    });
                                                    if let Some(id) = tc["id"].as_str() {
                                                        entry["id"] = serde_json::json!(id);
                                                    }
                                                    if let Some(name) = tc["function"]["name"].as_str()
                                                        && !name.is_empty() {
                                                            entry["function"]["name"] = serde_json::json!(name);
                                                        }
                                                    if let Some(args) = tc["function"]["arguments"].as_str() {
                                                        let existing = entry["function"]["arguments"].as_str().unwrap_or("").to_string();
                                                        entry["function"]["arguments"] = serde_json::json!(format!("{}{}", existing, args));
                                                    }
                                                }
                                            }
                                            let finish = json["choices"][0]["finish_reason"].as_str();
                                            if finish == Some("stop") || finish == Some("tool_calls") {
                                                 let stats = parse_usage_stats(&json);
                                                log_to_file(is_logging, &log_file, &session_id, "STREAM_END", &format!("{} finish_reason={}", api_url, finish.unwrap_or("?")));
                                                if !tool_call_map.is_empty() {
                                                    if stats.prompt_tokens > 0 || stats.response_tokens > 0 {
                                                        let _ = tx.send(StreamChunk::Stats(stats));
                                                    }
                                                    let mut calls: Vec<serde_json::Value> = tool_call_map.into_values().collect();
                                                    calls.sort_by_key(|tc| tc["index"].as_u64().unwrap_or(0));
                                                    let _ = tx.send(StreamChunk::ToolCalls(calls));
                                                } else {
                                                    let _ = tx.send(StreamChunk::Done(stats));
                                                }
                                                return;
                                            }
                                            if finish == Some("length") || finish == Some("max_tokens") {
                                                let stats = parse_usage_stats(&json);
                                                log_to_file(is_logging, &log_file, &session_id, "STREAM_TRUNCATED", &format!("{} finish_reason={}", api_url, finish.unwrap_or("?")));
                                                let _ = tx.send(StreamChunk::Truncated(format!(
                                                    "Response truncated (finish_reason={}). Output limit reached.", finish.unwrap_or("?")
                                                )));
                                                let _ = tx.send(StreamChunk::Done(stats));
                                                return;
                                            }
                                        } else {
                                            // Ollama streams thinking under `message.thinking`
                                            // (older builds used `message.reasoning`).
                                            let thinking = ["thinking", "reasoning"]
                                                .iter()
                                                .find_map(|f| json["message"][f].as_str())
                                                .filter(|s| !s.is_empty());
                                            if let Some(thinking) = thinking {
                                                let _ = tx.send(StreamChunk::Thinking(thinking.to_string()));
                                            }
                                            if let Some(content) = json["message"]["content"].as_str()
                                                && !content.is_empty() {
                                                    let _ = tx.send(StreamChunk::Text(content.to_string()));
                                                }
                                            if let Some(tool_calls) = json["message"]["tool_calls"].as_array() {
                                                for tc in tool_calls {
                                                    let idx = tc["index"].as_u64().unwrap_or(0) as u32;
                                                    let entry = tool_call_map.entry(idx).or_insert_with(|| {
                                                        serde_json::json!({
                                                            "index": idx,
                                                            "type": "function",
                                                            "function": {"name": "", "arguments": ""}
                                                        })
                                                    });
                                                    if let Some(name) = tc["function"]["name"].as_str() {
                                                        entry["function"]["name"] = serde_json::json!(name);
                                                    }
                                                    if let Some(id) = tc["id"].as_str() {
                                                        entry["id"] = serde_json::json!(id);
                                                    }
                                                    if let Some(args) = tc["function"]["arguments"].as_str() {
                                                        entry["function"]["arguments"] = serde_json::json!(args);
                                                    } else {
                                                        entry["function"]["arguments"] = serde_json::json!(tc["function"]["arguments"].to_string());
                                                    }
                                                }
                                            }
                                            if json["done"].as_bool() == Some(true) {
                                                log_to_file(is_logging, &log_file, &session_id, "STREAM_END", &format!("{} done=true tokens={}", api_url, json["eval_count"].as_u64().unwrap_or(0)));
                                                if !tool_call_map.is_empty() {
                                                    let calls: Vec<serde_json::Value> = tool_call_map.into_values().collect();
                                                    let _ = tx.send(StreamChunk::ToolCalls(calls));
                                                } else {
                                                    let stats = parse_token_stats(&json);
                                                    let _ = tx.send(StreamChunk::Done(stats));
                                                }
                                                return;
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(None) => {
                                log_to_file(is_logging, &log_file, &session_id, "STREAM_END", "stream closed");
                                let _ = tx.send(StreamChunk::Done(TokenStats::default()));
                                return;
                            }
                            Err(e) => {
                                log_to_file(is_logging, &log_file, &session_id, "STREAM_ERROR", &format!("{} | buffer: {:?}", e, buffer));
                                let _ = tx.send(StreamChunk::Error(format!("Stream error: {} | last bytes: {:?}", e, truncate(&buffer, 200))));
                                return;
                            }
                        }
                    }
                }
                SendOutcome::Error(e) => {
                    log_to_file(is_logging, &log_file, &session_id, "CONNECT_ERROR", &e.to_string());
                    let _ = tx.send(StreamChunk::Error(format!("Failed to connect: {}", e)));
                }
            }
        });
    });

    rx
}

#[cfg(test)]
mod chat_body_tests {
    use super::*;

    fn msgs() -> Vec<serde_json::Value> {
        vec![serde_json::json!({"role": "user", "content": "hi"})]
    }

    fn cloud() -> CloudModel {
        CloudModel {
            name: "test-cloud".to_string(),
            api_url: "https://example.com/v1/chat/completions".to_string(),
            api_key: "sk-test".to_string(),
            api_model: "test-cloud".to_string(),
            params: ModelParams::default(),
            pricing: crate::config::ModelPricing::default(),
            reasoning_param: ReasoningParam::ReasoningEffort,
            provider_api: CloudProvider::default(),
        }
    }

    #[test]
    fn ollama_body_carries_all_params() {
        let params = ModelParams {
            temperature: 0.7,
            top_p: 0.8,
            top_k: 20,
            frequency_penalty: 0.5,
            presence_penalty: -0.5,
            max_output_tokens: Some(4096),
            reasoning_effort: Some("high".to_string()),
            reasoning_effort_send: ParamSend::default(),
            tool_choice: None,
            seed: Some(42),
            num_ctx: Some(202752),
        };
        let body = build_chat_body("llama3.2:3b", None, ChatMode::Coder, &msgs(), &params, true);
        assert_eq!(body["model"], "llama3.2:3b");
        let o = &body["options"];
        assert_eq!(o["temperature"], 0.7);
        assert_eq!(o["top_p"], 0.8);
        assert_eq!(o["top_k"], 20);
        assert_eq!(o["frequency_penalty"], 0.5);
        assert_eq!(o["presence_penalty"], -0.5);
        assert_eq!(o["num_predict"], 4096);
        assert_eq!(o["seed"], 42);
        assert_eq!(o["num_ctx"], 202752);
        assert_eq!(body["think"], "high");
        assert!(body["tools"].is_array(), "agentic attaches tools");
    }

    #[test]
    fn ollama_body_defaults_send_only_basics() {
        let params = ModelParams::default();
        let body = build_chat_body("m", None, ChatMode::Chat, &msgs(), &params, true);
        let o = &body["options"];
        assert_eq!(o["temperature"], 1.0);
        assert_eq!(o["top_p"], 0.9);
        assert_eq!(o["top_k"], 40);
        assert!(o.get("frequency_penalty").is_none());
        assert!(o.get("presence_penalty").is_none());
        assert!(o.get("seed").is_none());
        assert!(o.get("num_predict").is_none());
        assert!(o.get("num_ctx").is_none());
        assert!(body.get("think").is_none());
        assert!(body.get("tools").is_none(), "non-agentic: no tools");
    }

    #[test]
    fn ollama_think_bool_mapping() {
        let mut params = ModelParams::default();
        params.reasoning_effort = Some("off".to_string());
        assert_eq!(
            build_chat_body("m", None, ChatMode::Chat, &msgs(), &params, true)["think"],
            false
        );
        params.reasoning_effort = Some("on".to_string());
        assert_eq!(
            build_chat_body("m", None, ChatMode::Chat, &msgs(), &params, true)["think"],
            true
        );
        params.reasoning_effort = Some("low".to_string());
        assert_eq!(
            build_chat_body("m", None, ChatMode::Chat, &msgs(), &params, true)["think"],
            "low"
        );
    }

    #[test]
    fn cloud_body_carries_openai_fields() {
        let cloud = cloud();
        let params = ModelParams {
            temperature: 0.6,
            top_p: 0.95,
            top_k: 10, // not an OpenAI concept — must not be sent
            frequency_penalty: 0.3,
            presence_penalty: 0.1,
            max_output_tokens: Some(8192),
            reasoning_effort: Some("medium".to_string()),
            reasoning_effort_send: ParamSend::default(),
            tool_choice: Some("required".to_string()),
            seed: Some(7),
            num_ctx: Some(9999), // not an OpenAI concept — must not be sent
        };
        let body = build_chat_body("test-cloud", Some(&cloud), ChatMode::Coder, &msgs(), &params, true);
        assert_eq!(body["model"], "test-cloud");
        assert_eq!(body["temperature"], 0.6);
        assert_eq!(body["top_p"], 0.95);
        assert_eq!(body["frequency_penalty"], 0.3);
        assert_eq!(body["presence_penalty"], 0.1);
        assert_eq!(body["max_tokens"], 8192);
        assert_eq!(body["seed"], 7);
        assert_eq!(body["reasoning_effort"], "medium");
        assert!(body.get("top_k").is_none());
        assert!(body.get("num_ctx").is_none());
        assert!(body.get("options").is_none());
        assert!(body.get("think").is_none());
        assert!(body["tools"].is_array());
        assert_eq!(body["tool_choice"], "required");
    }

    #[test]
    fn cloud_body_tool_choice_falls_back_to_auto() {
        let cloud = cloud();
        let params = ModelParams::default();
        let body = build_chat_body("test-cloud", Some(&cloud), ChatMode::Coder, &msgs(), &params, true);
        assert!(body["tools"].is_array());
        assert_eq!(body["tool_choice"], "auto");
    }

    #[test]
    fn cloud_body_omits_tool_choice_without_tools() {
        let cloud = cloud();
        let params = ModelParams::default();
        let body = build_chat_body("test-cloud", Some(&cloud), ChatMode::Chat, &msgs(), &params, true);
        assert!(body.get("tools").is_none());
        assert!(body.get("tool_choice").is_none());
    }

    #[test]
    fn cloud_body_skips_unset_and_toggle_effort() {
        let cloud = cloud();
        let mut params = ModelParams::default();
        let body = build_chat_body("test-cloud", Some(&cloud), ChatMode::Coder, &msgs(), &params, true);
        assert!(body.get("max_tokens").is_none());
        assert!(body.get("frequency_penalty").is_none());
        assert!(body.get("presence_penalty").is_none());
        assert!(body.get("seed").is_none());
        assert!(body.get("reasoning_effort").is_none());

        // "off"/"on" are toggles, not levels — cloud APIs reject them.
        params.reasoning_effort = Some("off".to_string());
        let body = build_chat_body("test-cloud", Some(&cloud), ChatMode::Coder, &msgs(), &params, true);
        assert!(body.get("reasoning_effort").is_none());
    }

    #[test]
    fn cloud_body_once_sends_effort_only_on_first_request() {
        // NVIDIA NIM case: Mistral Large via NVIDIA rejects reasoning_effort
        // on follow-up requests, so the model is configured `once high`.
        let cloud = cloud();
        let mut params = ModelParams::default();
        assert!(params.apply_key("once reasoning_effort", "high"));
        assert_eq!(params.reasoning_effort_send, ParamSend::Once);

        let first = build_chat_body("test-cloud", Some(&cloud), ChatMode::Coder, &msgs(), &params, true);
        assert_eq!(first["reasoning_effort"], "high", "first request carries it");
        let followup = build_chat_body("test-cloud", Some(&cloud), ChatMode::Coder, &msgs(), &params, false);
        assert!(
            followup.get("reasoning_effort").is_none(),
            "follow-up must not carry it: {}",
            followup
        );
    }

    #[test]
    fn cloud_body_no_never_sends_effort() {
        let cloud = cloud();
        let mut params = ModelParams::default();
        assert!(params.apply_key("no reasoning_effort", ""));
        assert_eq!(params.reasoning_effort_send, ParamSend::Never);
        for first_request in [true, false] {
            let body = build_chat_body("test-cloud", Some(&cloud), ChatMode::Coder, &msgs(), &params, first_request);
            assert!(body.get("reasoning_effort").is_none());
            assert!(body.get("think").is_none());
        }
    }

    #[test]
    fn cloud_body_always_sends_effort_on_every_request() {
        // Default (no prefix) restores the old behavior: always sent.
        let cloud = cloud();
        let mut params = ModelParams::default();
        assert!(params.apply_key("reasoning_effort", "high"));
        assert_eq!(params.reasoning_effort_send, ParamSend::Always);
        for first_request in [true, false] {
            let body = build_chat_body("test-cloud", Some(&cloud), ChatMode::Coder, &msgs(), &params, first_request);
            assert_eq!(body["reasoning_effort"], "high");
        }
    }

    #[test]
    fn ollama_think_respects_once_policy() {
        let mut params = ModelParams::default();
        assert!(params.apply_key("once reasoning_effort", "high"));
        let first = build_chat_body("m", None, ChatMode::Chat, &msgs(), &params, true);
        assert_eq!(first["think"], "high");
        let followup = build_chat_body("m", None, ChatMode::Chat, &msgs(), &params, false);
        assert!(followup.get("think").is_none());
    }

    #[test]
    fn extract_context_length_from_show_response() {
        // glm-max reports under deepseek2.context_length.
        let json = serde_json::json!({
            "model_info": {
                "general.architecture": "deepseek2",
                "deepseek2.context_length": 202752,
            }
        });
        assert_eq!(extract_context_length(&json), Some(202752));
    }

    #[test]
    fn extract_context_length_uses_llama_fallback() {
        // Older models use the llama prefix and no explicit architecture.
        let json = serde_json::json!({
            "model_info": {
                "llama.context_length": 4096,
            }
        });
        assert_eq!(extract_context_length(&json), Some(4096));
    }

    #[test]
    fn extract_context_length_missing_returns_none() {
        assert_eq!(extract_context_length(&serde_json::json!({})), None);
        assert_eq!(
            extract_context_length(&serde_json::json!({ "model_info": {} })),
            None
        );
    }
}

#[cfg(test)]
mod lsp_tool_tests {
    use super::*;
    use crate::tools::TOOL_NAMES;

    fn test_app() -> App {
        let cfg = crate::config::Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..crate::config::Config::default()
        };
        App::new(cfg)
    }

    #[test]
    fn tool_schema_and_names_include_lsp_diagnostics() {
        let defs = get_tool_definitions();
        let names: Vec<&str> = defs
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        assert!(names.contains(&"lsp_diagnostics"));
        assert!(TOOL_NAMES.contains(&"lsp_diagnostics"));
    }

    #[test]
    fn tool_schema_and_names_include_lsp_definition() {
        let defs = get_tool_definitions();
        let names: Vec<&str> = defs
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        assert!(names.contains(&"lsp_definition"));
        assert!(TOOL_NAMES.contains(&"lsp_definition"));
        // required args present
        let def = defs
            .iter()
            .find(|t| t["function"]["name"].as_str() == Some("lsp_definition"))
            .unwrap();
        assert_eq!(
            def["function"]["parameters"]["required"],
            serde_json::json!(["path", "line", "column"])
        );
    }

    #[test]
    fn tool_schema_and_names_include_hover_references_completion() {
        let defs = get_tool_definitions();
        let names: Vec<&str> = defs
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        for tool in ["lsp_symbol_info", "lsp_references", "lsp_completion"] {
            assert!(names.contains(&tool), "schema missing {}", tool);
            assert!(TOOL_NAMES.contains(&tool), "TOOL_NAMES missing {}", tool);
            let def = defs
                .iter()
                .find(|t| t["function"]["name"].as_str() == Some(tool))
                .unwrap();
            assert_eq!(
                def["function"]["parameters"]["required"],
                serde_json::json!(["path", "line", "column"])
            );
        }
    }

    #[test]
    fn lsp_stretch_tools_report_stopped_server() {
        let mut app = test_app();
        let base = r#"{"path": "/tmp/x.rs", "line": 3, "column": 5}"#;
        for tool in ["lsp_symbol_info", "lsp_references", "lsp_completion"] {
            let out = app.execute_tool(tool, base);
            assert!(out.contains("not running"), "{}: got: {}", tool, out);
        }
    }

    #[test]
    fn lsp_stretch_tools_validate_args() {
        let mut app = test_app();
        for tool in ["lsp_symbol_info", "lsp_references", "lsp_completion"] {
            // Missing path.
            let out = app.execute_tool(tool, r#"{"line": 3, "column": 5}"#);
            assert!(out.contains("is required"), "{}: got: {}", tool, out);
            // Missing column.
            let out = app.execute_tool(tool, r#"{"path": "/tmp/x.rs", "line": 3}"#);
            assert!(out.contains("column"), "{}: got: {}", tool, out);
            // Zero-based rejected.
            let out = app.execute_tool(tool, r#"{"path": "/tmp/x.rs", "line": 0, "column": 5}"#);
            assert!(out.contains("1-based"), "{}: got: {}", tool, out);
        }
    }

    #[test]
    fn goto_definition_tool_reports_stopped_server() {
        let mut app = test_app();
        let out = app.execute_tool(
            "lsp_definition",
            r#"{"path": "/tmp/x.rs", "line": 3, "column": 5}"#,
        );
        assert!(out.contains("not running"), "got: {}", out);
    }

    #[test]
    fn goto_definition_tool_validates_args() {
        let mut app = test_app();
        // Missing path.
        let out = app.execute_tool("lsp_definition", r#"{"line": 3, "column": 5}"#);
        assert!(out.contains("is required"), "got: {}", out);
        // Missing line.
        let out = app.execute_tool(
            "lsp_definition",
            r#"{"path": "/tmp/x.rs", "column": 5}"#,
        );
        assert!(out.contains("line"), "got: {}", out);
        // Zero-based line rejected.
        let out = app.execute_tool(
            "lsp_definition",
            r#"{"path": "/tmp/x.rs", "line": 0, "column": 5}"#,
        );
        assert!(out.contains("1-based"), "got: {}", out);
    }

    #[test]
    fn diagnostics_tool_reports_stopped_server() {
        let mut app = test_app();
        let out = app.execute_tool("lsp_diagnostics", "{}");
        assert!(out.contains("not running"), "got: {}", out);
    }

    #[test]
    fn diagnostics_tool_rejects_bad_severity() {
        let mut app = test_app();
        let out = app.execute_tool("lsp_diagnostics", r#"{"severity": "bogus"}"#);
        assert!(out.contains("unknown severity"), "got: {}", out);
    }

    #[test]
    fn execute_tool_tracks_last_edited_file() {
        let mut app = test_app();
        let dir = std::env::temp_dir().join(format!("rustama-lt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("x.rs");
        let out = app.execute_tool(
            "write_file",
            &serde_json::json!({"path": file, "content": "fn main() {}\n"}).to_string(),
        );
        assert!(out.contains("Successfully wrote"), "got: {}", out);
        assert_eq!(app.last_edited_file.as_deref(), Some(file.as_path()));
        // Server not running → auto-diagnostics hook stays silent.
        assert!(!out.contains("Diagnostics:"), "got: {}", out);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_tool_expands_tilde_path_for_tracking() {
        let mut app = test_app();
        let Some(home) = std::env::var("HOME").ok().filter(|h| !h.is_empty()) else {
            return;
        };
        let dir = std::path::Path::new(&home)
            .join(format!("rustama-tilde-track-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rel = dir.file_name().unwrap().to_string_lossy().to_string();
        let out = app.execute_tool(
            "write_file",
            &serde_json::json!({"path": format!("~/{rel}/x.rs"), "content": "fn main() {}\n"})
                .to_string(),
        );
        // `last_edited_file` (drives the auto-diagnostics hook) sees the
        // expanded absolute path, not the raw `~/...` string.
        assert_eq!(
            app.last_edited_file,
            Some(std::path::PathBuf::from(format!("{home}/{rel}/x.rs")))
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.contains("Successfully wrote"), "got: {}", out);
    }

    #[test]
    fn auto_diagnostics_noop_when_server_stopped() {
        let mut app = test_app();
        let mut result = "Successfully edited /tmp/x.rs".to_string();
        app.lsp.append_edit_diagnostics(
            app.lsp_auto_diagnostics,
            "edit_file",
            r#"{"path": "/tmp/x.rs"}"#,
            &mut result,
        );
        assert_eq!(result, "Successfully edited /tmp/x.rs");
    }

    #[test]
    fn tools_command_formats_name_paragraph_blank_line() {
        let app = test_app();
        let out = app.slash_tools();
        // Header announces the count.
        assert!(out.starts_with("Agentic tools (23):"), "got: {}", out);
        // Every tool: `name\ndescription\n\n` blocks separated by one
        // blank line.
        for t in get_tool_definitions() {
            let name = t["function"]["name"].as_str().unwrap();
            let desc = t["function"]["description"].as_str().unwrap();
            assert!(
                out.contains(&format!("{}\n{}\n\n", name, desc)),
                "missing block for {}: got: {}",
                name,
                out
            );
        }
    }

    #[test]
    fn workspace_command_reports_and_validates() {
        let mut app = test_app();
        let out = app.slash_workspace(None);
        assert!(out.contains("(not set)"), "got: {}", out);
        assert!(out.contains("stopped"), "got: {}", out);

        let out = app.slash_workspace(Some("/definitely/not/a/real/dir"));
        assert!(out.contains("No such directory"), "got: {}", out);

        let out = app.slash_workspace(Some("off"));
        assert!(out.contains("stopped"), "got: {}", out);
    }

    #[test]
    fn workspace_root_resolution_order() {
        // Explicit config wins.
        assert_eq!(
            crate::lsp::resolve_workspace("/tmp", "output.md"),
            PathBuf::from("/tmp")
        );
        // Else the directory of save_path (when it is a real dir).
        assert_eq!(
            crate::lsp::resolve_workspace("", "/tmp/output.md"),
            PathBuf::from("/tmp")
        );
        // Else (relative save_path without a parent dir) the cwd.
        assert_eq!(
            crate::lsp::resolve_workspace("  ", "output.md"),
            std::env::current_dir().unwrap()
        );
    }
}

#[cfg(test)]
mod file_dialog_tests {
    use super::*;

    fn test_app() -> App {
        let cfg = crate::config::Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..crate::config::Config::default()
        };
        App::new(cfg)
    }

    /// App with the file dialog open over `n` plain file entries.
    fn app_with_entries(n: usize) -> App {
        let mut app = test_app();
        app.show_file_dialog = true;
        app.file_dialog_entries = (0..n).map(|i| (format!("file{i}.txt"), false)).collect();
        app
    }

    #[test]
    fn mouse_wheel_drives_selection_and_viewport() {
        let mut app = app_with_entries(30);
        // 15 wheel-downs -> selection 15; the viewport snaps so the
        // selection stays visible: scroll = 15 - 12 + 1 = 4.
        for _ in 0..15 {
            app.scroll_down();
        }
        assert_eq!(app.file_dialog_selection, 15);
        assert_eq!(app.file_dialog_scroll, 4);
        // 3 wheel-ups -> selection 12, still inside 4..16 -> scroll unchanged.
        for _ in 0..3 {
            app.scroll_up();
        }
        assert_eq!(app.file_dialog_selection, 12);
        assert_eq!(app.file_dialog_scroll, 4);
    }

    #[test]
    fn mouse_wheel_clamps_at_list_ends() {
        let mut app = app_with_entries(5);
        for _ in 0..10 {
            app.scroll_up();
        }
        assert_eq!(app.file_dialog_selection, 0, "clamped at top");
        for _ in 0..10 {
            app.scroll_down();
        }
        assert_eq!(app.file_dialog_selection, 4, "clamped at bottom");
    }

    #[test]
    fn home_end_and_page_keys_navigate_load_list() {
        let mut app = app_with_entries(30);
        let press = |app: &mut App, code| {
            app.handle_global_key(KeyEvent::new(code, KeyModifiers::NONE));
        };

        press(&mut app, KeyCode::End);
        assert_eq!(app.file_dialog_selection, 29);
        assert_eq!(app.file_dialog_scroll, 18, "last 12 entries visible");

        press(&mut app, KeyCode::PageUp);
        assert_eq!(app.file_dialog_selection, 17);
        assert_eq!(app.file_dialog_scroll, 17, "selection returns to viewport top");

        press(&mut app, KeyCode::Home);
        assert_eq!(app.file_dialog_selection, 0);
        assert_eq!(app.file_dialog_scroll, 0);

        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.file_dialog_selection, 12);
        assert_eq!(app.file_dialog_scroll, 1);

        // Repeated paging clamps at the final entry, never past it.
        for _ in 0..5 {
            press(&mut app, KeyCode::PageDown);
        }
        assert_eq!(app.file_dialog_selection, 29);
        assert_eq!(app.file_dialog_scroll, 18);
        for _ in 0..5 {
            press(&mut app, KeyCode::PageUp);
        }
        assert_eq!(app.file_dialog_selection, 0);
        assert_eq!(app.file_dialog_scroll, 0);
    }

    #[test]
    fn load_list_navigation_keys_empty_list_is_noop() {
        let mut app = app_with_entries(0);
        for code in [KeyCode::Home, KeyCode::End, KeyCode::PageUp, KeyCode::PageDown] {
            app.handle_global_key(KeyEvent::new(code, KeyModifiers::NONE));
            assert_eq!(app.file_dialog_selection, 0);
            assert_eq!(app.file_dialog_scroll, 0);
            assert!(app.show_file_dialog);
        }
    }

    #[test]
    fn mouse_wheel_ignored_when_dialog_closed() {
        let mut app = app_with_entries(5);
        app.show_file_dialog = false;
        app.scroll_down();
        assert_eq!(
            app.file_dialog_selection, 0,
            "wheel must not touch a closed dialog"
        );
    }

    #[test]
    fn mouse_wheel_empty_list_is_noop() {
        let mut app = app_with_entries(0);
        app.scroll_down();
        app.scroll_up();
        assert_eq!(app.file_dialog_selection, 0);
        assert_eq!(app.file_dialog_scroll, 0);
    }
}

#[cfg(test)]
mod button_press_tests {
    use super::*;
    use crate::ui::ConfirmHit;

    fn test_app() -> App {
        let cfg = crate::config::Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..crate::config::Config::default()
        };
        App::new(cfg)
    }

    const W: u16 = 100;
    const H: u16 = 30;

    /// First screen cell whose save-dialog hit-test reports button `idx`
    /// — the test clicks exactly what the click handler hit-tests.
    fn save_button_pos(app: &App, idx: usize) -> (u16, u16) {
        let area = Rect::new(0, 0, W, H);
        let dlg = app.save_dialog_clickable();
        for row in 0..H {
            for col in 0..W {
                if dlg.hit_test(col, row, area) == DialogHit::Button(idx) {
                    return (col, row);
                }
            }
        }
        panic!("save dialog button {idx} not found");
    }

    #[test]
    fn save_dialog_button_waits_for_mouse_release() {
        let mut app = test_app();
        app.open_save_dialog();
        let (cx, cy) = save_button_pos(&app, 0); // [ Cancel ]

        app.handle_click(cx, cy, W, H);
        assert!(app.show_save_dialog, "press alone must not fire the action");
        assert_eq!(app.save_dialog_focus, SaveDialogFocus::Cancel, "press moves focus");
        assert_eq!(app.pressed_button, Some(PressedButton::SaveDialogButton(0)));

        // Release over the same button: the action fires.
        app.handle_mouse_up(cx, cy, W, H);
        assert!(!app.show_save_dialog, "release over the button fires the action");
        assert_eq!(app.pressed_button, None, "release consumes the press");
    }

    #[test]
    fn save_dialog_action_cancelled_when_mouse_moves_off() {
        let mut app = test_app();
        app.open_save_dialog();
        let (cancel_x, cancel_y) = save_button_pos(&app, 0);
        let (save_x, save_y) = save_button_pos(&app, 1);

        // Press Cancel, release over Save: the action is cancelled and
        // the dialog stays open.
        app.handle_click(cancel_x, cancel_y, W, H);
        app.handle_mouse_up(save_x, save_y, W, H);
        assert!(app.show_save_dialog, "release off the pressed button must cancel");
        assert_eq!(app.pressed_button, None, "release always consumes the press");

        // A fresh press + release on Cancel still works.
        app.handle_click(cancel_x, cancel_y, W, H);
        app.handle_mouse_up(cancel_x, cancel_y, W, H);
        assert!(!app.show_save_dialog);
    }

    #[test]
    fn file_dialog_open_button_press_does_not_navigate() {
        let mut app = test_app();
        app.show_file_dialog = true;
        app.file_dialog_path = std::env::temp_dir();
        app.refresh_file_list();
        app.file_dialog_entries = vec![("..".to_string(), true), ("sub".to_string(), true)];

        // Press [ Open ] (button 1) with a directory selected: press
        // alone must not navigate into it.
        let area = Rect::new(0, 0, W, H);
        let dlg = app.build_file_action_dialog(area);
        let mut pos = None;
        'outer: for row in 0..H {
            for col in 0..W {
                if dlg.hit_test(col, row, area) == DialogHit::Button(1) {
                    pos = Some((col, row));
                    break 'outer;
                }
            }
        }
        let (ox, oy) = pos.expect("Open button not found");
        app.handle_click(ox, oy, W, H);
        assert!(app.show_file_dialog, "press alone must not open the selection");
        assert_eq!(app.pressed_button, Some(PressedButton::FileDialogButton(1)));

        // Release over [ Cancel ] instead: cancelled, still inside the
        // same directory (path unchanged).
        let dlg = app.build_file_action_dialog(area);
        let mut cpos = None;
        'outer2: for row in 0..H {
            for col in 0..W {
                if dlg.hit_test(col, row, area) == DialogHit::Button(0) {
                    cpos = Some((col, row));
                    break 'outer2;
                }
            }
        }
        let (cx, cy) = cpos.expect("Cancel button not found");
        app.handle_mouse_up(cx, cy, W, H);
        assert!(app.show_file_dialog, "release off the pressed button must cancel");
        assert_eq!(app.file_dialog_path, std::env::temp_dir());
    }

    #[test]
    fn model_dialog_confirm_requires_release_on_the_same_button() {
        let mut app = test_app();
        app.show_model_dialog = true;
        app.available_models = vec!["model-a".to_string(), "model-b".to_string()];
        app.model_dialog_selection = 1;
        app.model_name = "model-a".to_string();

        let area = Rect::new(0, 0, W, H);
        let count = app.model_dialog_entries().len() as u16;
        let (_, _, _, btn_y, confirm_x, cancel_x) = crate::ui::model_dialog_geometry(count, area);

        // Press Confirm: focus + pressed state, but no switch yet.
        app.handle_click(confirm_x, btn_y, W, H);
        assert!(app.show_model_dialog, "press alone must not commit the model");
        assert_eq!(app.model_name, "model-a");
        assert_eq!(app.pressed_button, Some(PressedButton::ModelDialogConfirm));

        // Release over Cancel: cancelled.
        app.handle_mouse_up(cancel_x, btn_y, W, H);
        assert!(app.show_model_dialog);
        assert_eq!(app.model_name, "model-a");

        // Press + release on Confirm: commits and closes.
        app.handle_click(confirm_x, btn_y, W, H);
        app.handle_mouse_up(confirm_x, btn_y, W, H);
        assert!(!app.show_model_dialog);
        assert_eq!(app.model_name, "model-b");
    }

    #[test]
    fn quit_confirm_yes_requires_release_on_yes() {
        let mut app = test_app();
        // Keep autosave off the real sessions dir.
        app.session_dir = std::env::temp_dir().join(format!("rustama-press-test-{}", std::process::id()));
        app.open_quit_confirm();

        let cb = crate::ui::ConfirmationBox::new("Confirm Quit", "Are you sure you want to quit?");
        let area = Rect::new(0, 0, W, H);
        let scan = |hit: ConfirmHit| -> (u16, u16) {
            for row in 0..H {
                for col in 0..W {
                    if cb.hit_test(col, row, area) == hit {
                        return (col, row);
                    }
                }
            }
            panic!("{hit:?} button not found");
        };
        let (yes_x, yes_y) = scan(ConfirmHit::Yes);
        let (no_x, no_y) = scan(ConfirmHit::No);

        // Press Yes, release over No: nothing happens.
        app.handle_click(yes_x, yes_y, W, H);
        assert!(!app.should_quit, "press alone must not quit");
        assert_eq!(app.pressed_button, Some(PressedButton::QuitConfirmYes));
        app.handle_mouse_up(no_x, no_y, W, H);
        assert!(!app.should_quit);
        assert!(app.show_quit_confirm, "cancelled release keeps the dialog open");

        // Press + release on Yes: quits.
        app.handle_click(yes_x, yes_y, W, H);
        app.handle_mouse_up(yes_x, yes_y, W, H);
        assert!(app.should_quit);
    }

    #[test]
    fn keybar_button_activates_on_release_and_cancels_off_field() {
        let mut app = test_app();
        let labels = crate::keybar_labels_for(&app);
        let widths = crate::keybar_field_widths(&labels, W);
        let f10_x: u16 = widths.iter().take(9).sum();
        let ky = H - 1;

        // Press F10 (quit confirm): highlight only.
        app.handle_click(f10_x, ky, W, H);
        assert!(!app.show_quit_confirm, "press alone must not open the dialog");
        assert_eq!(app.pressed_button, Some(PressedButton::Keybar(10)));

        // Release over F1: cancelled.
        app.handle_mouse_up(0, ky, W, H);
        assert!(!app.show_quit_confirm);

        // Press + release on F10: opens the quit confirm.
        app.handle_click(f10_x, ky, W, H);
        app.handle_mouse_up(f10_x, ky, W, H);
        assert!(app.show_quit_confirm);
    }

    #[test]
    fn send_button_press_highlights_and_release_sends() {
        let mut app = test_app();
        // Keep the autosave off the real sessions dir.
        app.session_dir = std::env::temp_dir().join(format!("rustama-press-test-{}", std::process::id()));
        app.textarea.insert_str("hello");
        let input_bottom = H.saturating_sub(2 + app.bottom_rows());

        // Press on the send row: highlighted, nothing sent yet.
        app.handle_click(5, input_bottom, W, H);
        assert_eq!(app.pressed_button, Some(PressedButton::Send));
        assert!(!app.is_loading, "press must not send");
        assert!(
            !app.messages.iter().any(|m| matches!(m, ChatMessage::User { .. })),
            "press must not push a user message"
        );

        // Release off the send row: cancelled.
        app.handle_mouse_up(5, input_bottom.saturating_sub(3), W, H);
        assert!(!app.is_loading);

        // Press + release on the send row: sends.
        app.handle_click(5, input_bottom, W, H);
        app.handle_mouse_up(5, input_bottom, W, H);
        assert!(app.is_loading, "release on the send button sends");
        assert!(matches!(app.messages.last(), Some(ChatMessage::User { .. })));
    }

    #[test]
    fn click_on_empty_send_row_focuses_input_instead() {
        let mut app = test_app();
        let input_bottom = H.saturating_sub(2 + app.bottom_rows());
        app.handle_click(5, input_bottom, W, H);
        assert_eq!(app.pressed_button, None, "no text: no send button press");
        assert_eq!(app.focus, Focus::Input);
    }

    #[test]
    fn stale_press_after_dialog_closed_by_key_is_harmless() {
        let mut app = test_app();
        app.open_save_dialog();
        let (cx, cy) = save_button_pos(&app, 0);

        app.handle_click(cx, cy, W, H);
        assert_eq!(app.pressed_button, Some(PressedButton::SaveDialogButton(0)));

        // The dialog closes by other means while the mouse is held down.
        app.show_save_dialog = false;

        // Release: the action must not fire, and the press is consumed.
        app.handle_mouse_up(cx, cy, W, H);
        assert_eq!(app.pressed_button, None);
        assert!(!app.show_save_dialog);
    }

    #[test]
    fn pressed_look_unhighlights_when_mouse_drags_off() {
        let mut app = test_app();
        app.open_save_dialog();
        let (cancel_x, cancel_y) = save_button_pos(&app, 0);
        let (save_x, save_y) = save_button_pos(&app, 1);
        let area = Rect::new(0, 0, W, H);
        let id = PressedButton::SaveDialogButton(0);

        app.handle_click(cancel_x, cancel_y, W, H);
        // The event loop tracks the pointer on every mouse event.
        app.mouse_pos = (cancel_x, cancel_y);
        let dlg = app.save_dialog_clickable();
        // Still on the button: pressed look.
        assert!(app.dialog_button_pressed(&dlg, area, 0, id));
        // Dragged onto the other button: un-highlighted (cosmetic) —
        // but the press itself is untouched, so releasing back on
        // Cancel still fires its action.
        app.mouse_pos = (save_x, save_y);
        let dlg = app.save_dialog_clickable();
        assert!(!app.dialog_button_pressed(&dlg, area, 0, id));
        assert_eq!(app.pressed_button, Some(id));
        app.mouse_pos = (cancel_x, cancel_y);
        app.handle_mouse_up(cancel_x, cancel_y, W, H);
        assert!(!app.show_save_dialog, "release back on the button activates");
    }
}

#[cfg(test)]
mod timestamp_tests {
    use super::*;

    fn test_app() -> App {
        let cfg = crate::config::Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..crate::config::Config::default()
        };
        App::new(cfg)
    }

    #[test]
    fn now_ts_matches_requested_format() {
        // DD-MM-YYYY, HH:MM:SS — 19 chars, digits+dashes+comma+colons.
        let ts = ChatMessage::now_ts();
        let parts: Vec<&str> = ts.splitn(2, ", ").collect();
        assert_eq!(parts.len(), 2, "missing time part: {}", ts);
        let date: Vec<&str> = parts[0].split('-').collect();
        assert_eq!(date.len(), 3, "bad date: {}", ts);
        assert_eq!(date[0].len(), 2, "day not 2 digits: {}", ts);
        assert_eq!(date[1].len(), 2, "month not 2 digits: {}", ts);
        assert_eq!(date[2].len(), 4, "year not 4 digits: {}", ts);
        let time: Vec<&str> = parts[1].split(':').collect();
        assert_eq!(time.len(), 3, "bad time: {}", ts);
        assert!(time.iter().all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_digit())),
            "bad time: {}", ts);
    }

    #[test]
    fn constructors_stamp_messages() {
        let u = ChatMessage::user("hi".to_string());
        let a = ChatMessage::assistant("hello".to_string());
        let t = ChatMessage::thinking("hm".to_string());
        let c = ChatMessage::tool_call("bash".to_string(), "{}".to_string(), None);
        let r = ChatMessage::tool_result("bash".to_string(), "ok".to_string(), None);
        let f = ChatMessage::file_content("a.rs".to_string(), "fn main(){}".to_string());
        for m in [&u, &a, &t, &c, &r, &f] {
            assert!(!m.ts().is_empty(), "message missing timestamp: {:?}", m);
            // Same format as now_ts.
            assert_eq!(m.ts().len(), 20, "unexpected ts: {}", m.ts());
        }
    }

    #[test]
    fn legacy_tuple_session_upgrades_and_loads() {
        // Exact shape of a pre-timestamp session file: tuple-style
        // User/Assistant/App plus struct-style ToolCall/ToolResult.
        let legacy = serde_json::json!([
            {"App": "Welcome to Rustama. Start typing your message."},
            {"User": "hi"},
            {"Assistant": "hello!"},
            {"Thinking": "pondering"},
            {"FileContent": ["notes.txt", "some content"]},
            {"ToolCall": {"name": "bash", "arguments": "{\"cmd\":\"ls\"}", "tool_call_id": Some("call_1")}},
            {"ToolResult": {"name": "bash", "content": "file.txt", "tool_call_id": Some("call_1")}},
        ]);
        let msgs = parse_messages(&legacy).expect("legacy session should parse");
        assert_eq!(msgs.len(), 7);
        // Tuple-style entries upgraded with empty (legacy) ts.
        for m in &msgs {
            assert_eq!(m.ts(), "", "legacy ts should be empty: {:?}", m);
        }
        assert!(matches!(&msgs[1], ChatMessage::User { text, .. } if text == "hi"));
        assert!(matches!(&msgs[2], ChatMessage::Assistant { text, .. } if text == "hello!"));
        assert!(matches!(&msgs[4], ChatMessage::FileContent { name, content, .. }
            if name == "notes.txt" && content == "some content"));
        assert!(matches!(&msgs[5], ChatMessage::ToolCall { name, arguments, tool_call_id, .. }
            if name == "bash" && arguments == "{\"cmd\":\"ls\"}"
                && tool_call_id.as_deref() == Some("call_1")));
        assert!(matches!(&msgs[6], ChatMessage::ToolResult { name, content, tool_call_id, .. }
            if name == "bash" && content == "file.txt"));
    }

    #[test]
    fn new_format_session_roundtrips_with_ts() {
        let msgs = vec![
            ChatMessage::user("q".to_string()),
            ChatMessage::assistant("a".to_string()),
        ];
        let ts0 = msgs[0].ts().to_string();
        let json = serde_json::to_value(&msgs).unwrap();
        let back: Vec<ChatMessage> = parse_messages(&json).unwrap();
        assert_eq!(back[0].ts(), ts0, "timestamp lost in roundtrip");
        assert!(matches!(&back[1], ChatMessage::Assistant { text, .. } if text == "a"));
    }

    #[test]
    fn load_session_end_to_end() {
        // Write a legacy-style session file and load it via the app.
        let dir = std::env::temp_dir().join(format!("rustama-ts-load-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sess = dir.join("legacytest.session.rustama");
        std::fs::write(
            &sess,
            r#"{"messages": [{"App": "Welcome"}, {"User": "hi"}, {"Assistant": "hello!"}]}"#,
        )
        .unwrap();
        // sessions_dir() is Documents/rustama — load_session looks there,
        // so test via parse_messages on the raw file instead.
        let raw = std::fs::read_to_string(&sess).unwrap();
        let data: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let msgs = parse_messages(&data["messages"]).unwrap();
        assert_eq!(msgs.len(), 3);
        assert!(matches!(&msgs[1], ChatMessage::User { text, .. } if text == "hi"));
        let _ = std::fs::remove_dir_all(&dir);
        // Keep test_app referenced so the helper stays used if extended.
        let _ = test_app();
    }

    #[test]
    fn real_legacy_sessions_in_documents_dir_parse() {
        // Runs against the developer's actual saved sessions — skips
        // silently when the directory does not exist.
        let dir = dirs_home().join("Documents/rustama");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return; // not on this machine
        };
        let mut checked = 0;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(".session.rustama") {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(entry.path()) else { continue };
            let Ok(data) = serde_json::from_str::<serde_json::Value>(&raw) else { continue };
            let msgs = parse_messages(&data["messages"])
                .unwrap_or_else(|e| panic!("{} failed to parse: {}", name, e));
            assert!(!msgs.is_empty(), "{} is empty", name);
            checked += 1;
        }
        assert!(checked > 0, "no sessions found in {}", dir.display());
        eprintln!("checked {} real session files", checked);
    }
}

#[cfg(test)]
mod model_dialog_cloud_tests {
    use super::{App, KeyCode, KeyEvent, KeyModifiers, ModelDialogFocus, safe_prefix};
    use crate::config::{CloudModel, CloudProvider, Config, ModelParams, ModelPricing, ReasoningParam};

    fn test_app() -> App {
        let cfg = Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..Config::default()
        };
        App::new(cfg)
    }

    fn cloud(name: &str) -> CloudModel {
        CloudModel {
            name: name.to_string(),
            api_url: "https://example.invalid/v1/chat/completions".to_string(),
            api_key: "k".to_string(),
            api_model: name.to_string(),
            params: ModelParams::default(),
            pricing: ModelPricing {
                input_per_mtok: Some(3.0),
                output_per_mtok: Some(15.0),
                cached_read_per_mtok: None,
                cache_write_per_mtok: None,
            },
            reasoning_param: ReasoningParam::ReasoningEffort,
            provider_api: CloudProvider::default(),
        }
    }

    #[test]
    fn combined_entries_list_ollama_then_cloud() {
        let mut app = test_app();
        app.available_models = vec!["llama3.2:3b".into(), "qwen3:8b".into()];
        app.cloud_models = vec![cloud("mistral-small")];
        let entries = app.model_dialog_entries();
        assert_eq!(
            entries,
            vec![
                ("llama3.2:3b".to_string(), false),
                ("qwen3:8b".to_string(), false),
                ("mistral-small".to_string(), true),
            ]
        );
    }

    #[test]
    fn cloud_only_still_lists_entries() {
        // Cloud models must appear in the dialog even when Ollama has no
        // models (or has not answered yet).
        let mut app = test_app();
        app.available_models.clear();
        app.cloud_models = vec![cloud("mistral-small"), cloud("kimi-k3")];
        assert_eq!(app.model_dialog_entries().len(), 2);
        assert!(app.model_dialog_entries().iter().all(|(_, c)| *c));
    }

    #[test]
    fn duplicate_name_listed_once_as_cloud() {
        // A name in both places is what selecting it uses (cloud wins),
        // so it must be shown once, flagged cloud — not twice.
        let mut app = test_app();
        app.available_models = vec!["mistral-small".into()];
        app.cloud_models = vec![cloud("mistral-small")];
        assert_eq!(app.model_dialog_entries().len(), 1);
        assert_eq!(app.model_dialog_entries()[0], ("mistral-small".to_string(), true));
    }

    #[test]
    fn cloud_label_carries_marker_and_current_tag() {
        assert_eq!(
            App::model_dialog_label("mistral-small", true, false),
            "mistral-small ☁"
        );
        assert_eq!(
            App::model_dialog_label("mistral-small", true, true),
            "mistral-small ☁ (current)"
        );
        assert_eq!(
            App::model_dialog_label("llama3.2:3b", false, true),
            "llama3.2:3b (current)"
        );
        assert_eq!(
            App::model_dialog_label("llama3.2:3b", false, false),
            "llama3.2:3b"
        );
    }

    #[test]
    fn cloud_label_fits_dialog_width() {
        // Dialog is 56 cols; the label must stay within the inner width
        // even with the ☁ and (current) markers appended.
        let long = "a-very-long-cloud-model-name/turbo/edition".repeat(3);
        let label = App::model_dialog_label(&long, true, true);
        assert!(label.chars().count() <= 46 + 2 + 10, "label too wide: {}", label);
        assert!(label.ends_with("☁ (current)"), "markers clipped: {}", label);
        assert!(long.starts_with(safe_prefix(&long, 43)));
    }

    #[test]
    fn confirm_selects_cloud_model_from_combined_list() {
        let mut app = test_app();
        app.available_models = vec!["llama3.2:3b".into()];
        app.cloud_models = vec![cloud("mistral-small")];
        app.show_model_dialog = true;
        app.model_dialog_selection = 1; // the cloud entry
        app.confirm_model_selection();
        assert_eq!(app.model_name, "mistral-small");
        assert!(!app.show_model_dialog);
        assert!(
            app.status_message.contains("mistral-small"),
            "status: {}",
            app.status_message
        );
    }

    #[test]
    fn keys_move_through_cloud_entries() {
        // Down past the last Ollama model must land on the cloud entry,
        // not stop at the Ollama-only boundary.
        let mut app = test_app();
        app.available_models = vec!["llama3.2:3b".into()];
        app.cloud_models = vec![cloud("mistral-small")];
        app.show_model_dialog = true;
        app.model_dialog_focus = ModelDialogFocus::List;
        app.handle_model_dialog_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.model_dialog_selection, 1);
        app.handle_model_dialog_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        // Enter on List moves focus to Confirm; second Enter confirms.
        assert_eq!(app.model_dialog_focus, ModelDialogFocus::Confirm);
        app.handle_model_dialog_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.model_name, "mistral-small");
    }

    #[test]
    fn enter_confirm_wraps_onto_cloud_entry() {
        // Up from the first entry wraps to the last — a cloud model.
        let mut app = test_app();
        app.available_models = vec!["llama3.2:3b".into()];
        app.cloud_models = vec![cloud("mistral-small")];
        app.show_model_dialog = true;
        app.model_dialog_focus = ModelDialogFocus::List;
        app.handle_model_dialog_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app.model_dialog_selection, 1);
    }
}

#[cfg(test)]
mod slash_config_tests {
    use super::*;
    use crate::config::ModelPricing;
    use std::collections::HashMap;

    fn test_app() -> App {
        let cfg = crate::config::Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..crate::config::Config::default()
        };
        App::new(cfg)
    }

    fn fake_files() -> ModelsConfFiles {
        let dir = PathBuf::from("/tmp/fake-rustama-conf");
        let mut default = ModelParams::default();
        default.temperature = 0.7;
        let mut qwen = ModelParams::default();
        qwen.seed = Some(42);
        qwen.num_ctx = Some(32768);
        let mut per_model = HashMap::new();
        per_model.insert("qwen3:8b".to_string(), qwen);
        let store = ModelParamsStore { default, per_model };

        let mut cloud_default = ModelParams::default();
        cloud_default.reasoning_effort = Some("high".to_string());
        cloud_default.tool_choice = Some("auto".to_string());
        let mut pricing = ModelPricing::default();
        pricing.input_per_mtok = Some(2.0);
        pricing.output_per_mtok = Some(10.0);

        let mut kimi_params = ModelParams::default();
        kimi_params.max_output_tokens = Some(262144);
        let cloud = vec![CloudModel {
            name: "kimi-k3".to_string(),
            api_url: "https://api.moonshot.ai/v1/chat/completions".to_string(),
            api_key: "sk-real".to_string(),
            api_model: "kimi-k3".to_string(),
            params: kimi_params,
            pricing: pricing.clone(),
            reasoning_param: ReasoningParam::ReasoningEffort,
            provider_api: CloudProvider::default(),
        }];

        ModelsConfFiles {
            ollama_path: dir.join(crate::config::OLLAMA_MODELS_FILE),
            ollama: Some(store),
            cloud_path: dir.join(crate::config::CLOUD_MODELS_FILE),
            cloud_models: Some(cloud),
            cloud_default: Some((cloud_default, pricing)),
        }
    }

    #[test]
    fn config_shows_only_defaults_from_models_conf_files() {
        let mut app = test_app();
        app.model_name = "qwen3:8b".to_string();
        let files = fake_files();
        let out = app.render_config("/tmp/fake-rustama-conf/rustama.conf", Some(&files));

        // Both models*conf files are named with their [default] sections.
        assert!(out.contains("models_ollama.conf"), "out: {out}");
        assert!(out.contains("models_cloud.conf"), "out: {out}");
        assert!(out.contains("Ollama model defaults"), "out: {out}");
        assert!(out.contains("Cloud model defaults"), "out: {out}");
        assert!(out.contains("[default]"), "out: {out}");
        // Ollama [default] value from the file, not the program default.
        assert!(out.contains("temperature    = 0.7"), "out: {out}");
        // Cloud [default] with its pricing.
        assert!(out.contains("tool_choice    = auto"), "out: {out}");
        assert!(out.contains("effort         = high"), "out: {out}");
        assert!(out.contains("$2/$10 per 1M"), "out: {out}");
        // Per-model sections are NOT shown.
        assert!(!out.contains("[qwen3:8b]"), "out: {out}");
        assert!(!out.contains("seed           = 42"), "out: {out}");
        assert!(!out.contains("[kimi-k3]"), "out: {out}");
        assert!(!out.contains("max_tokens     = 262144"), "out: {out}");
        // Effective block for the current model still present.
        assert!(
            out.contains("Effective parameters for current model 'qwen3:8b'"),
            "out: {out}"
        );
    }

    #[test]
    fn config_without_files_falls_back_to_startup_values() {
        let app = test_app();
        let out = app.render_config("/tmp/x/rustama.conf", None);
        assert!(out.contains("(config dir not found)"), "out: {out}");
        // In-memory startup store still rendered under [default].
        assert!(out.contains("[default]"), "out: {out}");
        assert!(out.contains("temperature"), "out: {out}");
    }

    #[test]
    fn slash_config_runs_and_names_config_file() {
        let app = test_app();
        let out = app.slash_config();
        assert!(out.contains("Config file:"), "out: {out}");
        assert!(out.contains("Ollama model defaults"), "out: {out}");
        assert!(out.contains("Cloud model defaults"), "out: {out}");
        assert!(out.contains("timeout_secs   = 300"), "out: {out}");
    }
}

#[cfg(test)]
mod slash_model_tests {
    use super::*;
    use crate::config::ModelPricing;
    use std::collections::HashMap;

    fn test_app() -> App {
        let cfg = crate::config::Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..crate::config::Config::default()
        };
        App::new(cfg)
    }

    fn store_with_section() -> ModelParamsStore {
        let mut per_model = HashMap::new();
        let mut qwen = ModelParams::default();
        qwen.temperature = 0.2;
        per_model.insert("qwen3:8b".to_string(), qwen);
        ModelParamsStore {
            default: ModelParams::default(),
            per_model,
        }
    }

    #[test]
    fn model_no_arg_shows_current_ollama_model_config() {
        let mut app = test_app();
        app.model_name = "qwen3:8b".to_string();
        let out = app.render_model_info(&store_with_section(), &[]);
        assert!(out.contains("Current model: qwen3:8b [ollama]"), "out: {out}");
        assert!(out.contains("From models_ollama.conf [qwen3:8b]:"), "out: {out}");
        assert!(out.contains("temperature    = 0.2"), "out: {out}");
        assert!(out.contains("Effective this session"), "out: {out}");
    }

    #[test]
    fn model_no_arg_falls_back_to_default_section() {
        let app = test_app();
        let out = app.render_model_info(&store_with_section(), &[]);
        // Default model has no named section -> [default] is shown.
        assert!(out.contains("From models_ollama.conf [default]:"), "out: {out}");
    }

    #[test]
    fn model_no_arg_shows_cloud_model_config() {
        let mut app = test_app();
        app.model_name = "kimi-k3".to_string();
        let mut pricing = ModelPricing::default();
        pricing.input_per_mtok = Some(2.0);
        pricing.output_per_mtok = Some(10.0);
        let mut params = ModelParams::default();
        params.tool_choice = Some("auto".to_string());
        let cloud = vec![CloudModel {
            name: "kimi-k3".to_string(),
            api_url: "https://api.moonshot.ai/v1/chat/completions".to_string(),
            api_key: "sk-real".to_string(),
            api_model: "kimi-k3-pro".to_string(),
            params,
            pricing,
            reasoning_param: ReasoningParam::ReasoningEffort,
            provider_api: CloudProvider::default(),
        }];
        let out = app.render_model_info(&ModelParamsStore {
            default: ModelParams::default(),
            per_model: HashMap::new(),
        }, &cloud);
        assert!(out.contains("Current model: kimi-k3 [cloud]"), "out: {out}");
        assert!(out.contains("api_url   = https://api.moonshot.ai/v1/chat/completions"), "out: {out}");
        assert!(out.contains("api_model = kimi-k3-pro"), "out: {out}");
        assert!(out.contains("pricing   = $2/$10 per 1M"), "out: {out}");
        assert!(out.contains("From models_cloud.conf:"), "out: {out}");
        assert!(out.contains("tool_choice    = auto"), "out: {out}");
    }

    #[test]
    fn use_no_arg_still_opens_dialog_and_model_switches() {
        let mut app = test_app();
        app.available_models = vec!["llama3.2:3b".into(), "qwen3:8b".into()];
        let out = app.slash_use(None);
        assert!(app.show_model_dialog, "out: {out}");
        assert!(out.contains("Current model:"), "out: {out}");

        let out = app.slash_model(Some("qwen3:8b"));
        assert_eq!(app.model_name, "qwen3:8b");
        assert!(out.contains("Model set to: qwen3:8b"), "out: {out}");
        assert!(!app.show_model_dialog || app.model_name == "qwen3:8b");
    }
}

#[cfg(test)]
mod edit_mode_tests {
    use super::{App, ChatMessage};
    use crate::config::Config;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn test_app() -> App {
        let cfg = Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-edit-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..Config::default()
        };
        let mut app = App::new(cfg);
        app.session_dir =
            std::env::temp_dir().join(format!("rustama-edit-test-{}", std::process::id()));
        app
    }

    fn app_with_history() -> App {
        let mut app = test_app();
        app.messages = vec![
            ChatMessage::user("hello".to_string()),
            ChatMessage::assistant("hi there".to_string()),
            ChatMessage::tool_call("bash".to_string(), "{}".to_string(), Some("call_bash".to_string())),
            ChatMessage::tool_result("bash".to_string(), "ok".to_string(), Some("call_bash".to_string())),
            ChatMessage::user("bye".to_string()),
        ];
        app
    }

    #[test]
    fn f4_toggles_edit_mode() {
        let mut app = test_app();
        assert!(!app.edit_mode);
        app.handle_global_key(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE));
        assert!(app.edit_mode);
        // Cursor starts on the last message.
        assert_eq!(app.edit_selection, app.messages.len() - 1);
        app.handle_global_key(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE));
        assert!(!app.edit_mode);
    }

    #[test]
    fn edit_mode_refused_while_loading() {
        let mut app = test_app();
        app.is_loading = true;
        app.toggle_edit_mode();
        assert!(!app.edit_mode);
        assert!(app.status_message.contains("Stop the request"));
    }

    #[test]
    fn delete_removes_selected_message() {
        let mut app = app_with_history();
        app.toggle_edit_mode();
        app.edit_selection = 0;
        let before = app.messages.len();
        app.delete_selected_message();
        assert_eq!(app.messages.len(), before - 1);
        // The "hello" user message is gone.
        assert!(!app.messages.iter().any(|m| matches!(m, ChatMessage::User { text, .. } if text == "hello")));
    }

    #[test]
    fn deleting_tool_call_removes_its_result_pair() {
        let mut app = app_with_history();
        app.toggle_edit_mode();
        app.edit_selection = 2; // the ToolCall
        let before = app.messages.len();
        app.delete_selected_message();
        // Both the call and its result are removed (no orphaned tool id).
        assert_eq!(app.messages.len(), before - 2);
        assert!(!app.messages.iter().any(|m| matches!(m, ChatMessage::ToolCall { .. })));
        assert!(!app.messages.iter().any(|m| matches!(m, ChatMessage::ToolResult { .. })));
        assert!(app.status_message.contains("pair"));
    }

    #[test]
    fn deleting_tool_result_removes_its_call_pair() {
        let mut app = app_with_history();
        app.toggle_edit_mode();
        app.edit_selection = 3; // the ToolResult
        let before = app.messages.len();
        app.delete_selected_message();
        assert_eq!(app.messages.len(), before - 2);
        assert!(!app.messages.iter().any(|m| matches!(m, ChatMessage::ToolCall { .. })));
    }

    #[test]
    fn n_and_p_select_messages_and_clamp_to_bounds() {
        let mut app = app_with_history();
        app.toggle_edit_mode();
        assert_eq!(app.status_message, "Editing context");
        app.edit_selection = 0;
        app.handle_global_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
        assert_eq!(app.edit_selection, 0);
        app.handle_global_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        assert_eq!(app.edit_selection, 1);
        app.handle_global_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
        assert_eq!(app.edit_selection, 0);
        for _ in 0..100 {
            app.handle_global_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        }
        assert_eq!(app.edit_selection, app.messages.len() - 1);
    }

    #[test]
    fn begin_and_commit_message_edit_updates_text() {
        let mut app = app_with_history();
        app.toggle_edit_mode();
        app.edit_selection = 0;
        app.begin_message_edit();
        assert!(app.editing_message);
        assert_eq!(app.textarea.lines().join("\n"), "hello");
        // Replace the text and commit.
        app.textarea = ratatui_textarea::TextArea::default();
        app.textarea.insert_str("edited");
        app.commit_message_edit();
        assert!(!app.editing_message);
        assert!(matches!(&app.messages[0], ChatMessage::User { text, .. } if text == "edited"));
        assert!(app.textarea.lines().join("").is_empty());
    }

    #[test]
    fn cancel_message_edit_leaves_text_untouched() {
        let mut app = app_with_history();
        app.toggle_edit_mode();
        app.edit_selection = 0;
        app.begin_message_edit();
        app.textarea.insert_str("XXX");
        app.cancel_message_edit();
        assert!(!app.editing_message);
        assert!(matches!(&app.messages[0], ChatMessage::User { text, .. } if text == "hello"));
    }

    #[test]
    fn edit_mode_enter_commits_instead_of_sending() {
        let mut app = app_with_history();
        app.toggle_edit_mode();
        app.edit_selection = 0;
        app.begin_message_edit();
        app.textarea.insert_str(" world");
        // Enter routes to commit_message_edit, not send_to_ollama.
        app.handle_global_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!app.editing_message);
        assert!(matches!(&app.messages[0], ChatMessage::User { text, .. } if text == "hello world"));
        assert!(!app.is_loading, "no request fired");
    }

    #[test]
    fn esc_in_editor_cancels_not_exits_edit_mode() {
        let mut app = app_with_history();
        app.toggle_edit_mode();
        app.begin_message_edit();
        app.handle_global_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.editing_message);
        assert!(app.edit_mode, "still in edit mode after cancelling the editor");
        // Second Esc leaves edit mode.
        app.handle_global_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.edit_mode);
    }

    #[test]
    fn edit_tool_call_arguments_roundtrip() {
        let mut app = app_with_history();
        app.toggle_edit_mode();
        app.edit_selection = 2; // ToolCall
        app.begin_message_edit();
        assert_eq!(app.textarea.lines().join("\n"), "{}");
        app.textarea = ratatui_textarea::TextArea::default();
        app.textarea.insert_str("{\"path\":\"/tmp\"}");
        app.commit_message_edit();
        assert!(matches!(&app.messages[2], ChatMessage::ToolCall { arguments, .. } if arguments == "{\"path\":\"/tmp\"}"));
    }

    #[test]
    fn delete_key_removes_message_via_keyboard_after_confirmation() {
        let mut app = app_with_history();
        app.toggle_edit_mode();
        app.edit_selection = 4; // "bye"
        app.handle_global_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert!(app.show_delete_confirm);
        assert!(app.messages.iter().any(|m| matches!(m, ChatMessage::User { text, .. } if text == "bye")));
        // The safe default is Cancel; Y explicitly confirms removal.
        app.handle_global_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(!app.show_delete_confirm);
        assert!(!app.messages.iter().any(|m| matches!(m, ChatMessage::User { text, .. } if text == "bye")));
    }

    #[test]
    fn delete_confirmation_defaults_to_cancel() {
        let mut app = app_with_history();
        app.toggle_edit_mode();
        app.edit_selection = 0;
        let before = app.messages.len();
        app.handle_global_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert!(app.show_delete_confirm);
        app.handle_global_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!app.show_delete_confirm);
        assert_eq!(app.messages.len(), before);
        assert_eq!(app.edit_selection, 0);
    }

    #[test]
    fn slash_edit_toggles_edit_mode() {
        let mut app = app_with_history();
        let _ = app.handle_slash_command("/edit");
        assert!(app.edit_mode);
        let _ = app.handle_slash_command("/edit");
        assert!(!app.edit_mode);
    }
}
