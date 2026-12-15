use std::io;
use std::time::Duration;

use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, MouseButton, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};

use ratatui::prelude::*;
use ratatui::widgets::*;

mod app;
mod config;
mod lsp;
mod markdown;
mod primary_selection;
mod spinners;
mod tools;
mod ui;
use app::{
    App, ChatMessage, EditMarker, EditMarkerHit, Focus, InputMode, LspDialogFocus,
    ModelDialogFocus, SaveDialogFocus, SettingsFocus,
};
use config::Config;
use markdown::render_markdown;
use ui::{Button, CODE_BLOCK_BG, ConfirmationBox, FileActionDialog, MC_GREEN, Theme, dialog_block};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture);
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        original_hook(info);
    }));

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut app = App::new(Config::load());
    let result = run_app(&mut terminal, &mut app);

    crate::app::log_to_file(
        app.is_logging,
        &app.log_file,
        &app.session_id,
        "END",
        "Program exited",
    );

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture,
        DisableBracketedPaste
    )?;
    terminal.show_cursor()?;

    if let Err(e) = result {
        eprintln!("Error: {}", e);
    }

    Ok(())
}

fn run_app<B: Backend>(terminal: &mut Terminal<B>, app: &mut App) -> io::Result<()>
where
    io::Error: From<<B as Backend>::Error>,
{
    // Redraw-on-change loop: repainting the whole UI ~20x/s even when
    // nothing changed burned ~10% CPU idle. Instead we draw once, then
    // only again when something observable changed — an input event, a
    // streamed chunk, a model/ctx reply, or child output in the embedded
    // terminal (signalled via `screen_dirty` from the PTY reader thread).
    // While a request streams we keep repainting every tick so the
    // status-bar throbber animates.
    let mut dirty = true;
    // Terminal panel visibility/layout also changes when the child
    // process exits on its own — no event or chunk signals that.
    let mut term_was_shown = app.terminal_state.visible && app.terminal_state.is_running();
    // The menu-bar clock (HH:MM) needs one repaint per minute.
    let mut last_clock_min = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / 60;

    loop {
        let now_min = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            / 60;
        if now_min != last_clock_min {
            last_clock_min = now_min;
            dirty = true;
        }

        let term_shown = app.terminal_state.visible && app.terminal_state.is_running();
        if term_shown != term_was_shown {
            dirty = true;
            term_was_shown = term_shown;
        }
        if app
            .terminal_state
            .screen_dirty
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            dirty = true;
        }
        if app.is_loading {
            // Throbber animation + streaming text.
            dirty = true;
        }

        if dirty {
            terminal.draw(|f| ui(f, app))?;
            dirty = false;
        }

        if event::poll(Duration::from_millis(50))? {
            let size = terminal.size()?;
            app.terminal_height = size.height;

            // Keyboard and mouse always work — even while a request is
            // streaming or waiting to retry. Only *sending* is blocked
            // while busy (App shows a warning on send attempts).
            handle_event(app, event::read()?, terminal)?;
            while event::poll(Duration::ZERO)? {
                handle_event(app, event::read()?, terminal)?;
            }
            dirty = true;
        }

        if app.check_responses() {
            dirty = true;
        }
        if app.check_model_responses() {
            dirty = true;
        }
        // Answer terminal queries (cursor position, device attributes)
        // coming from the child program.
        app.terminal_state.flush_replies();

        if app.should_quit {
            return Ok(());
        }
    }
}

/// Dispatch a single terminal event to the app. Used for both the first
/// polled event and the drain loop that follows it.
fn handle_event<B: Backend>(
    app: &mut App,
    ev: Event,
    terminal: &mut Terminal<B>,
) -> io::Result<()>
where
    io::Error: From<<B as Backend>::Error>,
{
    match ev {
        Event::Key(key) => {
            app.handle_global_key(key);
        }
        // Bracketed paste: the terminal wraps pasted text in special
        // escape sequences so it arrives as ONE event, not as individual
        // keystrokes — newlines in the text are kept as literal newline
        // characters and never trigger the Enter/"send to model" path.
        Event::Paste(text) => {
            app.handle_paste(&text);
        }
        Event::Mouse(mouse) => {
            // Track the pointer so a held-down button un-highlights when
            // dragged off (the release position alone decides the action).
            app.mouse_pos = (mouse.column, mouse.row);
            match mouse.kind {
                MouseEventKind::ScrollUp => app.scroll_up(),
                MouseEventKind::ScrollDown => app.scroll_down(),
                MouseEventKind::Down(MouseButton::Left) => {
                    let size = terminal.size()?;
                    app.handle_click(mouse.column, mouse.row, size.width, size.height);
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    let size = terminal.size()?;
                    app.handle_mouse_up(mouse.column, mouse.row, size.width, size.height);
                }
                MouseEventKind::Drag(MouseButton::Left) => {
                    let size = terminal.size()?;
                    let input_start = size.height.saturating_sub(6 + app.bottom_rows());
                    app.handle_mouse_drag(mouse.row, input_start);
                }
                _ => {}
            }
        }
        _ => {}
    }
    Ok(())
}

fn ui(f: &mut Frame, app: &mut App) {
    let area = f.area();

    // Bottom rows: the keybar (F-key strip) is always the last line;
    // the hint bar sits right above it (second-to-last line) and is
    // only shown when `hintbar = on` in the config.
    let hintbar_rows = app.bottom_rows() - 1;
    let main_chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(hintbar_rows),
        Constraint::Length(1),
    ])
    .split(area);

    app.main_menu.render_bar(f, main_chunks[0], &app.theme);
    if app.hintbar {
        render_hintbar(f, app, main_chunks[2]);
    }
    render_keybar(f, app, main_chunks[3]);

    let show_terminal = app.terminal_state.visible && app.terminal_state.is_running();

    // The status bar always has content (the mode indicator), so it is
    // always rendered between the output and input areas.
    if show_terminal {
        let content_chunks = Layout::horizontal([
            Constraint::Percentage(100 - app.terminal_state.width_pct),
            Constraint::Percentage(app.terminal_state.width_pct),
        ])
        .split(main_chunks[1]);

        let left_chunks = Layout::vertical([
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(5),
        ])
        .split(content_chunks[0]);
        app.output_width = left_chunks[0].width;
        render_output(f, app, left_chunks[0]);
        render_status_bar(f, app, left_chunks[1]);
        render_input(f, app, left_chunks[2]);
        // Keep the PTY size in sync with the panel's inner area so
        // full-screen apps lay themselves out correctly.
        let term_area = content_chunks[1];
        app.terminal_state.resize(
            term_area.width.saturating_sub(2),
            term_area.height.saturating_sub(2),
        );
        render_terminal_panel(f, app, term_area);
    } else {
        let content_chunks = Layout::vertical([
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(5),
        ])
        .split(main_chunks[1]);
        app.output_width = content_chunks[0].width;
        render_output(f, app, content_chunks[0]);
        render_status_bar(f, app, content_chunks[1]);
        render_input(f, app, content_chunks[2]);
    }

    if app.main_menu.is_open() {
        app.main_menu.render_submenu(f, main_chunks[0], &app.theme);
    }

    if app.show_about {
        let mb = app.about_box();
        // Pressed look: held down AND the pointer is still on the OK button.
        let pressed = app.pressed_button == Some(app::PressedButton::MessageBoxOk)
            && mb.hit_test(app.mouse_pos.0, app.mouse_pos.1, area);
        mb.render(f, area, true, pressed, &app.theme);
    }

    if app.show_quit_confirm {
        let cb = ConfirmationBox::new("Confirm Quit", "Are you sure you want to quit?");
        let pressed = match (
            app.pressed_button,
            cb.hit_test(app.mouse_pos.0, app.mouse_pos.1, area),
        ) {
            (Some(app::PressedButton::QuitConfirmYes), ui::ConfirmHit::Yes) => {
                Some(ui::ConfirmFocus::Yes)
            }
            (Some(app::PressedButton::QuitConfirmNo), ui::ConfirmHit::No) => {
                Some(ui::ConfirmFocus::No)
            }
            _ => None,
        };
        cb.render(f, area, app.quit_confirm_focus, pressed, &app.theme);
    }

    if app.show_delete_confirm {
        let cb = app.delete_confirmation_box();
        let pressed = match (
            app.pressed_button,
            cb.hit_test(app.mouse_pos.0, app.mouse_pos.1, area),
        ) {
            (Some(app::PressedButton::DeleteMessageYes), ui::ConfirmHit::Yes) => {
                Some(ui::ConfirmFocus::Yes)
            }
            (Some(app::PressedButton::DeleteMessageNo), ui::ConfirmHit::No) => {
                Some(ui::ConfirmFocus::No)
            }
            _ => None,
        };
        cb.render(f, area, app.delete_confirm_focus, pressed, &app.theme);
    }

    if app.show_model_dialog {
        render_model_dialog(f, app, area);
    }

    if app.show_workflow_dialog {
        render_workflow_dialog(f, app, area);
    }
    if app.show_load_dialog {
        render_load_dialog(f, app, area);
    }

    if app.show_file_dialog {
        render_file_dialog(f, app, area);
    }

    if app.show_save_dialog {
        render_save_dialog(f, app, area);
    }

    if app.show_settings_dialog {
        render_settings_dialog(f, app, area);
    }

    if app.show_lsp_dialog {
        render_lsp_dialog(f, app, area);
    }

    if app.show_theme_dialog {
        let dlg = app.build_theme_dialog(area);
        dlg.render(f, area, &app.theme);
    }

    if app.show_retry_paused {
        let mb = ui::MessageBox::new("Retry Paused", &app.retry_paused_message);
        // Pressed look: held down AND the pointer is still on the OK button.
        let pressed = app.pressed_button == Some(app::PressedButton::MessageBoxOk)
            && mb.hit_test(app.mouse_pos.0, app.mouse_pos.1, area);
        mb.render(f, area, true, pressed, &app.theme);
    }
}

/// Style for one line of a tool result in the chat output.
///
/// **Per-tool dispatch**: only `edit_file` embeds a unified diff as its
/// result, so only there do `+`/`-`/`@@` lines get diff colors — the old
/// global heuristic mis-colored other tools' output (a `read_file` of
/// Rust code with `+ Add` lines, Python `@decorator`s, `lsp_diagnostics`
/// hits, …). Every other tool renders plain dim lines for now; add a
/// new arm here (with its own `*_result_line_style` helper) when a
/// tool needs its own result markup.
///
/// The auto-appended LSP diagnostics section (everything from the
/// `"Diagnostics: "` marker to the end of the result, see
/// `App::maybe_append_lsp_diagnostics`) renders **magenta** in any
/// tool's result — `lsp_section` tells whether the line is inside it
/// (the caller tracks the marker while walking the lines).
fn tool_result_line_style(tool: &str, line: &str, lsp_section: bool, theme: &Theme) -> Style {
    if lsp_section {
        return Style::default().fg(Color::Magenta);
    }
    match tool {
        "edit_file" => edit_file_result_line_style(line, theme),
        _ => Style::default().fg(theme.diff_fg),
    }
}

/// Diff coloring for `edit_file` results: `+` added lines green,
/// `-` removed lines red, `@@` hunk headers cyan; `--- ` old-file and
/// `+++ ` new-file headers colored like their diff counterparts.
fn edit_file_result_line_style(line: &str, theme: &Theme) -> Style {
    if line.starts_with("--- ") {
        Style::default().fg(theme.diff_minus).bg(theme.diff_bg)
    } else if line.starts_with("+++ ") {
        Style::default().fg(theme.diff_plus).bg(theme.diff_bg)
    } else if line.starts_with('+') {
        Style::default().fg(theme.diff_plus).bg(theme.diff_bg)
    } else if line.starts_with('-') {
        Style::default().fg(theme.diff_minus).bg(theme.diff_bg)
    } else if line.starts_with('@') {
        Style::default().fg(Color::Cyan).bg(theme.diff_bg)
    } else {
        Style::default().fg(theme.diff_fg).bg(theme.diff_bg)
    }
}

/// Whether a tool's result renders in full — bypassing the 500-byte
/// preview and the 20-line cap. `edit_file` results are unified diffs:
/// the whole change must stay visible (no shortening), so it renders
/// untruncated. Other tools keep the compact preview; add arms here
/// when a tool needs its full output shown.
fn tool_result_renders_full(name: &str) -> bool {
    match name {
        "edit_file" => true,
        _ => false,
    }
}

/// Build a message's first line for edit mode and return the display
/// widths of its two marker spans. Those same widths are used to build
/// the screen-space hit map after the paragraph's final scroll is known.
fn decorate_edit_marker_line(
    line: Line<'static>,
    selected: bool,
    theme: &Theme,
) -> (Line<'static>, u16, u16) {
    let marker_style = {
        let base = Style::default()
            .fg(Color::Black)
            .bg(theme.dialog_focus_bg)
            .add_modifier(Modifier::BOLD);
        if selected {
            base.add_modifier(Modifier::REVERSED)
        } else {
            base
        }
    };
    let edit = "[\u{270E}]"; // ✎ pencil
    let del = "[\u{2716}]"; // ✖ cross
    let edit_width = edit.chars().count() as u16;
    let delete_width = del.chars().count() as u16;
    let spans = vec![
        Span::styled(edit.to_string(), marker_style),
        Span::raw("  "),
        Span::styled(del.to_string(), marker_style),
        Span::raw(" "),
    ];
    let mut spans = spans;
    spans.extend(line.spans);
    (Line::from(spans), edit_width, delete_width)
}

