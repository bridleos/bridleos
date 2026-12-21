mod chat;
mod layout;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bridle_rpc::default_socket_path;
use clap::Parser;
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use serde_json::{Value, json};

#[derive(Debug, Parser)]
#[command(
    name = "bridle-tui",
    version,
    about = "Keyboard-driven TUI thin client for Bridle"
)]
struct Args {
    /// Project directory to inspect and control.
    #[arg(long, default_value = ".")]
    project: PathBuf,

    /// Unix socket path for bridled.
    #[arg(long)]
    socket: Option<PathBuf>,
    /// Expected session when handed a terminal by the launcher.
    #[arg(long)]
    session: Option<String>,
    /// Use the launcher's private readiness socket on fd 2.
    #[arg(long, hide = true)]
    handoff: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum InputMode {
    Chat,
    Normal,
    Command,
    Search,
}

#[derive(Debug, Clone)]
struct AppState {
    layout: layout::Presentation,
    chat: chat::Chat,
    project_path: String,
    uptime_secs: u64,
    plugins: Vec<(String, String)>,
    processes: Vec<(String, bool)>,
    selected_plugin: usize,
    output: String,
    status_line: String,
    mode: InputMode,
    input_buf: String,
}

impl AppState {
    fn new(project_path: String) -> Self {
        Self {
            layout: layout::Presentation::default(),
            chat: chat::Chat::default(),
            project_path,
            uptime_secs: 0,
            plugins: Vec::new(),
            processes: Vec::new(),
            selected_plugin: 0,
            output: "Press [R] refresh, [r] reload plugin, [u] rollback, [c] compact memory, [:] run command, [/] search memory, [q] quit.".into(),
            status_line: "Ready".into(),
            mode: InputMode::Chat,
            input_buf: String::new(),
        }
    }