fn render_output(f: &mut Frame, app: &mut App, area: Rect) {
    let streaming_len = if app.is_loading {
        app.streaming_text.len()
    } else {
        0
    };
    let streaming_thinking_len = if app.is_loading {
        app.streaming_thinking.len()
    } else {
        0
    };
    let output_width = area.width.saturating_sub(4) as usize;

    let history_changed = app.messages.len() != app.cached_msg_count
        || app.history_revision != app.cached_history_revision
        || app.cached_width as usize != output_width
        || app.cached_edit_mode != app.edit_mode
        || (app.edit_mode && app.cached_edit_selection != app.edit_selection);
    let streaming_changed = app.is_loading
        && (streaming_len != app.cached_streaming_len
            || streaming_thinking_len != app.cached_streaming_thinking_len);

    if history_changed {
        let mut hist: Vec<Line<'static>> = Vec::new();
        // Message index → index of its first line in `hist` (before
        // wrapping). Used by edit mode to place the [✎]/[✖] markers
        // and to map clicks back to messages.
        let mut msg_first_lines: Vec<usize> = Vec::with_capacity(app.messages.len());
        let mut tool_call_num: usize = 0;
        // tool_call_id → "#N TOOL CALL" number, so results pair with
        // their call even when a round pushes results out of order.
        let mut call_numbers: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        // Positional fallback for id-less results (text-parsed calls).
        let mut result_num: usize = 0;

        for msg in &app.messages {
            msg_first_lines.push(hist.len());
            match msg {
                ChatMessage::User { text, ts } => {
                    for (i, line) in text.lines().enumerate() {
                        let mut spans = vec![
                            Span::styled(
                                " > ",
                                Style::default()
                                    .fg(Color::Cyan)
                                    .add_modifier(Modifier::BOLD),
                            ),
                        ];
                        // Timestamp banner on the first line of the
                        // message; empty ts (legacy session) is skipped.
                        if i == 0 && !ts.is_empty() {
                            spans.push(Span::styled(
                                format!("[{}] ", ts),
                                Style::default().fg(app.theme.timestamp_fg),
                            ));
                        }
                        spans.push(Span::styled(
                            line.to_string(),
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ));
                        hist.push(Line::from(spans));
                    }
                    hist.push(Line::from(""));
                }
                ChatMessage::Assistant { text, ts } => {
                    // Dim timestamp banner above the response body.
                    if !ts.is_empty() {
                        hist.push(Line::from(Span::styled(
                            format!("  [{}]", ts),
                            Style::default().fg(app.theme.timestamp_fg),
                        )));
                    }
                    let mut md_lines = render_markdown(text, &app.theme);
                    hist.append(&mut md_lines);
                }
                ChatMessage::System { text, ts } => {
                    for (i, text_line) in text.lines().enumerate() {
                        if i == 0 && !ts.is_empty() {
                            hist.push(Line::from(vec![
                                Span::styled(
                                    format!("  [{}] ", ts),
                                    Style::default().fg(app.theme.timestamp_fg),
                                ),
                                Span::styled(
                                    text_line.to_string(),
                                    Style::default()
                                        .fg(app.theme.system_fg)
                                        .add_modifier(Modifier::ITALIC),
                                ),
                            ]));
                        } else {
                            hist.push(Line::from(Span::styled(
                                format!("  {}", text_line),
                                Style::default()
                                    .fg(app.theme.system_fg)
                                    .add_modifier(Modifier::ITALIC),
                            )));
                        }
                    }
                    hist.push(Line::from(""));
                }
                ChatMessage::App { text, ts } => {
                    for (i, text_line) in text.lines().enumerate() {
                        if i == 0 && !ts.is_empty() {
                            hist.push(Line::from(vec![
                                Span::styled(
                                    format!("  [{}] ", ts),
                                    Style::default().fg(app.theme.timestamp_fg),
                                ),
                                Span::styled(
                                    text_line.to_string(),
                                    Style::default()
                                        .fg(app.theme.system_fg)
                                        .add_modifier(Modifier::ITALIC),
                                ),
                            ]));
                        } else {
                            hist.push(Line::from(Span::styled(
                                format!("  {}", text_line),
                                Style::default()
                                    .fg(app.theme.system_fg)
                                    .add_modifier(Modifier::ITALIC),
                            )));
                        }
                    }
                    hist.push(Line::from(""));
                }
                ChatMessage::Thinking { text, ts } => {
                    if !ts.is_empty() {
                        hist.push(Line::from(Span::styled(
                            format!("  [{}]", ts),
                            Style::default().fg(app.theme.timestamp_fg),
                        )));
                    }
                    let mut in_code = false;
                    for text_line in text.lines() {
                        let trimmed = text_line.trim();
                        if trimmed.starts_with("```") {
                            in_code = !in_code;
                        }
                        let style = if in_code {
                            Style::default()
                                .fg(app.theme.thinking_fg)
                                .bg(CODE_BLOCK_BG)
                        } else {
                            Style::default()
                                .fg(app.theme.thinking_fg)
                                .add_modifier(Modifier::ITALIC)
                        };
                        hist.push(Line::from(Span::styled(format!("  {}", text_line), style)));
                    }
                    hist.push(Line::from(""));
                }
                ChatMessage::FileContent { name, content, ts } => {
                    let ts_prefix = if ts.is_empty() {
                        String::new()
                    } else {
                        format!("[{}] ", ts)
                    };
                    hist.push(Line::from(Span::styled(
                        format!("  \u{1F4C4} {}{}", ts_prefix, name),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    )));
                    let mut md_lines = render_markdown(content, &app.theme);
                    hist.append(&mut md_lines);
                    hist.push(Line::from(""));
                }
                ChatMessage::ToolCall {
                    name,
                    arguments,
                    tool_call_id,
                    ts,
                    ..
                } => {
                    tool_call_num += 1;
                    if let Some(id) = tool_call_id {
                        call_numbers.insert(id.clone(), tool_call_num);
                    }
                    let mut call_spans = vec![
                        Span::styled(
                            " \u{2699} ",
                            Style::default()
                                .fg(Color::Yellow)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("#{} TOOL CALL: {}", tool_call_num, name),
                            Style::default()
                                .fg(Color::Yellow)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ];
                    if !ts.is_empty() {
                        call_spans.push(Span::styled(
                            format!("  [{}]", ts),
                            Style::default().fg(app.theme.timestamp_fg),
                        ));
                    }
                    hist.push(Line::from(call_spans));
                    let pretty_args = serde_json::from_str::<serde_json::Value>(arguments)
                        .ok()
                        .and_then(|v| serde_json::to_string_pretty(&v).ok())
                        .unwrap_or_else(|| arguments.to_string());
                    for arg_line in pretty_args.lines() {
                        hist.push(Line::from(Span::styled(
                            format!("    {}", arg_line),
                            Style::default().fg(app.theme.tool_json_fg),
                        )));
                    }
                    hist.push(Line::from(""));
                }
                ChatMessage::ToolResult {
                    name,
                    content,
                    tool_call_id,
                    ts,
                    ..
                } => {
                    // Pair the result with its tool call's #id: match by
                    // tool_call_id when present (results may arrive out
                    // of order in a multi-call round); fall back to the
                    // result's position for id-less calls.
                    let num = match tool_call_id
                        .as_ref()
                        .and_then(|id| call_numbers.get(id.as_str()).copied())
                    {
                        Some(n) => n,
                        None => {
                            result_num += 1;
                            result_num
                        }
                    };
                    let mut result_spans = vec![
                        Span::styled(
                            " \u{2714} ",
                            Style::default()
                                .fg(Color::Green)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("#{} RESULT: {}", num, name),
                            Style::default()
                                .fg(Color::Green)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ];
                    if !ts.is_empty() {
                        result_spans.push(Span::styled(
                            format!("  [{}]", ts),
                            Style::default().fg(app.theme.timestamp_fg),
                        ));
                    }
                    hist.push(Line::from(result_spans));
                    // edit_file results (diffs) render in full — no
                    // byte/line shortening; other tools keep the
                    // compact preview.
                    let full = tool_result_renders_full(name);
                    let preview = if full || content.len() <= 500 {
                        content.to_string()
                    } else {
                        format!(
                            "{}... ({} bytes total)",
                            crate::app::safe_prefix(content, 500),
                            content.len()
                        )
                    };
                    let max_lines = if full {
                        usize::MAX
                    } else {
                        20
                    };
                    // Auto-appended LSP diagnostics ("Diagnostics: "
                    // marker to the end of the result) render magenta.
                    let mut in_lsp_section = false;
                    for result_line in preview.lines().take(max_lines) {
                        if result_line.starts_with("Diagnostics: ") {
                            in_lsp_section = true;
                        }
                        // Per-tool result styling: diff colors only in
                        // edit_file's embedded unified diff; the LSP
                        // diagnostics section is magenta; other tools
                        // render plain dim lines.
                        let style = tool_result_line_style(name, result_line, in_lsp_section, &app.theme);
                        hist.push(Line::from(Span::styled(
                            format!("    {}", result_line),
                            style,
                        )));
                    }
                    if !full && content.lines().count() > 20 {
                        hist.push(Line::from(Span::styled(
                            format!("    ... ({} more lines)", content.lines().count() - 20),
                            Style::default().fg(Color::DarkGray),
                        )));
                    }
                    hist.push(Line::from(""));
                }
            }
        }

        // In edit mode wrap each message as its own block and prepend the
        // [✎] [✖] markers before wrapping. Source-line indices must never
        // be used as wrapped-line indices: every continuation line shifts
        // all following messages. Record the physical first row *after*
        // wrapping the complete block, including the marker's own width.
        let mut edit_marker_widths = (0, 0);
        if app.edit_mode {
            let mut wrapped = Vec::new();
            let mut wrapped_msg_lines = Vec::with_capacity(app.messages.len());
            for (i, &first) in msg_first_lines.iter().enumerate() {
                wrapped_msg_lines.push(wrapped.len());
                let end = msg_first_lines
                    .get(i + 1)
                    .copied()
                    .unwrap_or(hist.len());
                let mut message_lines = hist[first..end].to_vec();
                if let Some(line) = message_lines.first_mut() {
                    let selected = i == app.edit_selection;
                    let (decorated, edit_w, delete_w) =
                        decorate_edit_marker_line(line.clone(), selected, &app.theme);
                    *line = decorated;
                    edit_marker_widths = (edit_w, delete_w);
                }
                wrapped.extend(wrap_and_justify_lines(
                    &message_lines,
                    output_width,
                    app.justify,
                ));
            }
            app.cached_output = wrapped;
            app.cached_msg_lines = wrapped_msg_lines;
            // Suppress the history wrapping pass below: this branch already
            // produced the complete final layout (no request is streaming).
            app.cached_streaming_len = streaming_len;
            app.cached_streaming_thinking_len = streaming_thinking_len;
        } else {
            app.cached_output = hist;
            app.cached_msg_lines = msg_first_lines;
        }
        app.cached_msg_count = app.messages.len();
        app.cached_history_revision = app.history_revision;
        app.cached_edit_marker_widths = edit_marker_widths;
        app.cached_width = area.width;
    }

    if history_changed || streaming_changed {
        let mut lines = app.cached_output.clone();
        if app.is_loading && !app.streaming_thinking.is_empty() {
            let mut in_code = false;
            for think_line in app.streaming_thinking.lines() {
                let trimmed = think_line.trim();
                if trimmed.starts_with("```") {
                    in_code = !in_code;
                }
                let style = if in_code {
                    Style::default()
                        .fg(app.theme.thinking_fg)
                        .bg(CODE_BLOCK_BG)
                } else {
                    Style::default()
                        .fg(app.theme.thinking_fg)
                        .add_modifier(Modifier::ITALIC)
                };
                lines.push(Line::from(Span::styled(format!("  {}", think_line), style)));
            }
            lines.push(Line::from(""));
        }
        if app.is_loading && !app.streaming_text.is_empty() {
            let mut md_lines = render_markdown(&app.streaming_text, &app.theme);
            lines.append(&mut md_lines);
        }
        // No "waiting" placeholder: the status bar's throbber covers it.
        app.cached_streaming_len = streaming_len;
        app.cached_streaming_thinking_len = streaming_thinking_len;
        app.cached_wrapped = wrap_and_justify_lines(&lines, output_width, app.justify);
        app.cached_edit_mode = app.edit_mode;
        app.cached_edit_selection = app.edit_selection;
    }

    let lines = &app.cached_wrapped;

    let total_lines = lines.len() as u16;
    let visible_height = area.height.saturating_sub(2);
    app.output_height = visible_height.max(1);
    app.output_origin = (area.x, area.y);
    let max_scroll = total_lines.saturating_sub(visible_height);
    if app.edit_enter_at_end {
        app.edit_enter_at_end = false;
        app.scroll_offset = max_scroll;
        app.auto_scroll = false;
    } else if app.auto_scroll {
        app.scroll_offset = max_scroll;
    } else {
        let scroll = app.scroll_offset.min(max_scroll);
        app.scroll_offset = scroll;
    }
    let scroll = app.scroll_offset;

    // The hit map is derived from the final rendered viewport: panel
    // origin + border + final scroll. This is the single source of
    // truth for mouse clicks; no independent column arithmetic.
    app.edit_marker_hits.clear();
    if app.edit_mode {
        let (edit_w, delete_w) = app.cached_edit_marker_widths;
        for (msg, &first) in app.cached_msg_lines.iter().enumerate() {
            if first < scroll as usize {
                continue;
            }
            let screen_row = first - scroll as usize;
            if screen_row >= visible_height as usize {
                continue;
            }
            let x = area.x + 1;
            let y = area.y + 1 + screen_row as u16;
            app.edit_marker_hits.push(EditMarkerHit {
                msg,
                marker: EditMarker::Edit,
                x,
                y,
                width: edit_w,
            });
            app.edit_marker_hits.push(EditMarkerHit {
                msg,
                marker: EditMarker::Delete,
                x: x + edit_w + 2,
                y,
                width: delete_w,
            });
        }
    }

    let selected_lines: Vec<Line<'static>>;
    let render_lines: &[Line<'static>] =
        if let (Some(s), Some(e)) = (app.selection_start, app.selection_end) {
            if !app.cached_wrapped.is_empty() {
                let s_raw = s.min(app.cached_wrapped.len() - 1);
                let e_raw = e.min(app.cached_wrapped.len() - 1);
                let (s, e) = if s_raw <= e_raw {
                    (s_raw, e_raw)
                } else {
                    (e_raw, s_raw)
                };
                selected_lines = app
                    .cached_wrapped
                    .iter()
                    .enumerate()
                    .map(|(i, l)| {
                        if i >= s && i <= e {
                            let mut hl = l.clone();
                            for span in &mut hl.spans {
                                span.style = span.style.add_modifier(Modifier::REVERSED);
                            }
                            hl
                        } else {
                            l.clone()
                        }
                    })
                    .collect();
                &selected_lines
            } else {
                lines
            }
        } else {
            lines
        };

    let focus_style = if app.focus == Focus::Output {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    let available = area.width.saturating_sub(2) as usize;
    let model_display = if app.model_name.chars().count() > available {
        let model_budget = available.saturating_sub(3);
        if model_budget > 0 {
            let truncated: String = app.model_name.chars().take(model_budget).collect();
            format!("{}...", truncated)
        } else {
            String::new()
        }
    } else {
        app.model_name.clone()
    };

    let bottom_title = Line::from(Span::styled(
        format!(" {} ", model_display),
        Style::default().fg(Color::DarkGray),
    ));

    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Output ")
        .title_bottom(bottom_title)
        .border_style(focus_style)
        .style(Style::default().bg(app.theme.output_bg));

    let paragraph = Paragraph::new(render_lines)
        .block(block)
        .style(Style::default().bg(app.theme.output_bg))
        .scroll((scroll, 0));

    let content_area = Rect {
        x: area.x,
        y: area.y,
        width: area.width.saturating_sub(1),
        height: area.height,
    };
    f.render_widget(paragraph, content_area);

    let scrollbar_area = Rect {
        x: area.x + area.width - 1,
        y: area.y,
        width: 1,
        height: area
            .height
            .min(f.area().height.saturating_sub(area.y)),
    };

    let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(Some("▲"))
        .end_symbol(Some("▼"))
        .track_symbol(Some("│"))
        .thumb_style(
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .track_style(Style::default().fg(Color::DarkGray));

    let mut scrollbar_state = ScrollbarState::new(max_scroll as usize).position(scroll as usize);
    f.render_stateful_widget(scrollbar, scrollbar_area, &mut scrollbar_state);
}

fn render_input(f: &mut Frame, app: &App, area: Rect) {
    let (title, border_style) = if app.editing_message {
        // The ✎ editor owns the input box: editing a context message,
        // not composing a new prompt.
        (
            format!(" Editing message #{} (Enter:Apply Esc:Cancel) ", app.edit_selection + 1),
            Style::default().fg(MC_GREEN),
        )
    } else {
        match (&app.input_mode, &app.focus) {
            (InputMode::Input, Focus::Input) => {
                (" Input ".to_string(), Style::default().fg(Color::Green))
            }
            (_, Focus::Input) => (
                " Input (i or Enter to type) ".to_string(),
                Style::default().fg(Color::Yellow),
            ),
            _ => (
                " Input (i or Enter to type) ".to_string(),
                Style::default().fg(Color::DarkGray),
            ),
        }
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .border_style(border_style);

    let mut textarea = app.textarea.clone();
    textarea.set_cursor_line_style(Style::default());
    textarea.set_block(block);
    f.render_widget(&textarea, area);
    render_send_button(f, app, area);
}

fn render_terminal_panel(f: &mut Frame, app: &App, area: Rect) {
    let focused = app.focus == Focus::Terminal;
    let border_color = if focused { Color::Green } else { Color::DarkGray };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(Color::Black))
        .title(format!(" {} ", app.terminal_state.command));

    let inner = block.inner(area);
    f.render_widget(block, area);

    // Paint the vt100 screen model cell-by-cell, preserving colors and
    // text attributes — this is what lets full-screen TUIs (including
    // Rustama itself) render correctly inside the panel.
    let core = app.terminal_state.core.lock().unwrap();
    let screen = core.parser.screen();
    let buf = f.buffer_mut();

    for row in 0..inner.height {
        for col in 0..inner.width {
            let x = inner.x + col;
            let y = inner.y + row;
            let dst = &mut buf[(x, y)];
            match screen.cell(row, col) {
                Some(cell) => {
                    dst.set_symbol(if cell.contents().is_empty() {
                        " "
                    } else {
                        cell.contents()
                    });
                    dst.set_style(vt100_style(cell));
                }
                None => {
                    dst.set_symbol(" ");
                    dst.set_style(Style::default().fg(Color::Green).bg(Color::Black));
                }
            }
        }
    }

    // Show the child program's cursor when the panel has keyboard focus.
    if focused {
        let (cur_row, cur_col) = screen.cursor_position();
        if cur_row < inner.height && cur_col < inner.width {
            let x = inner.x + cur_col;
            let y = inner.y + cur_row;
            let dst = &mut buf[(x, y)];
            let style = dst.style().add_modifier(Modifier::REVERSED);
            dst.set_style(style);
        }
    }
}

/// Translates vt100 cell attributes into a ratatui style.
fn vt100_style(cell: &vt100::Cell) -> Style {
    let mut style = Style::default()
        .fg(vt100_color(cell.fgcolor(), Color::Green))
        .bg(vt100_color(cell.bgcolor(), Color::Black));
    if cell.bold() {
        style = style.add_modifier(Modifier::BOLD);
    }
    if cell.italic() {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if cell.underline() {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    if cell.inverse() {
        style = style.add_modifier(Modifier::REVERSED);
    }
    style
}

fn vt100_color(c: vt100::Color, default: Color) -> Color {
    match c {
        vt100::Color::Default => default,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

fn render_send_button(f: &mut Frame, app: &App, area: Rect) {
    let has_text = !app.textarea.lines().join("").trim().is_empty();
    // mc-style button: centered label + a ► arrow. `Button::render`
    // brackets it into "[  send  ►  ]" and `Button::width` matches the
    // drawn width exactly, so the clickable area is the drawn button.
    let send_btn = Button::new(
        "  send  ►  ",
        0,
        0,
        has_text,
        Color::DarkGray,
        Color::Green,
    );
    let display_width = send_btn.width; // == the rendered "[  send  ►  ]" width (15)

    // Flush against the bottom-right corner of the input box — the
    // border line resumes right after the "]" (no wiped gap after the
    // button; buttons have no shadow).
    let btn_x = area.x + area.width.saturating_sub(1 + display_width);
    let btn_y = area.y + area.height.saturating_sub(1);

    // Pressed look: held down AND the pointer is still on the button.
    let pressed = app.pressed_button == Some(app::PressedButton::Send)
        && app.mouse_pos.0 >= btn_x
        && app.mouse_pos.0 < btn_x + display_width
        && app.mouse_pos.1 == btn_y;
    let (btn_text, btn_style) = send_btn.with_pressed(pressed).render();

    let btn_area = Rect {
        x: btn_x,
        y: btn_y,
        width: display_width,
        height: 1,
    };

    f.render_widget(Clear, btn_area);
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(btn_text, btn_style))),
        btn_area,
    );
}

/// Activity throbber shown as the status bar's first field: a rotating
/// spinner while a response streams, the meditating guy when idle.
/// The spinner style is picked at random per request from
/// `app::SPINNERS` (see `App::reroll_spinner`); the frame animates from
/// wall-clock time — the UI loop redraws every ~50ms.
fn throbber(app: &App) -> &'static str {
    if app.is_loading {
        let frames = app::SPINNERS[app.spinner_idx % app::SPINNERS.len()];
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        frames[(now / 100) as usize % frames.len()]
    } else {
        "🧘"
    }
}

fn render_status_bar(f: &mut Frame, app: &App, area: Rect) {
    let activity = app.status_message.trim().to_string();
    let token_info = app.format_token_stats();

    // Throbber always leads the bar, then "mode | messages | tokens".
    let mut spans: Vec<Span> = vec![Span::styled(
        format!(" {} |", throbber(app)),
        Style::default().fg(Color::Yellow),
    )];
    let (mode_label, mode_style) = match app.chat_mode {
        crate::app::ChatMode::Coder => (
            " CODER ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        crate::app::ChatMode::Assistant => (
            " ASSISTANT ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        crate::app::ChatMode::Chat => (
            " CHAT ",
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
    };

    let sep_style = Style::default().fg(Color::Gray);
    spans.push(Span::styled(mode_label, mode_style));

    if !activity.is_empty() {
        spans.push(Span::styled("|", sep_style));
        spans.push(Span::styled(
            format!(" {} ", activity),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if !token_info.is_empty() {
        spans.push(Span::styled("|", sep_style));
        spans.push(Span::styled(
            format!(" {} ", token_info),
            Style::default().fg(Color::Cyan),
        ));
    }

    let line = Line::from(spans);
    let bar = Paragraph::new(line).style(Style::default().bg(Color::DarkGray));
    f.render_widget(bar, area);
}

/// The hint bar: context-sensitive key hints and the focus indicator.
/// Rendered on the second-to-last line, only when `hintbar = on` in the
/// config (see `ui()`).
fn render_hintbar(f: &mut Frame, app: &App, area: Rect) {
    // Terminal focus has its own hintbar: keys go to the shell.
    if app.focus == Focus::Terminal {
        let stop_hint = if app.is_loading { "  F7:Stop" } else { "" };
        let hintbar = Paragraph::new(Line::from(Span::styled(
            format!(
                " [TERMINAL: {}]  keystrokes go to the shell  F8/^G:CloseTerm  Ctrl+T:Hide{}",
                app.terminal_state.command, stop_hint
            ),
            Style::default().fg(Color::Black).bg(Color::Green),
        )))
        .style(Style::default().bg(Color::Green));
        f.render_widget(hintbar, area);
        return;
    }

    let focus_label = match app.focus {
        Focus::Output => " [OUTPUT] ",
        Focus::Input => " [INPUT] ",
        Focus::Terminal => unreachable!(),
    };

    let terminal_hint = if app.terminal_state.is_running() {
        " F8/^G:CloseTerm  F6:Focus  Ctrl+T:Hide"
    } else {
        " F8:Term"
    };

    let resize_hint = if app.terminal_state.is_running() && app.terminal_state.visible {
        " \u{2190}\u{2192} "
    } else {
        ""
    };

    let stop_hint = if app.is_loading { "  F7:Stop" } else { "" };

    // Edit mode has its own hint line — the normal focus/send hints
    // don't apply while selecting or editing context messages.
    if app.edit_mode {
        let text = if app.editing_message {
            " [EDIT MSG]  Enter:Apply  Esc:Cancel  Alt+Enter:Newline".to_string()
        } else {
            " [EDIT]  N/P:Select  Arrows/PgUp/PgDn:Scroll  Enter/\u{270E}:Edit  Del/\u{2716}:Remove  F4/Esc:Done"
                .to_string()
        };
        let hintbar = Paragraph::new(Line::from(Span::styled(
            text,
            Style::default().fg(Color::Black).bg(MC_GREEN),
        )))
        .style(Style::default().bg(MC_GREEN));
        f.render_widget(hintbar, area);
        return;
    }

    let text = match app.input_mode {
        InputMode::Normal => format!(
            " F5:Continue  F6:Workflow  F9:Menu  F10:Quit  Ctrl+S:Save  Mouse:Scroll{}{}{}{}",
            focus_label, terminal_hint, resize_hint, stop_hint
        ),
        InputMode::Input => format!(
            " Enter:Send  Alt+Enter:Newline{}{}",
            terminal_hint, stop_hint
        ),
        //NOTE to AI InputMode::Menu does not need hints, do not readd them
        InputMode::Menu=> format!("")
    };

    let hintbar = Paragraph::new(Line::from(Span::styled(
        text,
        Style::default().fg(Color::White).bg(Color::DarkGray),
    )))
    .style(Style::default().bg(Color::DarkGray));

    f.render_widget(hintbar, area);
}

/// Midnight-Commander style key strip, always the last terminal line.
/// Shows all the F-keys; currently unused ones are empty green fields
/// — with white-on-black numbers and MC's turquoise-green bg labels.
/// The ten fields fill the terminal width exactly and stay as close
/// to equal as the labels allow (see [`keybar_field_widths`]).
/// Build the ten keybar (num, label) pairs from the ten label strings,
/// so the strip can be defined by editing ten plain words instead of a
/// hardcoded array. Arguments are, in order, the labels for keys 1-10.
fn keybar_labels(
    f1: &'static str,
    f2: &'static str,
    f3: &'static str,
    f4: &'static str,
    f5: &'static str,
    f6: &'static str,
    f7: &'static str,
    f8: &'static str,
    f9: &'static str,
    f10: &'static str,
) -> [(&'static str, &'static str); 10] {
    [
        ("1", f1),
        ("2", f2),
        ("3", f3),
        ("4", f4),
        ("5", f5),
        ("6", f6),
        ("7", f7),
        ("8", f8),
        ("9", f9),
        ("10", f10),
    ]
}

/// The ten keybar (num, label) pairs for the app's current state.
/// Shared by `render_keybar` (main.rs) and the keybar mouse hit-test
/// (`App::handle_keybar_click`, app.rs) so the two always agree.
pub(crate) fn keybar_labels_for(app: &App) -> [(&'static str, &'static str); 10] {
    // F8 toggles the embedded terminal: "Term" opens (+focuses) it,
    // "CloseTerm" closes it (also reachable via ^G while focused).
    let f8_label = if app.terminal_state.is_running() {
        "CloseTerm"
    } else {
        "Term"
    };
    let f4_label = if app.edit_mode { "Done" } else { "Edit" };
    if app.focus == Focus::Terminal {
        keybar_labels(
            "Help", " ", " ", f4_label, "Continue", "Workflow", "Stop", f8_label, "PullDn", "Exit",
        )
    } else {
        keybar_labels(
            "Help",
            "Menu",
            " ",
            f4_label,
            "Continue",
            "Workflow",
            "Stop",
            f8_label,
            "PullDn",
            "Exit",
        )
    }
}

fn render_keybar(f: &mut Frame, app: &App, area: Rect) {
    const NUM_STYLE: Style = Style::new().fg(Color::White).bg(Color::Black);
    const LABEL_STYLE: Style = Style::new().fg(Color::Black).bg(MC_GREEN);

    let labels = keybar_labels_for(app);

    let widths = keybar_field_widths(&labels, area.width);

    let mut spans: Vec<Span<'static>> = Vec::new();
    for (i, (num, label)) in labels.iter().enumerate() {
        // Number part: keys 1-9 keep their leading space (" 1"), but
        // "10" sits flush at the field edge ("10") — so every label
        // starts at the same cell within its field.
        let num_part = if *num == "10" {
            "10".to_string()
        } else {
            format!(" {}", num)
        };
        spans.push(Span::styled(num_part, NUM_STYLE));

        // Label padded (or, in absurdly narrow terminals, truncated)
        // to the rest of the field.
        let label_space = widths[i].saturating_sub(2) as usize;
        let label_w = label.chars().count();
        let label_part = if label_w < label_space {
            format!("{}{}", label, " ".repeat(label_space - label_w))
        } else {
            label.chars().take(label_space).collect()
        };
        spans.push(Span::styled(label_part, LABEL_STYLE));
    }

    let keybar = Paragraph::new(Line::from(spans)).style(Style::default().bg(Color::Black));
    f.render_widget(keybar, area);
}

/// Widths of the ten keybar fields, filling `width` columns exactly and
/// keeping the fields as equal as the labels allow:
///
/// 1. Every field starts at its even share (`width / 10`, the first
///    `width % 10` fields get the spare column), but never below its
///    content minimum — 2 cells for the number part (" 1".." 9"/"10")
///    plus the label.
/// 2. Single-cell water-filling then makes the sum exact: surplus
///    columns go to the currently smallest fields, deficits are taken
///    from the largest fields that still fit their content. If the
///    terminal is too narrow for every label (sum of minimums exceeds
///    the width) the fields stay at their minimums and the strip is
///    clipped by the renderer.
pub(crate) fn keybar_field_widths(labels: &[(&str, &str)], width: u16) -> Vec<u16> {
    let n = labels.len();
    let even = width / n as u16;
    let rem = width % n as u16;
    // Content minimum: " N"/"10" (2 cells) + label.
    let need: Vec<u16> = labels
        .iter()
        .map(|(_, label)| 2 + label.chars().count() as u16)
        .collect();
    let mut widths: Vec<u16> = (0..n)
        .map(|i| even + if (i as u16) < rem { 1 } else { 0 })
        .collect();
    for i in 0..n {
        if widths[i] < need[i] {
            widths[i] = need[i];
        }
    }
    loop {
        let total: u16 = widths.iter().sum();
        if total == width {
            break;
        }
        if total < width {
            // Grow the first smallest field.
            let mut min_i = 0;
            for i in 1..n {
                if widths[i] < widths[min_i] {
                    min_i = i;
                }
            }
            widths[min_i] += 1;
        } else {
            // Shrink the first largest field that still fits its label.
            let mut shrink_i: Option<usize> = None;
            for i in 0..n {
                if widths[i] > need[i]
                    && (shrink_i.is_none() || widths[i] > widths[shrink_i.unwrap()])
                {
                    shrink_i = Some(i);
                }
            }
            match shrink_i {
                Some(i) => widths[i] -= 1,
                // Over-constrained (terminal narrower than the labels):
                // keep minimums, let the renderer clip.
                None => break,
            }
        }
    }
    widths
}

fn render_model_dialog(f: &mut Frame, app: &App, area: Rect) {
    // Combined list: local Ollama models plus cloud models (marked ☁).
    let entries = app.model_dialog_entries();
    let model_count = entries.len() as u16;
    let (popup_area, list_area, info_y, btn_y, confirm_x, cancel_x) =
        ui::model_dialog_geometry(model_count, area);

    f.render_widget(Clear, popup_area);
    f.render_widget(dialog_block("Select Model", &app.theme), popup_area);

    if entries.is_empty() {
        let loading = Paragraph::new(Line::from(Span::styled(
            "  Loading models...",
            Style::default()
                .fg(app.theme.dialog_title_fg)
                .add_modifier(Modifier::SLOW_BLINK),
        )));
        f.render_widget(loading, list_area);
        return;
    }

    // The framed, scrollable list of models. The current model is marked
    // with "(current)" and drawn in the title color; cloud models carry
    // a ☁ marker and the cloud color.
    let current = app.model_name.clone();
    let items: Vec<(String, bool, bool)> = entries
        .iter()
        .map(|(name, is_cloud)| {
            let is_current = name == &current;
            (
                crate::app::App::model_dialog_label(name, *is_cloud, is_current),
                is_current,
                *is_cloud,
            )
        })
        .collect();
    let listbox = ui::ListBox::new(
        items,
        app.model_dialog_selection,
        app.model_dialog_scroll,
        app.model_dialog_focus == ModelDialogFocus::List,
        "Models",
    );
    listbox.render(f, list_area, &app.theme);

    // Info line: context window of the selected model (fetched live via
    // /api/show for local models, from the config for cloud ones). Cloud
    // entries also show their per-1M-token pricing when configured.
    let selected = entries.get(app.model_dialog_selection);
    let is_cloud_sel = selected.is_some_and(|(_, cloud)| *cloud);
    let info_text = match (&app.model_info, selected) {
        (Some((name, Some(ctx))), Some((sel, _))) if name == sel => {
            format!("Context: {} tokens", ctx)
        }
        (Some((name, None)), Some((sel, _))) if name == sel => "Context: unknown".to_string(),
        _ => "Context: detecting...".to_string(),
    };
    let info_text = if is_cloud_sel {
        // Pricing, when the model has it in models_cloud.conf.
        let pricing = selected
            .and_then(|(name, _)| app.cloud_models.iter().find(|m| &m.name == name))
            .and_then(|m| m.pricing.short_summary());
        match pricing {
            Some(price) => format!("Cloud · {} · {}", info_text, price),
            None => format!("Cloud · {}", info_text),
        }
    } else {
        info_text
    };
    let info = Paragraph::new(Line::from(Span::styled(
        format!("  {}", info_text),
        Style::default().fg(app.theme.dialog_fg),
    )));
    f.render_widget(
        info,
        Rect {
            x: list_area.x,
            y: info_y,
            width: list_area.width,
            height: 1,
        },
    );

    let confirm_btn = Button::new(
        "Confirm",
        confirm_x,
        btn_y,
        app.model_dialog_focus == ModelDialogFocus::Confirm,
        app.theme.dialog_fg,
        app.theme.dialog_focus_bg,
    )
    .with_pressed_at(
        app.pressed_button == Some(app::PressedButton::ModelDialogConfirm),
        app.mouse_pos.0,
        app.mouse_pos.1,
    );
    let cancel_btn = Button::new(
        "Cancel",
        cancel_x,
        btn_y,
        app.model_dialog_focus == ModelDialogFocus::Cancel,
        app.theme.dialog_fg,
        app.theme.dialog_focus_bg,
    )
    .with_pressed_at(
        app.pressed_button == Some(app::PressedButton::ModelDialogCancel),
        app.mouse_pos.0,
        app.mouse_pos.1,
    );

    let (confirm_text, confirm_style) = confirm_btn.render();
    let (cancel_text, cancel_style) = cancel_btn.render();

    let inner = popup_area.inner(Margin::new(1, 1));
    let pad_to = |x: u16| " ".repeat(x.saturating_sub(inner.x) as usize);
    let gap = " ".repeat(cancel_x.saturating_sub(confirm_x + confirm_btn.width) as usize);
    let buttons = Line::from(vec![
        Span::raw(pad_to(confirm_x)),
        Span::styled(confirm_text, confirm_style),
        Span::raw(gap),
        Span::styled(cancel_text, cancel_style),
    ]);

    let btn_area = Rect {
        x: inner.x,
        y: btn_y,
        width: inner.width,
        height: 1,
    };
    f.render_widget(Paragraph::new(buttons), btn_area);
}

fn render_workflow_dialog(f: &mut Frame, app: &App, area: Rect) {
    use crate::app::{ChatMode, WorkflowDialogFocus};

    let (popup_area, list_area, info_y, btn_y, confirm_x, cancel_x) =
        ui::workflow_dialog_geometry(ChatMode::ALL.len() as u16, area);

    f.render_widget(Clear, popup_area);
    f.render_widget(dialog_block("Workflow", &app.theme), popup_area);

    // The mode list; the active mode is marked "(current)" and drawn in
    // the title color, like the current model in the model dialog.
    let items: Vec<(String, bool, bool)> = ChatMode::ALL
        .iter()
        .map(|m| {
            let is_current = *m == app.chat_mode;
            let label = if is_current {
                format!("{} (current)", m.label())
            } else {
                m.label().to_string()
            };
            (label, is_current, false)
        })
        .collect();
    let listbox = ui::ListBox::new(
        items,
        app.workflow_dialog_selection,
        app.workflow_dialog_scroll,
        app.workflow_dialog_focus == WorkflowDialogFocus::List,
        "Mode",
    );
    listbox.render(f, list_area, &app.theme);

    // Info line: what the selected mode does.
    let selected = ChatMode::ALL[app.workflow_dialog_selection];
    let info = Paragraph::new(Line::from(Span::styled(
        format!("  {}", selected.description()),
        Style::default().fg(app.theme.dialog_fg),
    )));
    f.render_widget(
        info,
        Rect {
            x: list_area.x,
            y: info_y,
            width: list_area.width,
            height: 1,
        },
    );

    let confirm_btn = Button::new(
        "OK",
        confirm_x,
        btn_y,
        app.workflow_dialog_focus == WorkflowDialogFocus::Confirm,
        app.theme.dialog_fg,
        app.theme.dialog_focus_bg,
    )
    .with_pressed_at(
        app.pressed_button == Some(app::PressedButton::WorkflowDialogConfirm),
        app.mouse_pos.0,
        app.mouse_pos.1,
    );
    let cancel_btn = Button::new(
        "Cancel",
        cancel_x,
        btn_y,
        app.workflow_dialog_focus == WorkflowDialogFocus::Cancel,
        app.theme.dialog_fg,
        app.theme.dialog_focus_bg,
    )
    .with_pressed_at(
        app.pressed_button == Some(app::PressedButton::WorkflowDialogCancel),
        app.mouse_pos.0,
        app.mouse_pos.1,
    );

    let (confirm_text, confirm_style) = confirm_btn.render();
    let (cancel_text, cancel_style) = cancel_btn.render();

    let inner = popup_area.inner(Margin::new(1, 1));
    let pad_to = |x: u16| " ".repeat(x.saturating_sub(inner.x) as usize);
    let gap = " ".repeat(cancel_x.saturating_sub(confirm_x + confirm_btn.width) as usize);
    let buttons = Line::from(vec![
        Span::raw(pad_to(confirm_x)),
        Span::styled(confirm_text, confirm_style),
        Span::raw(gap),
        Span::styled(cancel_text, cancel_style),
    ]);

    let btn_area = Rect {
        x: inner.x,
        y: btn_y,
        width: inner.width,
        height: 1,
    };
    f.render_widget(Paragraph::new(buttons), btn_area);
}

fn render_file_dialog(f: &mut Frame, app: &App, area: Rect) {
    let dlg = app.build_file_action_dialog(area);
    dlg.render(f, area, &app.theme);
}

fn render_save_dialog(f: &mut Frame, app: &App, area: Rect) {
    use ui::DialogDropdownState;

    let dlg = match app.save_dialog_mode {
        app::SaveDialogMode::SaveSession => {
            let mut d = FileActionDialog::new("Save Session");
            d.add_text_input(
                "Session file:",
                &app.save_dialog_path,
                app.save_dialog_cursor,
                app.save_dialog_focus == SaveDialogFocus::Path,
            );
            d.add_button("Cancel", app.save_dialog_focus == SaveDialogFocus::Cancel);
            d.add_button("Save", app.save_dialog_focus == SaveDialogFocus::Save);
            // Pressed look: held down AND still under the pointer.
            d.set_button_pressed(
                0,
                app.dialog_button_pressed(&d, area, 0, app::PressedButton::SaveDialogButton(0)),
            );
            d.set_button_pressed(
                1,
                app.dialog_button_pressed(&d, area, 1, app::PressedButton::SaveDialogButton(1)),
            );
            d
        }
        app::SaveDialogMode::ExportChat => {
            let mut d = FileActionDialog::new("Export As");
            d.add_text_input(
                "File path:",
                &app.save_dialog_path,
                app.save_dialog_cursor,
                app.save_dialog_focus == SaveDialogFocus::Path,
            );
            let fmt_state = DialogDropdownState {
                focused: app.save_dialog_focus == SaveDialogFocus::Format,
                expanded: app.show_format_dropdown,
                selected: if app.export_format == app::ExportFormat::Markdown {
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
            d.add_button("Cancel", app.save_dialog_focus == SaveDialogFocus::Cancel);
            d.add_button("Export", app.save_dialog_focus == SaveDialogFocus::Save);
            // Pressed look: held down AND still under the pointer.
            d.set_button_pressed(
                0,
                app.dialog_button_pressed(&d, area, 0, app::PressedButton::SaveDialogButton(0)),
            );
            d.set_button_pressed(
                1,
                app.dialog_button_pressed(&d, area, 1, app::PressedButton::SaveDialogButton(1)),
            );
            d
        }
    };

    dlg.render(f, area, &app.theme);
}

fn render_load_dialog(f: &mut Frame, app: &App, area: Rect) {
    let dialog_w: u16 = 60;
    let dialog_h: u16 = 6;

    let popup_area = Rect {
        x: (area.width.saturating_sub(dialog_w)) / 2,
        y: (area.height.saturating_sub(dialog_h)) / 2,
        width: dialog_w,
        height: dialog_h,
    };

    f.render_widget(Clear, popup_area);
    f.render_widget(dialog_block("Load Session", &app.theme), popup_area);

    let inner = popup_area.inner(Margin::new(1, 1));

    let label = Paragraph::new(Line::from(Span::styled(
        "  Session file path:",
        Style::default().fg(app.theme.dialog_fg),
    )));
    let label_area = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: 1,
    };
    f.render_widget(label, label_area);

    let path_line = Paragraph::new(Line::from(Span::styled(
        format!("  {}", app.load_dialog_path),
        Style::default()
            .fg(app.theme.dialog_fg)
            .bg(app.theme.dialog_focus_bg),
    )));
    let path_area = Rect {
        x: inner.x,
        y: inner.y + 2,
        width: inner.width,
        height: 1,
    };
    f.render_widget(path_line, path_area);

    let cursor_x = path_area.x + 2 + app.load_dialog_cursor as u16;
    f.set_cursor_position(Position::new(cursor_x, path_area.y));

    let btn_y = inner.y + 4;
    let load_btn = Button::new(
        "Load",
        inner.x + 10,
        btn_y,
        true,
        app.theme.dialog_fg,
        app.theme.dialog_focus_bg,
    );
    let cancel_btn = Button::new(
        "Cancel",
        inner.x + 22,
        btn_y,
        true,
        app.theme.dialog_fg,
        app.theme.dialog_focus_bg,
    );

    let (load_text, load_style) = load_btn.render();
    let (cancel_text, cancel_style) = cancel_btn.render();

    let buttons = Line::from(vec![
        Span::raw("          "),
        Span::styled(load_text, load_style),
        Span::raw("     "),
        Span::styled(cancel_text, cancel_style),
        Span::raw("          "),
    ]);

    let btn_area = Rect {
        x: inner.x,
        y: btn_y,
        width: inner.width,
        height: 1,
    };
    f.render_widget(Paragraph::new(buttons), btn_area);
}

fn render_settings_dialog(f: &mut Frame, app: &App, area: Rect) {
    // Shared geometry: the click hit-test (app.rs) uses the same
    // layout, so the buttons are clickable exactly where they draw —
    // on the last row INSIDE the dialog, not on its border.
    let layout = crate::ui::settings_dialog_layout(area);
    let popup_area = layout.popup;
    let inner = popup_area.inner(Margin::new(2, 1));

    f.render_widget(Clear, popup_area);
    f.render_widget(dialog_block("Settings", &app.theme), popup_area);

    let field_labels = [
        ("Proxy URL:", SettingsFocus::Proxy),
        ("Ollama URL:", SettingsFocus::OllamaUrl),
        ("Temperature:", SettingsFocus::Temperature),
        ("Top-P:", SettingsFocus::TopP),
        ("Top-K:", SettingsFocus::TopK),
        ("Freq Penalty:", SettingsFocus::FrequencyPenalty),
        ("Pres Penalty:", SettingsFocus::PresencePenalty),
        ("Max Tokens:", SettingsFocus::MaxTokens),
        ("Effort:", SettingsFocus::ReasoningEffort),
        ("Max Rounds:", SettingsFocus::MaxToolRounds),
        ("Max Retries:", SettingsFocus::MaxRetries),
        ("Num Ctx:", SettingsFocus::NumCtx),
        ("Justify:", SettingsFocus::Justify),
    ];

    for (i, (label, focus)) in field_labels.iter().enumerate() {
        let field_y = inner.y + i as u16 * 2;

        let label_style = if *focus == app.settings_focus {
            Style::default()
                .fg(app.theme.dialog_fg)
                .bg(app.theme.dialog_focus_bg)
        } else {
            Style::default().fg(app.theme.dialog_fg)
        };

        let label_para = Paragraph::new(Line::from(Span::styled(
            format!("  {:<13}", label),
            label_style,
        )));
        let label_area = Rect {
            x: inner.x,
            y: field_y,
            width: 15,
            height: 1,
        };
        f.render_widget(label_para, label_area);

        if matches!(*focus, SettingsFocus::Justify) {
            let checked = match *focus {
                SettingsFocus::Justify => app.settings_justify,
                _ => unreachable!(),
            };
            let toggle_text = if checked { "[X]" } else { "[ ]" };
            let toggle_style = if *focus == app.settings_focus {
                Style::default()
                    .fg(app.theme.dialog_fg)
                    .bg(app.theme.dialog_focus_bg)
            } else {
                Style::default()
                    .fg(app.theme.dialog_input_fg)
                    .bg(app.theme.dialog_focus_bg)
            };
            let toggle_para = Paragraph::new(Line::from(Span::styled(
                format!(" {:<5} ", toggle_text),
                toggle_style,
            )));
            let toggle_area = Rect {
                x: inner.x + 14,
                y: field_y,
                width: 7,
                height: 1,
            };
            f.render_widget(toggle_para, toggle_area);
        } else {
            let value = match *focus {
                SettingsFocus::Proxy => &app.settings_proxy,
                SettingsFocus::OllamaUrl => &app.settings_ollama_url,
                SettingsFocus::Temperature => &app.settings_temperature,
                SettingsFocus::TopP => &app.settings_top_p,
                SettingsFocus::TopK => &app.settings_top_k,
                SettingsFocus::FrequencyPenalty => &app.settings_frequency_penalty,
                SettingsFocus::PresencePenalty => &app.settings_presence_penalty,
                SettingsFocus::MaxTokens => &app.settings_max_tokens,
                SettingsFocus::ReasoningEffort => &app.settings_reasoning_effort,
                SettingsFocus::MaxToolRounds => &app.settings_max_tool_rounds,
                SettingsFocus::MaxRetries => &app.settings_max_retries,
                SettingsFocus::NumCtx => &app.settings_num_ctx,
                _ => "",
            };

            let value_style = if *focus == app.settings_focus {
                Style::default()
                    .fg(app.theme.dialog_fg)
                    .bg(app.theme.dialog_focus_bg)
            } else {
                Style::default()
                    .fg(app.theme.dialog_input_fg)
                    .bg(app.theme.dialog_focus_bg)
            };

            let max_w = inner.width.saturating_sub(16);
            let display_val = if value.len() > max_w as usize {
                format!("{}...", &value[..(max_w as usize - 3)])
            } else {
                value.to_string()
            };

            let value_para = Paragraph::new(Line::from(Span::styled(
                format!(
                    " {:<width$} ",
                    display_val,
                    width = max_w.saturating_sub(1) as usize
                ),
                value_style,
            )));
            let value_area = Rect {
                x: inner.x + 14,
                y: field_y,
                width: max_w + 2,
                height: 1,
            };
            f.render_widget(value_para, value_area);

            if *focus == app.settings_focus {
                let cursor_x = value_area.x + 1 + app.settings_cursor as u16;
                f.set_cursor_position(Position::new(cursor_x, field_y));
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
    let btn_start_x = inner.x + (inner.width.saturating_sub(total_btn_w)) / 2;

    let save_btn = Button::new(
        save_label,
        btn_start_x,
        btn_y,
        app.settings_focus == SettingsFocus::Save,
        app.theme.dialog_fg,
        app.theme.dialog_focus_bg,
    )
    .with_pressed_at(
        app.pressed_button == Some(app::PressedButton::SettingsDialogSave),
        app.mouse_pos.0,
        app.mouse_pos.1,
    );
    let cancel_btn = Button::new(
        cancel_label,
        btn_start_x + save_w + gap,
        btn_y,
        app.settings_focus == SettingsFocus::Cancel,
        app.theme.dialog_fg,
        app.theme.dialog_focus_bg,
    )
    .with_pressed_at(
        app.pressed_button == Some(app::PressedButton::SettingsDialogCancel),
        app.mouse_pos.0,
        app.mouse_pos.1,
    );

    let (save_text, save_style) = save_btn.render();
    let (cancel_text, cancel_style) = cancel_btn.render();

    let buttons = Line::from(vec![
        Span::styled(save_text, save_style),
        Span::raw(" ".repeat(gap as usize)),
        Span::styled(cancel_text, cancel_style),
    ]);

    let btn_area = Rect {
        x: btn_start_x,
        y: btn_y,
        width: total_btn_w,
        height: 1,
    };
    f.render_widget(Paragraph::new(buttons), btn_area);
}

/// Renders the LSP configuration dialog (Edit → LSP ...).
/// Uses ui.rs components: dialog_block for the border/title, Paragraph
/// for labels/values/toggles, and Button for Save/Cancel.
fn render_lsp_dialog(f: &mut Frame, app: &App, area: Rect) {
    // Shared geometry: the click hit-test (app.rs) uses the same
    // layout, so the label and input columns never overlap and the
    // buttons are clickable exactly where they draw — on the last row
    // INSIDE the dialog, not on its border.
    let layout = crate::ui::lsp_dialog_layout(area);
    let popup = layout.popup;
    // Label column: fixed LSP_LABEL_W wide starting at the inner left
    // edge; the input/toggle column fills the rest of the inner width.
    let label_w = crate::ui::LSP_LABEL_W;
    let value_x = layout.inner_x + label_w;
    let value_w = layout.inner_w.saturating_sub(label_w);

    f.render_widget(Clear, popup);
    f.render_widget(dialog_block("LSP Configuration", &app.theme), popup);

    let field_labels = [
        ("Rust-analyzer LSP:", LspDialogFocus::LspEnabled),
        ("Server:", LspDialogFocus::LspServer),
        ("Workspace:", LspDialogFocus::LspWorkspace),
        ("Auto-diagnostics:", LspDialogFocus::LspAutoDiagnostics),
        ("Kotlin LSP:", LspDialogFocus::KotlinLspEnabled),
        ("Kotlin Server:", LspDialogFocus::KotlinLspServer),
        ("Kotlin Workspace:", LspDialogFocus::KotlinLspWorkspace),
    ];

    for (i, (label, focus)) in field_labels.iter().enumerate() {
        let field_y = layout.inner_y + i as u16 * 2;

        let label_style = if *focus == app.lsp_dialog_focus {
            Style::default()
                .fg(app.theme.dialog_fg)
                .bg(app.theme.dialog_focus_bg)
        } else {
            Style::default().fg(app.theme.dialog_fg)
        };

        // Fixed-width label column: the input column starts right after
        // it, so the two never overlap and long labels are not clipped.
        let label_para = Paragraph::new(Line::from(Span::styled(
            format!("  {:<width$}", label, width = (label_w - 2) as usize),
            label_style,
        )));
        let label_area = Rect {
            x: layout.inner_x,
            y: field_y,
            width: label_w,
            height: 1,
        };
        f.render_widget(label_para, label_area);

        if focus.is_toggle() {
            let checked = match *focus {
                LspDialogFocus::LspEnabled => app.lsp_enabled,
                LspDialogFocus::LspAutoDiagnostics => app.settings_lsp_auto_diagnostics,
                LspDialogFocus::KotlinLspEnabled => app.kotlin_lsp_enabled,
                _ => false,
            };
            let toggle_text = if checked { "[X]" } else { "[ ]" };
            let toggle_style = if *focus == app.lsp_dialog_focus {
                Style::default()
                    .fg(app.theme.dialog_fg)
                    .bg(app.theme.dialog_focus_bg)
            } else {
                Style::default()
                    .fg(app.theme.dialog_input_fg)
                    .bg(app.theme.dialog_focus_bg)
            };
            let toggle_para = Paragraph::new(Line::from(Span::styled(
                format!(" {:<5} ", toggle_text),
                toggle_style,
            )));
            let toggle_area = Rect {
                x: value_x,
                y: field_y,
                width: 7,
                height: 1,
            };
            f.render_widget(toggle_para, toggle_area);
        } else {
            let value = match *focus {
                LspDialogFocus::LspServer => &app.settings_lsp_server,
                LspDialogFocus::LspWorkspace => &app.settings_lsp_workspace,
                LspDialogFocus::KotlinLspServer => &app.settings_kotlin_lsp_server,
                LspDialogFocus::KotlinLspWorkspace => &app.settings_kotlin_lsp_workspace,
                _ => "",
            };

            let value_style = if *focus == app.lsp_dialog_focus {
                Style::default()
                    .fg(app.theme.dialog_fg)
                    .bg(app.theme.dialog_focus_bg)
            } else {
                Style::default()
                    .fg(app.theme.dialog_input_fg)
                    .bg(app.theme.dialog_focus_bg)
            };

            // Input box: starts at the value column, spans the rest of
            // the inner width. Truncation is char-based (never splits a
            // multi-byte character) and leaves room for "...".
            let max_chars = value_w.saturating_sub(2) as usize;
            let display_val = if value.chars().count() > max_chars {
                let keep = max_chars.saturating_sub(3);
                format!("{}...", value.chars().take(keep).collect::<String>())
            } else {
                value.to_string()
            };

            let value_para = Paragraph::new(Line::from(Span::styled(
                format!(" {:<width$} ", display_val, width = max_chars),
                value_style,
            )));
            let value_area = Rect {
                x: value_x,
                y: field_y,
                width: value_w,
                height: 1,
            };
            f.render_widget(value_para, value_area);

            if *focus == app.lsp_dialog_focus {
                // Keep the cursor inside the input box even when the
                // field text is longer than the visible width.
                let cursor_x = (value_area.x + 1 + app.lsp_dialog_cursor as u16)
                    .min(value_area.x + value_w.saturating_sub(1));
                f.set_cursor_position(Position::new(cursor_x, field_y));
            }
        }
    }

    // Save/Cancel on the last row inside the dialog (never on the
    // border) — positions come from the shared layout.
    let btn_y = layout.btn_y;
    let btn_start_x = layout.save_x;
    let save_w = layout.save_w;
    let cancel_w = layout.cancel_w;
    let gap: u16 = layout.cancel_x - layout.save_x - save_w;
    let total_btn_w = save_w + gap + cancel_w;

    let save_btn = Button::new(
        "Save",
        btn_start_x,
        btn_y,
        app.lsp_dialog_focus == LspDialogFocus::Save,
        app.theme.dialog_fg,
        app.theme.dialog_focus_bg,
    )
    .with_pressed_at(
        app.pressed_button == Some(app::PressedButton::LspDialogConfirm),
        app.mouse_pos.0,
        app.mouse_pos.1,
    );
    let cancel_btn = Button::new(
        "Cancel",
        layout.cancel_x,
        btn_y,
        app.lsp_dialog_focus == LspDialogFocus::Cancel,
        app.theme.dialog_fg,
        app.theme.dialog_focus_bg,
    )
    .with_pressed_at(
        app.pressed_button == Some(app::PressedButton::LspDialogCancel),
        app.mouse_pos.0,
        app.mouse_pos.1,
    );

    let (save_text, save_style) = save_btn.render();
    let (cancel_text, cancel_style) = cancel_btn.render();

    let buttons = Line::from(vec![
        Span::styled(save_text, save_style),
        Span::raw(" ".repeat(gap as usize)),
        Span::styled(cancel_text, cancel_style),
    ]);

    let btn_area = Rect {
        x: btn_start_x,
        y: btn_y,
        width: total_btn_w,
        height: 1,
    };
    f.render_widget(Paragraph::new(buttons), btn_area);
}

fn span_display_width(span: &Span) -> usize {
    span.content.chars().count()
}

fn wrap_and_justify_lines(
    lines: &[Line<'static>],
    width: usize,
    justify: bool,
) -> Vec<Line<'static>> {
    let mut result = Vec::new();
    let mut para: Vec<Line<'static>> = Vec::new();

    for line in lines {
        let w: usize = line.spans.iter().map(|s| span_display_width(s)).sum();
        // Code lines carry the shared code-block background (set by
        // markdown.rs and the thinking blocks) — leave them as-is.
        let is_code = line
            .spans
            .iter()
            .any(|s| s.style.bg == Some(CODE_BLOCK_BG));
        let is_table = line.spans.iter().any(|s| {
            s.content.contains('│')
                || s.content.contains('┌')
                || s.content.contains('└')
                || s.content.contains('├')
                || s.content.contains('┬')
                || s.content.contains('┴')
                || s.content.contains('┼')
        });
        if w == 0 || is_code || is_table {
            if !para.is_empty() {
                if justify {
                    justify_paragraph_into(&mut result, &para, width);
                } else {
                    result.append(&mut para);
                }
                para.clear();
            }
            result.push(line.clone());
        } else if w <= width {
            para.push(line.clone());
        } else {
            para.extend(wrap_single_line(line.clone(), width));
        }
    }
    if !para.is_empty() {
        if justify {
            justify_paragraph_into(&mut result, &para, width);
        } else {
            result.extend(para);
        }
    }
    result
}

fn justify_paragraph_into(out: &mut Vec<Line<'static>>, lines: &[Line<'static>], width: usize) {
    let last = lines.len() - 1;
    for (i, line) in lines.iter().enumerate() {
        let w: usize = line.spans.iter().map(|s| span_display_width(s)).sum();
        let is_indented = line
            .spans
            .first()
            .map(|s| s.content.starts_with(' '))
            .unwrap_or(false);
        if i < last && w < width && !is_indented {
            out.push(Line::from(distribute_spaces(&line.spans, w, width)));
        } else {
            out.push(line.clone());
        }
    }
}

fn distribute_spaces(
    spans: &[Span<'static>],
    current_w: usize,
    target_w: usize,
) -> Vec<Span<'static>> {
    let extra = target_w - current_w;

    let normalized: Vec<Span<'static>> = if spans.len() == 1 && extra > 0 {
        let text = spans[0].content.as_ref();
        let style = spans[0].style;
        let mut parts: Vec<Span<'static>> = Vec::new();
        let mut current = String::new();
        for ch in text.chars() {
            if ch == ' ' {
                if !current.is_empty() {
                    parts.push(Span::styled(std::mem::take(&mut current), style));
                }
                parts.push(Span::styled(" ", style));
            } else {
                current.push(ch);
            }
        }
        if !current.is_empty() {
            parts.push(Span::styled(current, style));
        }
        parts
    } else {
        spans.to_vec()
    };

    let gaps: Vec<usize> = normalized
        .iter()
        .enumerate()
        .filter(|(_, s)| s.content.chars().all(|c| c == ' '))
        .map(|(i, _)| i)
        .collect();

    if gaps.is_empty() {
        return normalized;
    }

    let per_gap = extra / gaps.len();
    let remainder = extra % gaps.len();
    let mut result = Vec::with_capacity(normalized.len());
    let mut gap_idx = 0;

    for (i, span) in normalized.iter().enumerate() {
        if gaps.contains(&i) {
            let add = if gap_idx < remainder { 1 } else { 0 };
            let total = 1 + per_gap + add;
            result.push(Span::styled(" ".repeat(total), span.style));
            gap_idx += 1;
        } else {
            result.push(span.clone());
        }
    }
    result
}

fn wrap_single_line(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    let mut tokens: Vec<(String, Style)> = Vec::new();
    for span in &line.spans {
        let text = span.content.to_string();
        let style = span.style;
        for (i, part) in text.split(' ').enumerate() {
            if i > 0 {
                tokens.push((" ".to_string(), style));
            }
            if !part.is_empty() {
                tokens.push((part.to_string(), style));
            }
        }
    }

    let mut lines = Vec::new();
    let mut cur: Vec<Span<'static>> = Vec::new();
    let mut cur_w = 0;

    for (text, style) in tokens {
        let tw = text.chars().count();
        if cur_w + tw > width && cur_w > 0 {
            lines.push(Line::from(std::mem::take(&mut cur)));
            cur_w = 0;
        }
        cur.push(Span::styled(text, style));
        cur_w += tw;
    }
    if !cur.is_empty() {
        lines.push(Line::from(cur));
    }
    lines
}

#[cfg(test)]
mod throbber_tests {
    use super::throbber;
    use crate::app::App;
    use crate::config::Config;

    fn test_app() -> App {
        App::new(Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..Config::default()
        })
    }

    #[test]
    fn idle_shows_meditating_guy() {
        let app = test_app();
        assert!(!app.is_loading);
        assert_eq!(throbber(&app), "🧘");
    }

    #[test]
    fn streaming_shows_spinner_frame() {
        let mut app = test_app();
        app.is_loading = true;
        // Any frame from any of the spinner sets is valid — the style is
        // chosen at random per request.
        for idx in 0..crate::app::SPINNERS.len() {
            app.spinner_idx = idx;
            let frame = throbber(&app);
            assert!(
                crate::app::SPINNERS[idx].contains(&frame),
                "frame {:?} must come from SPINNERS[{}]",
                frame,
                idx
            );
        }
    }

    #[test]
    fn reroll_picks_valid_spinner() {
        let mut app = test_app();
        for _ in 0..20 {
            app.reroll_spinner();
            assert!(app.spinner_idx < crate::app::SPINNERS.len());
        }
    }

    #[test]
    fn spinner_animates_over_time() {
        // Two reads 150ms apart should (almost always) yield different
        // frames — the frame changes every 100ms.
        let mut app = test_app();
        app.is_loading = true;
        let a = throbber(&app);
        std::thread::sleep(std::time::Duration::from_millis(150));
        let b = throbber(&app);
        // Same frame is possible if we landed exactly on a boundary;
        // retry once rather than flake.
        if a == b {
            std::thread::sleep(std::time::Duration::from_millis(120));
            assert_ne!(a, throbber(&app), "spinner must rotate");
        }
    }
}

#[cfg(test)]
mod tool_result_tests {
    use super::{tool_result_line_style, Theme};
    use ratatui::style::Color;

    #[test]
    fn edit_file_diff_lines_colored() {
        assert_eq!(
            tool_result_line_style("edit_file", "+ added line", false, &Theme::default()).fg,
            Some(Color::Green)
        );
        assert_eq!(
            tool_result_line_style("edit_file", "- removed line", false, &Theme::default()).fg,
            Some(Color::Red)
        );
        assert_eq!(
            tool_result_line_style("edit_file", "@@ -1,3 +1,4 @@", false, &Theme::default()).fg,
            Some(Color::Cyan)
        );
        // Context lines stay dim.
        assert_eq!(
            tool_result_line_style("edit_file", "  context line", false, &Theme::default()).fg,
            Some(Color::White)
        );
        // --- old-file header → red, +++ new-file header → green
        assert_eq!(
            tool_result_line_style("edit_file", "--- a/src/app.rs", false, &Theme::default()).fg,
            Some(Color::Red)
        );
        assert_eq!(
            tool_result_line_style("edit_file", "+++ b/src/app.rs", false, &Theme::default()).fg,
            Some(Color::Green)
        );
        // The "Successfully edited" banner and auto-appended
        // diagnostics lines render dim like context.
        assert_eq!(
            tool_result_line_style("edit_file", "Successfully edited src/x.rs", false, &Theme::default()).fg,
            Some(Color::White)
        );
        assert_eq!(
            tool_result_line_style("edit_file", "src/x.rs:3:9: [error] boom", false, &Theme::default()).fg,
            Some(Color::White)
        );
    }

    #[test]
    fn lsp_diagnostics_section_renders_magenta() {
        // From the "Diagnostics: " marker on, every line is magenta —
        // in any tool's result (edit_file AND write_file both get the
        // section auto-appended).
        assert_eq!(
            tool_result_line_style("edit_file", "Diagnostics: LSP diagnostics for /tmp/x.rs:", true, &Theme::default())
                .fg,
            Some(Color::Magenta)
        );
        assert_eq!(
            tool_result_line_style("edit_file", "/tmp/x.rs:2:5: [error] boom", true, &Theme::default()).fg,
            Some(Color::Magenta)
        );
        assert_eq!(
            tool_result_line_style("write_file", "LSP: no diagnostics for /tmp/x.rs \u{2713}", true, &Theme::default())
                .fg,
            Some(Color::Magenta)
        );
        assert_eq!(
            tool_result_line_style("write_file", "LSP workspace (/ws): 2 errors, 1 warnings", true, &Theme::default())
                .fg,
            Some(Color::Magenta)
        );
        // Before the marker the same lines keep their normal styling
        // (dim outside a diff, diff colors inside one).
        assert_eq!(
            tool_result_line_style("edit_file", "/tmp/x.rs:2:5: [error] boom", false, &Theme::default()).fg,
            Some(Color::White)
        );
        assert_eq!(
            tool_result_line_style("edit_file", "+ new line", false, &Theme::default()).fg,
            Some(Color::Green)
        );
    }

    #[test]
    fn other_tools_stay_plain() {
        // Content that merely looks diff-ish in other tools' results
        // must NOT get diff colors.
        for tool in [
            "read_file",
            "bash",
            "lsp_diagnostics",
            "search_content",
            "web_search",
            "write_file",
            "unknown_tool",
        ] {
            assert_eq!(
                tool_result_line_style(tool, "+ Add trait impl", false, &Theme::default()).fg,
                Some(Color::White),
                "{}: + line mis-colored",
                tool
            );
            assert_eq!(
                tool_result_line_style(tool, "- operand", false, &Theme::default()).fg,
                Some(Color::White),
                "{}: - line mis-colored",
                tool
            );
            assert_eq!(
                tool_result_line_style(tool, "@decorator", false, &Theme::default()).fg,
                Some(Color::White),
                "{}: @ line mis-colored",
                tool
            );
        }
    }
}

#[cfg(test)]
mod tool_result_full_tests {
    use super::{render_output, tool_result_renders_full};
    use crate::app::{App, ChatMessage};
    use crate::config::Config;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;

    fn test_app() -> App {
        App::new(Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..Config::default()
        })
    }

    /// Renders `messages` into a TestBackend and returns the joined view.
    fn render_view(messages: Vec<ChatMessage>) -> String {
        let mut app = test_app();
        app.messages = messages;
        let backend = TestBackend::new(120, 60);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                render_output(f, &mut app, area);
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A 30-line diff-ish content (short lines, under the 500-byte
    /// preview cap, over the 20-line cap).
    fn long_diff() -> String {
        (0..30)
            .map(|i| format!("+ added line {i}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn lsp_section_colored_magenta_in_render() {
        // An edit_file result: diff first, then the auto-appended LSP
        // diagnostics section. The diff keeps its colors; everything
        // from "Diagnostics: " on renders magenta.
        let content = "Successfully edited /tmp/x.rs\n@@ -1,2 +1,2 @@\n-old line\n+new line\n\nDiagnostics: LSP diagnostics for /tmp/x.rs:\n/tmp/x.rs:2:5: [error] boom\n";
        let mut app = test_app();
        app.messages = vec![ChatMessage::tool_result(
            "edit_file".to_string(),
            content.to_string(),
            None,
        )];
        let backend = TestBackend::new(120, 60);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                render_output(f, &mut app, area);
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let lines: Vec<String> = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect();
        let find_row = |needle: &str| -> u16 {
            lines
                .iter()
                .position(|l| l.contains(needle))
                .expect(needle) as u16
        };

        // Diff lines keep their colors (text starts at col 4: "    " prefix).
        assert_eq!(buf[(4, find_row("+new line"))].fg, Color::Green);
        assert_eq!(buf[(4, find_row("-old line"))].fg, Color::Red);
        // The LSP section — marker and diagnostic lines — is magenta.
        assert_eq!(
            buf[(4, find_row("Diagnostics: LSP diagnostics"))].fg,
            Color::Magenta
        );
        assert_eq!(buf[(4, find_row("[error] boom"))].fg, Color::Magenta);
    }

    #[test]
    fn edit_file_renders_in_full() {
        assert!(tool_result_renders_full("edit_file"));
        let view = render_view(vec![ChatMessage::tool_result(
            "edit_file".to_string(),
            long_diff(),
            None,
        )]);
        // Every diff line is visible — including the last one…
        assert!(view.contains("+ added line 29"), "diff truncated:\n{}", view);
        // …and there is no "more lines" shortening note.
        assert!(!view.contains("more lines"), "unexpected truncation note:\n{}", view);
    }

    #[test]
    fn other_tools_keep_the_compact_preview() {
        assert!(!tool_result_renders_full("read_file"));
        let view = render_view(vec![ChatMessage::tool_result(
            "read_file".to_string(),
            long_diff(),
            None,
        )]);
        // First 20 lines visible, the tail cut with the note.
        assert!(view.contains("+ added line 19"), "first lines missing:\n{}", view);
        assert!(!view.contains("+ added line 29"), "result not truncated:\n{}", view);
        assert!(view.contains("more lines"), "truncation note missing:\n{}", view);
    }
}

#[cfg(test)]
mod tool_call_id_tests {
    use super::render_output;
    use crate::app::{App, ChatMessage};
    use crate::config::Config;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn test_app() -> App {
        App::new(Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..Config::default()
        })
    }

    fn render_view(messages: Vec<ChatMessage>) -> String {
        let mut app = test_app();
        app.messages = messages;
        let backend = TestBackend::new(120, 60);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                render_output(f, &mut app, area);
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn tool_call(id: Option<&str>, name: &str) -> ChatMessage {
        ChatMessage::tool_call(
            name.to_string(),
            "{}".to_string(),
            id.map(|s| s.to_string()),
        )
    }

    fn tool_result(id: Option<&str>, name: &str) -> ChatMessage {
        ChatMessage::tool_result(
            name.to_string(),
            "ok".to_string(),
            id.map(|s| s.to_string()),
        )
    }

    #[test]
    fn result_shows_paired_call_number() {
        let view = render_view(vec![
            tool_call(Some("call_a"), "bash"),
            tool_result(Some("call_a"), "bash"),
            tool_call(Some("call_b"), "read_file"),
            tool_result(Some("call_b"), "read_file"),
        ]);
        assert!(view.contains("#1 TOOL CALL: bash"), "got:\n{}", view);
        assert!(view.contains("#1 RESULT: bash"), "got:\n{}", view);
        assert!(view.contains("#2 TOOL CALL: read_file"), "got:\n{}", view);
        assert!(view.contains("#2 RESULT: read_file"), "got:\n{}", view);
        // The old un-numbered header is gone.
        assert!(!view.contains("RESULT: bash\n"), "got:\n{}", view);
    }

    #[test]
    fn out_of_order_results_pair_by_id() {
        // Two calls, then results pushed in reverse order — the #id must
        // follow the call, not the result's position.
        let view = render_view(vec![
            tool_call(Some("a"), "bash"),
            tool_call(Some("b"), "read_file"),
            tool_result(Some("b"), "read_file"),
            tool_result(Some("a"), "bash"),
        ]);
        assert!(view.contains("#1 TOOL CALL: bash"), "got:\n{}", view);
        assert!(view.contains("#2 RESULT: read_file"), "got:\n{}", view);
        assert!(view.contains("#1 RESULT: bash"), "got:\n{}", view);
    }

    #[test]
    fn id_less_results_fall_back_to_position() {
        let view = render_view(vec![
            tool_call(None, "bash"),
            tool_result(None, "bash"),
            tool_call(None, "read_file"),
            tool_result(None, "read_file"),
        ]);
        assert!(view.contains("#1 TOOL CALL: bash"), "got:\n{}", view);
        assert!(view.contains("#1 RESULT: bash"), "got:\n{}", view);
        assert!(view.contains("#2 TOOL CALL: read_file"), "got:\n{}", view);
        assert!(view.contains("#2 RESULT: read_file"), "got:\n{}", view);
    }
}

#[cfg(test)]
mod send_button_tests {
    use super::render_send_button;
    use crate::app::App;
    use crate::config::Config;
    use crate::ui::Button;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::widgets::Paragraph;

    fn test_app() -> App {
        App::new(Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..Config::default()
        })
    }

    #[test]
    fn button_width_counts_chars_not_bytes() {
        // ASCII labels: unchanged (display + 2-col gap convention).
        assert_eq!(Button::new("OK", 0, 0, true, crate::ui::MC_GREEN, crate::ui::MC_GREEN).width, 6);
        // Multi-byte symbols: "►" is 3 UTF-8 bytes but ONE column.
        let arrow = Button::new("►", 0, 0, true, crate::ui::MC_GREEN, crate::ui::MC_GREEN);
        assert_eq!(arrow.width, 5); // 1 char + 4, not 3 bytes + 4
        assert_eq!(arrow.render().0.chars().count(), 5); // "[ ► ]"
    }

    #[test]
    fn send_button_is_15_chars_with_arrow() {
        let app = test_app();
        let backend = TestBackend::new(40, 3);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                // Simulate the input box border row: fill with ─ first,
                // then draw the button over it.
                f.render_widget(Paragraph::new("─".repeat(40)), f.area());
                render_send_button(f, &app, f.area());
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let bottom: String = (0..buf.area.width)
            .map(|x| buf[(x, 2)].symbol())
            .collect();
        // Exactly 15 chars, centered "send" + ► ("[ " + name + " ]").
        let btn = "[   send  ►   ]";
        assert_eq!(btn.chars().count(), 15);
        assert!(bottom.contains(btn), "got: {}", bottom);
        // Flush against the corner: the line resumes immediately after
        // the "]" — no double-space gap (button has no shadow).
        let after = bottom
            .strip_suffix('┘')
            .and_then(|l| l.strip_suffix(btn))
            .unwrap_or("");
        assert!(
            after.chars().all(|c| c == '─'),
            "line must resume right after the button, got: {}",
            bottom
        );
    }
}

#[cfg(test)]
mod keybar_tests {
    use super::{keybar_field_widths, keybar_labels_for, render_keybar};
    use crate::app::App;
    use crate::config::Config;
    use crate::ui::MC_GREEN;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;

    fn test_app() -> App {
        App::new(Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..Config::default()
        })
    }

    /// Keybar labels as render_keybar builds them (F7 always "Stop",
    /// F8 = "Term"/"CloseTerm").
    fn labels(f8: &'static str) -> Vec<(&'static str, &'static str)> {
        vec![
            ("1", "Help"), ("2", " "), ("3", " "), ("4", " "), ("5", " "),
            ("6", "t"), ("7", "Stop"), ("8", f8), ("9", "PullDn"), ("10", "Exit"),
        ]
    }

    #[test]
    fn f5_is_continue_and_workflow_is_f6() {
        let app = test_app();
        let labels = keybar_labels_for(&app);
        assert_eq!(labels[4], ("5", "Continue"));
        assert_eq!(labels[5], ("6", "Workflow"));
    }

    #[test]
    fn fields_fill_width_exactly() {
        for width in [20u16, 30, 40, 49, 60, 80, 81, 100, 120, 132, 160, 200, 500] {
            for f8 in ["Term", "CloseTerm"] {
                let need: Vec<u16> = labels(f8)
                    .iter()
                    .map(|(_, l)| 2 + l.chars().count() as u16)
                    .collect();
                let min_total: u16 = need.iter().sum();
                let widths = keybar_field_widths(&labels(f8), width);
                let total: u16 = widths.iter().sum();
                if width >= min_total {
                    // Feasible: the fields fill the width exactly.
                    assert_eq!(total, width, "w={} f8={}: {:?}", width, f8, widths);
                } else {
                    // Over-constrained: fields stay at their content
                    // minimums (the strip clips).
                    assert_eq!(
                        widths, need,
                        "w={} f8={}: expected minimums",
                        width,
                        f8
                    );
                }
            }
        }
    }

    #[test]
    fn fields_as_close_to_equal_as_labels_allow() {
        // Wide terminal, short labels: perfectly equal (plus at most the
        // one spare column from width % 10).
        let widths = keybar_field_widths(&labels("Term"), 80);
        assert_eq!(widths, vec![8; 10]);

        // width % 10 spare columns go to the first fields.
        let widths = keybar_field_widths(&labels("Term"), 85);
        assert_eq!(widths, vec![9, 9, 9, 9, 9, 8, 8, 8, 8, 8]);

        // A long label takes what it needs; the difference is taken
        // back evenly — all other fields stay within one cell of each
        // other and the total is exact.
        let widths = keybar_field_widths(&labels("CloseTerm"), 80);
        assert_eq!(widths[7], 11, "CloseTerm needs 2+9");
        let others = widths.iter().enumerate().filter(|(i, _)| *i != 7).map(|(_, w)| *w).collect::<Vec<_>>();
        assert!(
            others.iter().max().unwrap() - others.iter().min().unwrap() <= 1,
            "fields must stay nearly equal: {:?}",
            widths
        );
        assert_eq!(widths.iter().sum::<u16>(), 80);
    }

    #[test]
    fn narrow_terminal_keeps_label_minimums() {
        // Width narrower than the sum of minimums: fields stay at their
        // content minimums (renderer clips) — no field goes below it.
        let widths = keybar_field_widths(&labels("CloseTerm"), 20);
        let need: Vec<u16> = labels("CloseTerm")
            .iter()
            .map(|(_, l)| 2 + l.chars().count() as u16)
            .collect();
        for (w, n) in widths.iter().zip(need.iter()) {
            assert!(w >= n, "field {} below minimum {}", w, n);
        }
    }

    #[test]
    fn keybar_click_opens_the_clicked_keys_action() {
        let mut app = test_app();
        // 80 cols, 10 equal fields: F9 covers x=64..71. Click + release
        // on the same field runs the action (press/release semantics).
        app.handle_keybar_click(67, 80, crate::app::ClickPhase::Press);
        assert!(
            !app.main_menu.is_open(),
            "press alone must not open the menu"
        );
        app.handle_keybar_click(67, 80, crate::app::ClickPhase::Release);
        assert!(app.main_menu.is_open(), "clicking the F9 field opens the menu");

        // Clicks in field 1..=5 have no action attached (yet).
        let mut app = test_app();
        app.handle_keybar_click(5, 80, crate::app::ClickPhase::Press);
        app.handle_keybar_click(5, 80, crate::app::ClickPhase::Release);
        assert!(!app.main_menu.is_open());
    }

    #[test]
    fn keybar_renders_flush_10_and_fills_row() {
        let app = test_app();
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                render_keybar(
                    f,
                    &app,
                    ratatui::layout::Rect::new(0, 23, area.width, 1),
                );
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let row: String = (0..80).map(|x| buf[(x, 23)].symbol()).collect();

        // Keys 1-9 keep " N"; "10" has NO leading space and its label
        // starts at the same cell offset as the others.
        assert!(row.contains(" 1Help"), "got: {}", row);
        assert!(row.contains("10Exit"), "got: {}", row);
        assert!(!row.contains(" 10Exit"), "10 must not have a leading space: {}", row);
        // F7 "Stop" is shown even while idle (no request in flight).
        assert!(row.contains(" 7Stop"), "got: {}", row);

        // The whole row is keybar-colored (black numbers / green
        // labels) — the strip fills the terminal width with no gap.
        for x in 0..80 {
            let bg = buf[(x, 23)].bg;
            assert!(
                bg == Color::Black || bg == MC_GREEN,
                "unfilled keybar cell at x={} (bg={:?}): {}",
                x,
                bg,
                row
            );
        }
    }
}

#[cfg(test)]
mod settings_dialog_tests {
    use super::render_settings_dialog;
    use crate::app::App;
    use crate::config::Config;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    fn test_app() -> App {
        App::new(Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..Config::default()
        })
    }

    #[test]
    fn save_cancel_buttons_render_inside_dialog() {
        let app = test_app();
        let layout = crate::ui::settings_dialog_layout(Rect::new(0, 0, 100, 40));
        let backend = TestBackend::new(100, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                render_settings_dialog(f, &app, area);
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let line = |y: u16| -> String {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        };

        let border_row = line(layout.popup.y + layout.popup.height - 1);
        let btn_row = line(layout.btn_y);

        // Bottom border is intact: corners present, no buttons on it.
        // (The row is rendered on the default background, so the
        // border line starts at popup.x — trim before comparing.)
        let border_trimmed = border_row.trim();
        assert!(
            border_trimmed.starts_with('└') && border_trimmed.ends_with('┘'),
            "got: {}",
            border_row
        );
        assert!(
            !border_row.contains("[ Save ]") && !border_row.contains("[ Cancel ]"),
            "buttons must not sit on the border: {}",
            border_row
        );

        // Buttons draw on the last row INSIDE the dialog.
        assert!(btn_row.contains("[ Save ]"), "got: {}", btn_row);
        assert!(btn_row.contains("[ Cancel ]"), "got: {}", btn_row);
    }
}

#[cfg(test)]
mod lsp_dialog_tests {
    use super::render_lsp_dialog;
    use crate::app::App;
    use crate::config::Config;
    use crate::ui::{LSP_LABEL_W, lsp_dialog_layout};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    fn test_app() -> App {
        App::new(Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..Config::default()
        })
    }

    #[test]
    fn lsp_dialog_render_layout() {
        let app = test_app();
        let layout = lsp_dialog_layout(Rect::new(0, 0, 100, 40));
        let backend = TestBackend::new(100, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                render_lsp_dialog(f, &app, area);
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        // Index rows by chars, not bytes — the border glyphs are
        // multi-byte UTF-8 and byte slicing panics on them.
        let row = |y: u16| -> Vec<char> {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().chars().next().unwrap_or(' '))
                .collect()
        };
        let line = |y: u16| -> String { row(y).into_iter().collect() };

        // Buttons draw on the last row INSIDE the dialog; the bottom
        // border stays intact with no buttons on it.
        let border_row = line(layout.popup.y + layout.popup.height - 1);
        let border_trimmed = border_row.trim();
        assert!(
            border_trimmed.starts_with('└') && border_trimmed.ends_with('┘'),
            "got: {}",
            border_row
        );
        assert!(
            !border_row.contains("[ Save ]") && !border_row.contains("[ Cancel ]"),
            "buttons must not sit on the border: {}",
            border_row
        );
        let btn_row = line(layout.btn_y);
        assert!(btn_row.contains("[ Save ]"), "got: {}", btn_row);
        assert!(btn_row.contains("[ Cancel ]"), "got: {}", btn_row);

        // The longest label renders in full (not clipped) and the input
        // column starts exactly at value_x — the two never overlap.
        let auto_y = layout.inner_y + 3 * 2; // "Auto-diagnostics:" row
        let auto_row = line(auto_y);
        let auto_chars = row(auto_y);
        let value_x = (layout.inner_x + LSP_LABEL_W) as usize;
        assert!(
            auto_row.contains("Auto-diagnostics:"),
            "label clipped: {}",
            auto_row
        );
        let label_part: String = auto_chars[layout.inner_x as usize..value_x]
            .iter()
            .collect();
        assert_eq!(label_part.chars().count(), LSP_LABEL_W as usize);
        assert!(label_part.contains("Auto-diagnostics:"));
        // The toggle box starts at the value column, not over the label.
        let toggle: String = auto_chars[value_x..value_x + 4].iter().collect();
        assert!(
            toggle.starts_with(" [X]") || toggle.starts_with(" [ ]"),
            "toggle must start at the value column: {} (row: {})",
            toggle,
            auto_row
        );

        // A text field row: label in its own column, input box at value_x.
        let server_y = layout.inner_y + 1 * 2; // "Server:" row
        let server_row = line(server_y);
        let server_chars = row(server_y);
        let server_label: String = server_chars[layout.inner_x as usize..value_x]
            .iter()
            .collect();
        assert!(server_label.contains("Server:"));
        assert_eq!(server_chars[value_x], ' ');
    }
}

#[cfg(test)]
mod about_dialog_tests {
    use crate::app::App;
    use crate::config::Config;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use crate::ui::MessageBox;

    fn test_app() -> App {
        App::new(Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-test-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..Config::default()
        })
    }

    #[test]
    fn about_message_contains_github_url() {
        let app = test_app();
        assert!(
            app.about_message.contains("https://github.com/walley/Rustama"),
            "got: {}",
            app.about_message
        );
    }

    #[test]
    fn about_button_hit_test_matches_render() {
        // The About box renders WITH the logo header; the click handler
        // must hit-test the same layout. (Regression: hit_test used to
        // build the box without the header, so the OK button's clickable
        // row sat several rows above the drawn one.)
        let app = test_app();
        let backend = TestBackend::new(100, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                app.about_box()
                    .render(f, area, true, false, &app.theme);
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let mut found = None;
        for y in 0..buf.area.height {
            let line: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
            // Note: char position, not byte index — the box borders are
            // multi-byte, so `str::find` would be off by 2.
            if let Some(byte_idx) = line.find("[ OK ]") {
                let col = line[..byte_idx].chars().count() as u16;
                found = Some((col, y));
                break;
            }
        }
        let (bx, by) = found.expect("OK button not rendered");
        let area = ratatui::layout::Rect::new(0, 0, 100, 40);
        // Every column of the drawn button is clickable...
        for dx in 0..6u16 {
            assert!(
                app.about_box().hit_test(bx + dx, by, area),
                "click on drawn OK at +{} must hit",
                dx
            );
        }
        // ...and the row above the drawn button is not.
        assert!(
            !app.about_box().hit_test(bx, by - 1, area),
            "row above the drawn OK must not hit"
        );
    }

    #[test]
    fn about_url_renders_unsplit() {
        // The URL must render as one line (not wrapped) in the About
        // box, so it stays copyable/readable.
        let app = test_app();
        let backend = TestBackend::new(100, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                let mb = MessageBox::new("About", &app.about_message);
                mb.render(f, area, true, false, &app.theme);
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let lines: Vec<String> = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        let full_url_line = lines
            .iter()
            .find(|l| l.contains("https://github.com/walley/Rustama"))
            .expect("URL missing from About render");
        // URL intact on a single line (the "GitHub:" prefix and the
        // full URL together, unsplit).
        assert!(
            full_url_line.trim().starts_with("GitHub:") || full_url_line.contains("GitHub:"),
            "URL should follow the GitHub: prefix: {}",
            full_url_line
        );
    }
}

#[cfg(test)]
mod about_logo_tests {
    use super::ui;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    #[test]
    fn logo_lines_match_rustama_sh_art() {
        let logo = ui::rustama_logo_lines();
        assert_eq!(logo.len(), 3, "three art rows");
        // Plain text of the logo matches rustama.sh's echo payloads.
        let plain = |l: &ratatui::text::Line| -> String {
            l.spans.iter().map(|s| s.content.to_string()).collect()
        };
        assert_eq!(plain(&logo[0]), "▀█▀█ ▀█ █ ▀█▀▀ ▀██▀ ▀█▀█ ▀█▄ ▄█ ▀█▀█");
        assert_eq!(plain(&logo[1]), "██▄▀ ██ █  ▀▀█  ██  ██▄█ ██ █ █ ██▄█");
        assert_eq!(plain(&logo[2]), "██ █ ██▄█ ██▄█  ██  ██ █ ██   █ ██ █");
    }

    #[test]
    fn about_renders_centered_logo() {
        // Render the About box the way ui() does and check the logo is
        // there, horizontally centered in the popup.
        let backend = TestBackend::new(100, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                let mb = ui::MessageBox::new("About", "msg")
                    .with_header(ui::rustama_logo_lines());
                mb.render(f, area, true, false, &ui::Theme::default());
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let lines: Vec<String> = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        // Find the popup top border to derive the popup geometry.
        let top = lines
            .iter()
            .position(|l| l.contains("┌") && l.contains("About"))
            .expect("About popup missing") as u16;
        let top_row = lines[top as usize].clone();
        let border = &lines[top as usize];
        // ┌/┐/▀ are multi-byte UTF-8 and `find`/`char_indices` return
        // BYTE offsets — column math needs CHAR positions.
        let char_col = |s: &str, needle: char, from_end: bool| -> u16 {
            let chars: Vec<char> = s.chars().collect();
            if from_end {
                chars.iter().rposition(|c| *c == needle).unwrap() as u16
            } else {
                chars.iter().position(|c| *c == needle).unwrap() as u16
            }
        };
        let left = char_col(border, '┌', false);
        // The title " About " sits in the top border; the top-right
        // corner is the rightmost '┐'.
        let right = char_col(border, '┐', true);
        let inner_w = right - left - 2; // ┌ + 2 borders
        // The logo's first row, centered: first non-space col of the
        // logo row vs the inner area.
        // inner.y = top + 1 (Margin::new(2, 1) insets 1 row), so the
        // first header row is directly below the top border.
        let logo_row = &lines[(top + 1) as usize];
        assert!(
            logo_row.contains("▀█▀█ ▀█ █ ▀█▀▀ ▀██▀"),
            "logo row must hold the art: {:?}",
            logo_row
        );
        // First logo cell = char position of the first art char.
        let logo_start = char_col(logo_row, '▀', false);
        // Centering: logo occupies [logo_start, logo_start+36) and the
        // inner area starts at left+2 with width inner_w-2; center
        // means equal slack on both sides.
        // The MessageBox inner area = popup inset by Margin(2, 1):
        // x from left+2 to left+2+inner_width-1 where inner_width =
        // popup_w - 4. Derive popup width from the border span.
        let popup_w = right - left + 1;
        let inner_x = left + 2;
        let inner_width = popup_w - 4;
        let slack_left = logo_start - inner_x;
        let slack_right = inner_x + inner_width - (logo_start + 36);
        // Centering allows at most 1 column of asymmetry (integer math).
        assert!(
            (slack_left as i16 - slack_right as i16).abs() <= 1,
            "logo must be centered: left slack {} vs right slack {} (top: {:?}, logo: {:?})",
            slack_left,
            slack_right,
            top_row,
            logo_row
        );
    }
}

#[cfg(test)]
mod edit_mode_render_tests {
    use super::render_output;
    use crate::app::{App, ChatMessage};
    use crate::config::Config;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn test_app() -> App {
        App::new(Config {
            logging: false,
            logfile: std::env::temp_dir()
                .join(format!("rustama-editrender-{}.log", std::process::id()))
                .to_string_lossy()
                .to_string(),
            ..Config::default()
        })
    }

    fn render_view(app: &mut App) -> String {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                render_output(f, app, area);
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn markers_appear_only_in_edit_mode() {
        let mut app = test_app();
        app.messages = vec![
            ChatMessage::user("hello".to_string()),
            ChatMessage::assistant("world".to_string()),
        ];
        // Off: no markers.
        let view = render_view(&mut app);
        assert!(!view.contains("\u{270E}"), "pencil without edit mode:\n{}", view);
        assert!(!view.contains("\u{2716}"), "cross without edit mode:\n{}", view);

        // On: both markers beside every message.
        app.edit_mode = true;
        let view = render_view(&mut app);
        assert!(view.contains("\u{270E}"), "pencil missing in edit mode:\n{}", view);
        assert!(view.contains("\u{2716}"), "cross missing in edit mode:\n{}", view);
    }

    #[test]
    fn markers_render_for_tool_calls_and_results() {
        let mut app = test_app();
        app.messages = vec![
            ChatMessage::tool_call("bash".to_string(), "{}".to_string(), Some("c1".to_string())),
            ChatMessage::tool_result("bash".to_string(), "done".to_string(), Some("c1".to_string())),
        ];
        app.edit_mode = true;
        let view = render_view(&mut app);
        // Two messages → two pencils and two crosses.
        assert_eq!(view.matches("\u{270E}").count(), 2, "view:\n{}", view);
        assert_eq!(view.matches("\u{2716}").count(), 2, "view:\n{}", view);
    }

    #[test]
    fn marker_hit_regions_match_rendered_cells_and_panel_origin() {
        // The hit rectangles must cover exactly the cells where the
        // renderer drew the markers, including a non-zero panel origin.
        use crate::app::EditMarker;
        let mut app = test_app();
        app.messages = vec![ChatMessage::user("hello".to_string())];
        app.edit_mode = true;
        let backend = TestBackend::new(80, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = ratatui::layout::Rect::new(7, 3, 60, 15);
                render_output(f, &mut app, area);
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        assert_eq!(app.edit_marker_hits.len(), 2);
        for hit in &app.edit_marker_hits {
            assert_eq!(buf[(hit.x, hit.y)].symbol(), "[");
            let expected = match hit.marker {
                EditMarker::Edit => "\u{270E}",
                EditMarker::Delete => "\u{2716}",
            };
            assert_eq!(buf[(hit.x + 1, hit.y)].symbol(), expected);
            assert_eq!(buf[(hit.x + 2, hit.y)].symbol(), "]");
            assert!(hit.x >= 8, "panel origin was ignored: {hit:?}");
            assert!(hit.y >= 4, "panel origin was ignored: {hit:?}");
        }
        // Clicking the exact recorded cross region must hit message 0.
        let cross = app
            .edit_marker_hits
            .iter()
            .find(|h| h.marker == EditMarker::Delete)
            .copied()
            .unwrap();
        app.handle_click(cross.x + 1, cross.y, 80, 20);
        assert!(app.show_delete_confirm);
    }

    #[test]
    fn marker_hits_follow_wrapping_offsets_and_actual_screen_rows() {
        use crate::app::EditMarker;
        let mut app = test_app();
        app.justify = false;
        app.edit_mode = true;
        app.messages = (0..7)
            .map(|i| {
                ChatMessage::user(format!(
                    "message {i}: {}",
                    "several words which must wrap onto more physical rows ".repeat(4)
                ))
            })
            .collect();
        let backend = TestBackend::new(54, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = ratatui::layout::Rect::new(5, 2, 44, 28);
                render_output(f, &mut app, area);
            })
            .unwrap();

        assert!(app.cached_msg_lines[1] >= 3, "test must include wrapped lines");
        assert_eq!(app.cached_msg_lines.len(), app.messages.len());
        let buf = terminal.backend().buffer().clone();
        assert!(app.edit_marker_hits.iter().all(|hit| hit.y < 28), "bad hit map: {:?}; origin={:?}; scroll={}; msg_lines={:?}; wrapped={}", app.edit_marker_hits, app.output_origin, app.scroll_offset, app.cached_msg_lines, app.cached_wrapped.len());
        for hit in &app.edit_marker_hits {
            assert!(hit.y < 28, "stale hit beyond test viewport: {hit:?}");
            assert_eq!(
                hit.y,
                app.output_origin.1 + 1
                    + (app.cached_msg_lines[hit.msg] - app.scroll_offset as usize) as u16
            );
            assert_eq!(buf[(hit.x, hit.y)].symbol(), "[");
            let symbol = match hit.marker {
                EditMarker::Edit => "\u{270E}",
                EditMarker::Delete => "\u{2716}",
            };
            assert_eq!(buf[(hit.x + 1, hit.y)].symbol(), symbol);
        }
        let last_visible_msg = app
            .edit_marker_hits
            .iter()
            .map(|hit| hit.msg)
            .max()
            .unwrap();
        assert!(last_visible_msg >= 2, "test viewport should contain several markers");

        // Clicking a later visible pencil must select precisely that
        // physical row's message, not one several messages earlier.
        let hit = app
            .edit_marker_hits
            .iter()
            .find(|hit| hit.msg == last_visible_msg && hit.marker == EditMarker::Edit)
            .copied()
            .unwrap();
        app.handle_click(hit.x + 1, hit.y, 60, 40);
        assert!(app.editing_message);
        assert_eq!(app.edit_selection, hit.msg);
    }

    #[test]
    fn f4_stays_at_real_end_after_marker_rerender() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = test_app();
        app.hintbar = false;
        app.messages = (0..40)
            .map(|i| ChatMessage::user(format!("message {i} with enough words to wrap around the output panel")))
            .collect();
        let backend = TestBackend::new(45, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| super::ui(f, &mut app)).unwrap();
        // Start somewhere else, as happens after browsing history.
        app.auto_scroll = false;
        app.scroll_offset = 3;
        app.handle_global_key(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE));
        terminal.draw(|f| super::ui(f, &mut app)).unwrap();
        let max_scroll = app.cached_wrapped.len().saturating_sub(app.output_height as usize);
        assert_eq!(app.scroll_offset as usize, max_scroll, "F4 did not stay at end");
        assert_eq!(app.edit_selection, app.messages.len() - 1);
        let buf = terminal.backend().buffer().clone();
        let view: String = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(view.contains("around the output panel"), "end of last message not visible:\n{view}");
    }

    #[test]
    fn f4_with_long_last_message_stays_at_end_and_np_reveals_its_marker() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = test_app();
        app.hintbar = false;
        app.messages = vec![
            ChatMessage::user("start".to_string()),
            ChatMessage::assistant((0..100).map(|i| format!("line {i}\n")).collect()),
        ];
        let backend = TestBackend::new(70, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        app.handle_global_key(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE));
        terminal.draw(|f| super::ui(f, &mut app)).unwrap();
        let max_scroll = app.cached_wrapped.len().saturating_sub(app.output_height as usize);
        assert_eq!(app.scroll_offset as usize, max_scroll);
        assert_eq!(app.edit_selection, 1);

        // N at the last message is also a way to intentionally reveal
        // its marker without changing the selection.
        app.handle_global_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        terminal.draw(|f| super::ui(f, &mut app)).unwrap();
        assert!(app.edit_marker_hits.iter().any(|h| h.msg == 1));
        assert!(app.scroll_offset < max_scroll as u16);
    }

    #[test]
    fn click_message_after_delete_and_scroll_uses_current_output_origin() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = test_app();
        app.hintbar = false;
        app.messages = (0..12)
            .map(|i| ChatMessage::user(format!("message-{i}")))
            .collect();
        app.edit_mode = true;
        let backend = TestBackend::new(70, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| super::ui(f, &mut app)).unwrap();

        // Delete a message, scroll elsewhere, and click the body of a
        // visible message (not a marker). Selection must be based on
        // the new cache, new scroll, and actual output origin.
        app.edit_selection = 2;
        app.delete_selected_message();
        app.home();
        for _ in 0..3 {
            app.handle_global_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        terminal.draw(|f| super::ui(f, &mut app)).unwrap();
        let clicked_line = app.scroll_offset as usize + 1;
        let expected = app.message_for_wrapped_line(clicked_line).unwrap();
        let row = app.output_origin.1 + 1 + 1;
        app.handle_click(25, row, 70, 12);
        assert_eq!(app.edit_selection, expected);
        assert_eq!(app.message_at_row(row), Some(expected));
        assert!(!app.show_delete_confirm, "body click opened deletion dialog");
        assert!(!app.editing_message, "body click opened editor");
    }

    #[test]
    fn edit_mode_down_and_end_reach_real_conversation_end() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = test_app();
        app.messages = vec![
            ChatMessage::user("start".to_string()),
            ChatMessage::assistant(
                (1..=80)
                    .map(|i| format!("final line {i}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
        ];
        app.edit_mode = true;
        let backend = TestBackend::new(60, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| render_output(f, &mut app, f.area()))
            .unwrap();
        app.edit_selection = 0;
        app.scroll_offset = 0;

        // Down uses normal text scrolling and never changes the message
        // selected for editing. The bottom lines remain reachable.
        let selected = app.edit_selection;
        for _ in 0..100 {
            app.handle_global_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            terminal
                .draw(|f| render_output(f, &mut app, f.area()))
                .unwrap();
        }
        let visible = app.output_height as usize;
        let max_scroll = app.cached_wrapped.len().saturating_sub(visible);
        assert_eq!(app.scroll_offset as usize, max_scroll);
        assert_eq!(app.edit_selection, selected, "Down changed message selection");

        // PageDown also clamps at exactly the same real end.
        app.scroll_offset = 0;
        for _ in 0..20 {
            app.handle_global_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
            terminal
                .draw(|f| render_output(f, &mut app, f.area()))
                .unwrap();
        }
        assert_eq!(app.scroll_offset as usize, max_scroll);
        assert_eq!(app.edit_selection, selected, "PageDown changed message selection");

        // End goes straight there too.
        app.scroll_offset = 0;
        app.handle_global_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        terminal
            .draw(|f| render_output(f, &mut app, f.area()))
            .unwrap();
        assert_eq!(app.scroll_offset as usize, max_scroll);
        assert_eq!(app.edit_selection, selected, "End changed message selection");

        // Render at that offset and prove the final source line and the
        // trailing blank line are reachable (not just the marker line).
        terminal
            .draw(|f| render_output(f, &mut app, f.area()))
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let view: String = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(view.contains("final line 80"), "last line not visible:\n{view}");

        // Up, PageUp, and Home are normal output scrolling too and do
        // not turn into previous-message navigation.
        app.handle_global_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        terminal.draw(|f| render_output(f, &mut app, f.area())).unwrap();
        assert_eq!(app.scroll_offset as usize, max_scroll - 1);
        app.handle_global_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        terminal.draw(|f| render_output(f, &mut app, f.area())).unwrap();
        assert!(app.scroll_offset as usize <= max_scroll - 1);
        app.handle_global_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        terminal.draw(|f| render_output(f, &mut app, f.area())).unwrap();
        assert_eq!(app.scroll_offset, 0);
        assert_eq!(app.edit_selection, selected);
    }

    #[test]
    fn edit_mode_hints_show_scroll_and_np_selection_keys() {
        let mut app = test_app();
        app.hintbar = true;
        app.edit_mode = true;
        app.status_message = "Editing context".to_string();
        let backend = TestBackend::new(160, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| super::ui(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let view: String = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(view.contains("N/P:Select"), "hint missing N/P:\n{view}");
        assert!(view.contains("Arrows/PgUp/PgDn:Scroll"), "hint missing scroll keys:\n{view}");
        assert!(view.contains("Editing context"), "status missing:\n{view}");
        assert!(!view.contains("Arrows/PgUp/PgDn:Scroll  Enter/✎:Edit  Del/✖:Remove  F4/Esc:Done Editing context"));
    }

    #[test]
    fn cross_click_opens_confirmation_and_remove_mouse_click_deletes() {
        use crate::app::EditMarker;
        use crate::ui::{ConfirmFocus, ConfirmHit};
        let mut app = test_app();
        app.hintbar = false;
        app.messages = vec![ChatMessage::user("delete me".to_string())];
        app.edit_mode = true;
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| super::ui(f, &mut app)).unwrap();
        let cross = app
            .edit_marker_hits
            .iter()
            .find(|h| h.marker == EditMarker::Delete)
            .copied()
            .expect("rendered cross hit region");
        let before = app.messages.len();

        // A real output-panel ✖ click must open the modal, not delete.
        app.handle_click(cross.x + 1, cross.y, 80, 24);
        assert!(app.show_delete_confirm, "✖ click did not open confirmation");
        assert_eq!(app.messages.len(), before);
        assert_eq!(app.delete_confirm_focus, ConfirmFocus::No);

        // Locate Remove using the same ConfirmationBox hit-test as the
        // renderer, then complete a press/release click.
        let cb = app.delete_confirmation_box();
        let area = ratatui::layout::Rect::new(0, 0, 80, 24);
        let mut remove = None;
        for y in 0..24 {
            for x in 0..80 {
                if cb.hit_test(x, y, area) == ConfirmHit::Yes {
                    remove = Some((x, y));
                    break;
                }
            }
        }
        let (x, y) = remove.expect("Remove button");
        app.handle_click(x, y, 80, 24);
        assert!(app.show_delete_confirm, "mouse-down must not delete yet");
        assert_eq!(app.messages.len(), before);
        app.handle_mouse_up(x, y, 80, 24);
        assert!(!app.show_delete_confirm);
        assert!(app.messages.is_empty(), "confirmed ✖ deletion did not happen");

        // Regression: the next frame must not reuse the old cached
        // message or its stale marker hit region.
        terminal.draw(|f| super::ui(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let view: String = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!view.contains("delete me"), "deleted text still rendered:\n{view}");
        assert!(app.edit_marker_hits.is_empty(), "stale marker hit region survived deletion");
        assert!(app.cached_output.is_empty(), "stale history cache survived deletion");
    }

    #[test]
    fn same_length_message_edit_invalidates_render_cache() {
        let mut app = test_app();
        app.messages = vec![ChatMessage::user("before".to_string())];
        app.edit_mode = true;
        let initial = render_view(&mut app);
        assert!(initial.contains("before"));
        let revision = app.history_revision;

        app.edit_selection = 0;
        app.begin_message_edit();
        app.textarea = ratatui_textarea::TextArea::default();
        app.textarea.insert_str("after!"); // same byte length as "before"
        app.commit_message_edit();

        assert!(app.history_revision > revision);
        assert_eq!(app.messages.len(), 1, "test requires unchanged message count");
        let updated = render_view(&mut app);
        assert!(updated.contains("after!"), "edited text not rendered:\n{updated}");
        assert!(!updated.contains("before"), "old cached text still rendered:\n{updated}");
    }

    #[test]
    fn delete_confirmation_renders_and_cancel_preserves_message() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = test_app();
        app.messages = vec![ChatMessage::user("keep me".to_string())];
        app.edit_mode = true;
        app.handle_global_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| super::ui(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let view: String = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(view.contains("Remove Message"), "dialog not rendered:\n{view}");
        assert!(view.contains("Remove"), "Remove button missing:\n{view}");
        assert!(view.contains("Cancel"), "Cancel button missing:\n{view}");
        app.handle_global_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.show_delete_confirm);
        assert_eq!(app.messages.len(), 1);
    }

    #[test]
    fn msg_line_map_tracks_each_message() {
        let mut app = test_app();
        app.messages = vec![
            ChatMessage::user("first".to_string()),
            ChatMessage::assistant("second".to_string()),
        ];
        let _ = render_view(&mut app);
        assert_eq!(app.cached_msg_lines.len(), 2);
        // First message starts at line 0; second is further down.
        assert_eq!(app.cached_msg_lines[0], 0);
        assert!(app.cached_msg_lines[1] > 0);
    }
}