    fn selected_plugin_id(&self) -> Option<&str> {
        self.plugins
            .get(self.selected_plugin)
            .map(|(id, _)| id.as_str())
    }
}

fn draw_ui(frame: &mut Frame, app: &AppState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(3),
        ])
        .split(frame.area());

    // Header
    let header = Paragraph::new(Line::from(vec![
        Span::styled(
            " BRIDLE ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            "  {}  |  {}  |  {}s  |  {}",
            app.chat.session, app.status_line, app.uptime_secs, app.project_path
        )),
    ]))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title("Adaptive Workspace"),
    );
    frame.render_widget(header, chunks[0]);

    // Main body: left sidebar (plugins + processes) | right output pane
    let body = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(34), Constraint::Percentage(66)])
        .split(chunks[1]);

    let sidebar = app.layout.sidebar();
    let columns = Layout::vertical([Constraint::Min(3), Constraint::Length(5)]).split(if sidebar {
        body[0]
    } else {
        body[1]
    });
    let content = if sidebar { body[1] } else { columns[0] };
    let left = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(65), Constraint::Percentage(35)])
        .split(if sidebar { columns[0] } else { body[0] });

    let plugin_items: Vec<ListItem> = if app.plugins.is_empty() {
        vec![ListItem::new("(no active plugins)")]
    } else {
        app.plugins
            .iter()
            .enumerate()
            .map(|(i, (id, ver))| {
                let style = if i == app.selected_plugin {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                let prefix = if i == app.selected_plugin { "> " } else { "  " };
                ListItem::new(format!("{prefix}{id} v{ver}")).style(style)
            })
            .collect()
    };
    let plugins_widget = List::new(plugin_items).block(
        Block::default()
            .borders(Borders::ALL)
            .title("Plugins (j/k, r reload, u rollback)"),
    );
    frame.render_widget(plugins_widget, left[0]);

    let proc_items: Vec<ListItem> = if app.processes.is_empty() {
        vec![ListItem::new("(no supervised processes)")]
    } else {
        app.processes
            .iter()
            .map(|(name, running)| {
                let badge = if *running { "UP" } else { "DOWN" };
                ListItem::new(format!("[{badge}] {name}"))
            })
            .collect()
    };
    let procs_widget =
        List::new(proc_items).block(Block::default().borders(Borders::ALL).title("Processes"));
    frame.render_widget(procs_widget, left[1]);

    let right = [content, columns[1]];
    let progress = app
        .chat
        .runs
        .iter()
        .map(|(id, status)| ListItem::new(format!("{status}  {id}")))
        .collect::<Vec<_>>();
    frame.render_widget(
        List::new(progress).block(Block::bordered().title(if sidebar {
            "Sidebar · Run progress"
        } else {
            "Run progress"
        })),
        right[1],
    );
    let (title, text) = match app.mode {
        InputMode::Chat if app.chat.pending.is_some() => {
            let p = app.chat.pending.as_ref().unwrap();
            let data = &p["consent"];
            (
                match data["destination"].as_str() {
                    Some("Anthropic Claude") => "Send once to Anthropic Claude?",
                    Some("OpenAI Codex") => "Send once to OpenAI Codex?",
                    _ => "Unknown destination",
                },
                format!(
                    "Objective: {:?}\nChart: {:?}\nAlso send revision, dirty flag and preview status.\n{} · {} · usage unknown\n/send {} or /deny",
                    data["objective"].as_str().unwrap_or_default(),
                    data["selection"].as_str().unwrap_or_default(),
                    data["destination"].as_str().unwrap_or_default(),
                    p["reason"].as_str().unwrap_or_default(),
                    p["run_id"].as_str().unwrap_or_default()
                ),
            )
        }
        InputMode::Chat
            if app
                .chat
                .proposal
                .as_ref()
                .is_some_and(|p| p["scope"] == "palette") =>
        {
            let p = app.chat.proposal.as_ref().unwrap();
            let add = &p["diff"]["add"];
            (
                "Review project shortcut",
                format!(
                    "Add Ctrl-G: {} → prefill `{}` (Enter to run)\nNew permissions: {} · /apply or /deny\n{}",
                    add["label"].as_str().unwrap_or_default(),
                    add["action"].as_str().unwrap_or_default(),
                    p["permissions"],
                    p["reason"].as_str().unwrap_or_default()
                ),
            )
        }
        InputMode::Chat if app.chat.proposal.is_some() => {
            let p = app.chat.proposal.as_ref().unwrap();
            let target = &p["target"];
            let (verb, button) = if let Some(b) = p["diff"].get("add") {
                ("Add", b)
            } else {
                ("Remove", &p["diff"]["remove"])
            };
            (
                "Review project view",
                format!(
                    "{} · layout r{}\nClient {} · {} r{}\n{verb} {} → {} ({}, current {})\nNew permissions: {} · /apply or /deny{}",
                    target["view"],
                    p["base"],
                    target["client"],
                    target["selection"],
                    target["revision"],
                    button["label"],
                    button["action"],
                    button["theme"],
                    button["binding"].as_str().unwrap_or("?"),
                    p["permissions"],
                    p["reason"]
                        .as_str()
                        .map(|s| format!("\n{s}"))
                        .unwrap_or_default()
                ),
            )
        }
        InputMode::Chat => (
            "Chat",
            app.chat
                .suggestion
                .as_ref()
                .map(|s| format!("Suggestion: /reflect · {s}"))
                .into_iter()
                .chain(
                    app.chat
                        .shortcut
                        .as_ref()
                        .map(|label| format!("Ctrl-G · {label} · /remove-shortcut")),
                )
                .chain(
                    app.chat
                        .turns
                        .iter()
                        .rev()
                        .take(
                            usize::from(right[0].height.saturating_sub(
                                if app.chat.suggestion.is_some() || app.chat.shortcut.is_some() {
                                    5
                                } else {
                                    2
                                },
                            )) / 2,
                        )
                        .rev()
                        .cloned(),
                )
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        InputMode::Command => (
            "Palette · command [JSON]",
            format!(
                "cancel [run ID] · target: {}\n{}",
                app.chat.target.as_deref().unwrap_or("none"),
                app.chat
                    .commands
                    .iter()
                    .filter(|s| s.starts_with(&app.input_buf))
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
        ),
        _ => ("Runtime Dashboard", app.output.clone()),
    };
    let mut output_widget = Paragraph::new(text)
        .wrap(Wrap { trim: false })
        .block(Block::default().borders(Borders::ALL).title(title));
    if app.mode == InputMode::Chat {
        let scroll = output_widget
            .line_count(right[0].width.saturating_sub(2))
            .saturating_sub(right[0].height.into());
        output_widget = output_widget.scroll((scroll.try_into().unwrap_or(u16::MAX), 0));
    }
    frame.render_widget(output_widget, right[0]);

    // Footer / command input bar
    let footer_text = match app.mode {
        InputMode::Chat => format!("> {}",app.chat.draft),
        InputMode::Normal => {
            "[i] chat  [j/k] select  [r] reload  [u] rollback  [c] compact  [:] palette  [/] search  [R] refresh  [q] quit"
                .to_string()
        }
        InputMode::Command => format!(":{} (Enter to run, Esc to cancel)", app.input_buf),
        InputMode::Search => format!("/{} (Enter to search memory, Esc to cancel)", app.input_buf),
    };
    let footer_style = match app.mode {
        InputMode::Chat => Style::default().fg(Color::Cyan),
        InputMode::Normal => Style::default().fg(Color::DarkGray),
        InputMode::Command => Style::default().fg(Color::Green),
        InputMode::Search => Style::default().fg(Color::Cyan),
    };
    let offset = if app.mode == InputMode::Chat {
        Line::from(footer_text.as_str())
            .width()
            .saturating_sub(chunks[2].width.saturating_sub(2).into()) as u16
    } else {
        0
    };
    let footer_title = match app.mode {
        InputMode::Normal => "Runtime Dashboard · [i] chat · Ctrl-P palette · Ctrl-C detach",
        _ => "Enter send · Esc inspect · Ctrl-P palette · Ctrl-C detach",
    };
    let footer = Paragraph::new(footer_text)
        .scroll((0, offset))
        .style(footer_style)
        .block(Block::bordered().title(footer_title));
    frame.render_widget(footer, chunks[2]);
}

async fn call_daemon(socket: &Path, method: &str, params: Value) -> bridle_rpc::Result<Value> {
    tokio::time::timeout(
        Duration::from_secs(3),
        bridle_rpc::call_daemon(socket, method, params),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "RPC timed out; outcome unknown"))?
}

fn has_interactive_chat_service(services: &Value) -> bool {
    services["services"].as_array().is_some_and(|list| {
        list.iter().any(|s| {
            matches!(
                s["service"].as_str(),
                Some("adaptation.planner" | "agent.runner" | "agent.runner.codex")
            )
        })
    })
}

fn format_dashboard_overview(web_url: Option<&str>, plugin_count: usize) -> String {
    let mut lines = vec![format!(
        "Runtime Dashboard — {plugin_count} active plugin(s), no built-in chat agent mounted."
    )];
    if let Some(url) = web_url {
        lines.push(format!("Web app: {url}"));
    }
    lines.push(String::new());
    lines.push(
        "Use your coding agent in this repo (instructions auto-synced to .bridle/AGENT.md)."
            .into(),
    );
    lines.push(
        "After edits, press [r] to hot-reload the selected plugin or [u] to roll back.".into(),
    );
    lines.push(String::new());
    lines.push(
        "Keys: [j/k] select · [r] reload · [u] rollback · [:] palette · [/] search · [i] chat · [R] refresh · [q] quit".into(),
    );
    lines.join("\n")
}

async fn refresh_state(socket: &Path, app: &mut AppState) {
    if let Ok(status) = call_daemon(socket, "daemon.status", json!({})).await {
        app.uptime_secs = status
            .get("uptime_secs")
            .and_then(Value::as_u64)
            .unwrap_or(0);
    }

    if let Ok(list) = call_daemon(socket, "plugin.list", json!({ "path": app.project_path })).await
    {
        app.plugins = list
            .get("plugins")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| {
                        Some((
                            v.get("id")?.as_str()?.to_string(),
                            v.get("version")?.as_str()?.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if app.selected_plugin >= app.plugins.len() && !app.plugins.is_empty() {
            app.selected_plugin = app.plugins.len() - 1;
        }
        app.status_line = format!("{} plugins active", app.plugins.len());
    } else {
        app.status_line = "Project not mounted (run `bridleos init` or `bridleos mount`)".into();
    }

    if let Ok(procs) =
        call_daemon(socket, "process.list", json!({ "path": app.project_path })).await
    {
        app.processes = procs
            .get("processes")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| {
                        Some((
                            v.get("name")?.as_str()?.to_string(),
                            v.get("running")?.as_bool().unwrap_or(false),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let socket = args.socket.unwrap_or_else(default_socket_path);
    let project_path = std::fs::canonicalize(&args.project)
        .unwrap_or(args.project)
        .display()
        .to_string();

    let mut app = AppState::new(project_path);
    let attachment =
        call_daemon(&socket, "project.attach", json!({"path":app.project_path})).await?;
    app.chat.session = attachment["session_id"]
        .as_str()
        .ok_or("missing session")?
        .to_owned();
    if args.session.is_some_and(|id| id != app.chat.session) {
        return Err("session changed before handoff".into());
    }
    app.sync_chat(&socket).await?;
    refresh_state(&socket, &mut app).await;
    if let Ok(services) =
        call_daemon(&socket, "service.list", json!({ "path": app.project_path })).await
        && !has_interactive_chat_service(&services)
    {
        let web_url = call_daemon(&socket, "api.info", json!({ "path": app.project_path }))
            .await
            .ok()
            .filter(|v| v["running"] == true)
            .and_then(|v| v["url"].as_str().map(str::to_owned));
        app.mode = InputMode::Normal;
        app.output = format_dashboard_overview(web_url.as_deref(), app.plugins.len());
    }
    match layout::Presentation::load() {
        Ok(layout) => app.layout = layout,
        Err(e) => app.status_line = format!("Using default layout: {e}"),
    }

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let run_res = async {
        if args.handoff {
            use std::io::{Read, Write};
            use std::os::fd::AsFd;
            terminal.draw(|f| draw_ui(f, &app))?;
            let mut channel =
                std::os::unix::net::UnixStream::from(io::stderr().as_fd().try_clone_to_owned()?);
            channel.set_read_timeout(Some(Duration::from_secs(3)))?;
            writeln!(channel, "READY {}", app.chat.session)?;
            let mut reply = [0; 3];
            channel.read_exact(&mut reply)?;
            if reply != *b"GO\n" {
                return Err("handoff declined".into());
            }
        }
        run_loop(&mut terminal, &socket, &mut app).await
    }
    .await;

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    run_res
}

async fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    socket: &Path,
    app: &mut AppState,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut next_poll = std::time::Instant::now();
    loop {
        if std::time::Instant::now() >= next_poll {
            if let Err(e) = app.sync_chat(socket).await {
                app.status_line = e.to_string();
            }
            next_poll = std::time::Instant::now() + Duration::from_millis(350);
        }
        terminal.draw(|f| draw_ui(f, app))?;

        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }

        if key.modifiers.contains(event::KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('c') => break,
                KeyCode::Char('g')
                    if app.mode == InputMode::Chat
                        && app.chat.shortcut.is_some()
                        && app.chat.proposal.is_none()
                        && app.chat.pending.is_none() =>
                {
                    // Prefill only. Enter still goes through normal palette validation and grants.
                    if let Ok(Ok(report)) = tokio::time::timeout(
                        Duration::from_millis(500),
                        call_daemon(socket, "learning.reflect", json!({"path":app.project_path})),
                    )
                    .await
                        && report["shortcut"]["label"].as_str() == app.chat.shortcut.as_deref()
                        && let Some(action) = report["shortcut"]["action"].as_str()
                    {
                        if tokio::time::timeout(Duration::from_millis(500), app.palette(socket))
                            .await
                            .is_ok()
                            && app.chat.commands.iter().any(|cmd| cmd == action)
                        {
                            app.input_buf = action.into();
                            app.mode = InputMode::Command;
                            continue;
                        }
                    }
                    app.status_line = "Shortcut unavailable; check the command palette".into();
                }
                KeyCode::Char('p') => {
                    app.mode = InputMode::Command;
                    app.input_buf.clear();
                    app.palette(socket).await;
                }
                _ => {}
            }
            continue;
        }
        match app.mode {
            InputMode::Chat => match key.code {
                KeyCode::Esc => app.mode = InputMode::Normal,
                KeyCode::Enter => {
                    app.send(socket).await;
                    next_poll = std::time::Instant::now();
                }
                KeyCode::Backspace => {
                    app.chat.draft.pop();
                }
                KeyCode::Char(c) if app.chat.draft.len() < 2048 => app.chat.draft.push(c),
                _ => {}
            },
            InputMode::Normal => match key.code {
                KeyCode::Char('i') => app.mode = InputMode::Chat,
                KeyCode::Char('q') => break,
                KeyCode::Char('j') | KeyCode::Down => {
                    if !app.plugins.is_empty() {
                        app.selected_plugin = (app.selected_plugin + 1) % app.plugins.len();
                    }
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    if !app.plugins.is_empty() {
                        app.selected_plugin =
                            (app.selected_plugin + app.plugins.len() - 1) % app.plugins.len();
                    }
                }
                KeyCode::Char('R') => {
                    refresh_state(socket, app).await;
                }
                KeyCode::Char('r') => {
                    if let Some(id) = app.selected_plugin_id().map(ToOwned::to_owned) {
                        let res = call_daemon(
                            socket,
                            "plugin.reload",
                            json!({ "path": app.project_path, "plugin_id": id }),
                        )
                        .await;
                        app.output = format!("{res:#?}");
                        refresh_state(socket, app).await;
                    }
                }
                KeyCode::Char('u') => {
                    if let Some(id) = app.selected_plugin_id().map(ToOwned::to_owned) {
                        let res = call_daemon(
                            socket,
                            "plugin.rollback",
                            json!({ "path": app.project_path, "plugin_id": id }),
                        )
                        .await;
                        app.output = format!("{res:#?}");
                        refresh_state(socket, app).await;
                    }
                }
                KeyCode::Char('c') => {
                    let res = call_daemon(
                        socket,
                        "memory.compact",
                        json!({ "path": app.project_path, "limit": 20 }),
                    )
                    .await;
                    app.output = format!("{res:#?}");
                }
                KeyCode::Char(':') => {
                    app.palette(socket).await;
                    app.mode = InputMode::Command;
                    app.input_buf.clear();
                }
                KeyCode::Char('/') => {
                    app.mode = InputMode::Search;
                    app.input_buf.clear();
                }
                _ => {}
            },
            InputMode::Command | InputMode::Search => match key.code {
                KeyCode::Esc => {
                    app.mode = InputMode::Normal;
                    app.input_buf.clear();
                }
                KeyCode::Backspace => {
                    app.input_buf.pop();
                }
                KeyCode::Enter => {
                    let text = std::mem::take(&mut app.input_buf);
                    let mode = app.mode.clone();
                    app.mode = InputMode::Normal;
                    if !text.trim().is_empty() {
                        match mode {
                            InputMode::Command => {
                                let mut parts = text.trim().splitn(2, ' ');
                                let cmd = parts.next().unwrap_or("");
                                match cmd {
                                    "layout" => {
                                        app.status_line =
                                            app.layout.command(parts.next().unwrap_or("").trim());
                                        app.mode = InputMode::Chat;
                                        continue;
                                    }
                                    "cancel" => {
                                        app.cancel(socket, parts.next().map(str::trim)).await;
                                        app.mode = InputMode::Chat;
                                        continue;
                                    }
                                    "refresh" => {
                                        refresh_state(socket, app).await;
                                        continue;
                                    }
                                    "inspect" => continue,
                                    _ => {}
                                }
                                let args: Value =
                                    match serde_json::from_str(parts.next().unwrap_or("{}")) {
                                        Ok(value) => value,
                                        Err(e) => {
                                            app.output = format!("Invalid command JSON: {e}");
                                            continue;
                                        }
                                    };
                                let res = call_daemon(
                                    socket,
                                    "command.run",
                                    json!({
                                        "path": app.project_path,
                                        "command": cmd,
                                        "args": args,
                                    }),
                                )
                                .await;
                                app.output = match res {
                                    Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_default(),
                                    Err(e) => format!("Error: {e}"),
                                };
                            }
                            InputMode::Search => {
                                let res = call_daemon(
                                    socket,
                                    "memory.search",
                                    json!({
                                        "path": app.project_path,
                                        "query": text.trim(),
                                        "mode": "vector",
                                    }),
                                )
                                .await;
                                app.output = match res {
                                    Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_default(),
                                    Err(e) => format!("Error: {e}"),
                                };
                            }
                            InputMode::Normal | InputMode::Chat => {}
                        }
                    }
                }
                KeyCode::Char(c) => {
                    app.input_buf.push(c);
                }
                _ => {}
            },
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    #[test]
    fn reflection_explains_review_without_soliciting_approval() {
        let mut app = AppState::new("songs".into());
        app.chat.suggestion = Some("2 sessions".into());
        let mut terminal = Terminal::new(TestBackend::new(100, 28)).unwrap();
        terminal.draw(|f| draw_ui(f, &app)).unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(screen.contains("2 sessions"));
        assert!(screen.contains("/reflect"));
        assert!(!screen.contains("/apply"));
    }

    #[tokio::test]
    async fn keep_disclosure_on_failed_approval() {
        let mut app = AppState::new("songs".into());
        app.chat.proposal = Some(serde_json::json!({}));
        app.chat.pending = Some(serde_json::json!({"run_id":"run-123"}));
        for command in ["/send wrong", "/send run-123"] {
            app.chat.draft = command.into();
            app.send(std::path::Path::new("")).await;
            assert_ne!(app.status_line, "Resolve the proposed change first");
            assert!(app.chat.pending.is_some());
        }
    }

    #[test]
    fn disclosure_prompt_names_data_and_run() {
        for destination in ["OpenAI Codex", "Anthropic Claude"] {
            let mut app = AppState::new("songs".into());
            app.chat.pending = Some(
                serde_json::json!({"run_id":"run-123","reason":"preference","consent":{"destination":destination,"selection":"Dawn.txt","objective":"Show this chart in dark mode"}}),
            );
            let mut terminal = Terminal::new(TestBackend::new(100, 28)).unwrap();
            terminal.draw(|f| draw_ui(f, &app)).unwrap();
            let screen: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect();
            for expected in [
                destination,
                "preference",
                "usage unknown",
                "Dawn.txt",
                "dark mode",
                "preview status",
                "/send run-123",
                "/deny",
            ] {
                assert!(screen.contains(expected), "{expected}");
            }
        }
    }

    #[test]
    fn progress_moves_without_moving_the_transcript_or_losing_draft() {
        let mut terminal = Terminal::new(TestBackend::new(100, 28)).unwrap();
        let mut app = AppState::new("songs".into());
        app.chat.runs.push(("test-run".into(), "running".into()));
        app.chat.draft = "draft".into();
        app.chat.turns.push_back("transcript".into());
        for (action, sidebar) in [
            ("inspect", false),
            ("preview sidebar", true),
            ("discard", false),
        ] {
            app.layout.command(action);
            terminal.draw(|f| draw_ui(f, &app)).unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect();
            let column = |word: &str| text[..text.find(word).unwrap()].chars().count() % 100;
            assert_eq!(column("test-run") < 34, sidebar);
            assert!(column("transcript") >= 34);
            assert!(text.contains("draft"));
        }
    }

    #[test]
    fn newest_reply_and_draft_tail_survive_wrapping() {
        for width in [67, 80, 91] {
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            let mut app = AppState::new("songs".into());
            app.chat.turns.push_back(format!(
                "{}{}",
                "irregular words and lines ".repeat(10),
                "x".repeat(1750)
            ));
            app.chat
                .turns
                .push_back("You: last\nOffline fixture: last".into());
            app.chat.draft = format!("{}tail", "w".repeat(100));
            terminal.draw(|f| draw_ui(f, &app)).unwrap();
            let rendered: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect();
            assert!(rendered.contains("Offline fixture: last"));
            assert!(rendered.contains("tail"));
        }
    }

    #[test]
    fn renders_tui_layout_cleanly() {
        let backend = TestBackend::new(100, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = AppState::new("/home/user/music/oeuvre".into());
        app.plugins.push(("song-to-html".into(), "0.1.0".into()));
        app.processes.push(("dev-server".into(), true));

        terminal.draw(|f| draw_ui(f, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        let rendered: String = buffer.content().iter().map(|c| c.symbol()).collect();
        assert!(rendered.contains("BRIDLE"));
        assert!(rendered.contains("song-to-html"));
        assert!(rendered.contains("dev-server"));
    }

    #[test]
    fn chat_service_detection_switches_to_dashboard_when_absent() {
        let no_chat = json!({
            "services": [
                { "service": "api.service", "plugin_id": "api-http-ws" },
                { "service": "song.render", "plugin_id": "song-to-html" }
            ]
        });
        assert!(!has_interactive_chat_service(&no_chat));

        for svc in ["adaptation.planner", "agent.runner", "agent.runner.codex"] {
            let with_chat = json!({ "services": [{ "service": svc }] });
            assert!(has_interactive_chat_service(&with_chat), "{svc}");
        }

        let mut app = AppState::new("/home/user/app-music-studio".into());
        app.mode = InputMode::Normal;
        app.output = format_dashboard_overview(Some("http://127.0.0.1:41234"), 3);
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal.draw(|f| draw_ui(f, &app)).unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered.contains("Runtime Dashboard"));
        assert!(rendered.contains("http://127.0.0.1:41234"));
        assert!(rendered.contains(".bridle/AGENT.md"));
    }
}
