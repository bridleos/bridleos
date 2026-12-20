use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bridle_rpc::{call_daemon, default_socket_path};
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
#[command(name = "bridle-tui", version, about = "Keyboard-driven TUI thin client for Bridle")]
struct Args {
    /// Project directory to inspect and control.
    #[arg(long, default_value = ".")]
    project: PathBuf,

    /// Unix socket path for bridled.
    #[arg(long)]
    socket: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum InputMode {
    Normal,
    Command,
    Search,
}

#[derive(Debug, Clone)]
struct AppState {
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
            project_path,
            uptime_secs: 0,
            plugins: Vec::new(),
            processes: Vec::new(),
            selected_plugin: 0,
            output: "Press [R] refresh, [r] reload plugin, [u] rollback, [c] compact memory, [:] run command, [/] search memory, [q] quit.".into(),
            status_line: "Ready".into(),
            mode: InputMode::Normal,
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
            "  project: {}  |  uptime: {}s  |  {}",
            app.project_path, app.uptime_secs, app.status_line
        )),
    ]))
    .block(Block::default().borders(Borders::ALL).title("Adaptive Workspace"));
    frame.render_widget(header, chunks[0]);

    // Main body: left sidebar (plugins + processes) | right output pane
    let body = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(34), Constraint::Percentage(66)])
        .split(chunks[1]);

    let left = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(65), Constraint::Percentage(35)])
        .split(body[0]);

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
    let plugins_widget = List::new(plugin_items)
        .block(Block::default().borders(Borders::ALL).title("Plugins (j/k, r reload, u rollback)"));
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
    let procs_widget = List::new(proc_items)
        .block(Block::default().borders(Borders::ALL).title("Processes"));
    frame.render_widget(procs_widget, left[1]);

    let output_widget = Paragraph::new(app.output.as_str())
        .wrap(Wrap { trim: false })
        .block(Block::default().borders(Borders::ALL).title("Output / Memory"));
    frame.render_widget(output_widget, body[1]);

    // Footer / command input bar
    let footer_text = match app.mode {
        InputMode::Normal => {
            "Keys: [j/k] select  [r] reload  [u] rollback  [c] compact  [:] run cmd  [/] search  [R] refresh  [q] quit"
                .to_string()
        }
        InputMode::Command => format!(":{} (Enter to run, Esc to cancel)", app.input_buf),
        InputMode::Search => format!("/{} (Enter to search memory, Esc to cancel)", app.input_buf),
    };
    let footer_style = match app.mode {
        InputMode::Normal => Style::default().fg(Color::DarkGray),
        InputMode::Command => Style::default().fg(Color::Green),
        InputMode::Search => Style::default().fg(Color::Cyan),
    };
    let footer = Paragraph::new(footer_text)
        .style(footer_style)
        .block(Block::default().borders(Borders::ALL));
    frame.render_widget(footer, chunks[2]);
}

async fn refresh_state(socket: &Path, app: &mut AppState) {
    if let Ok(status) = call_daemon(socket, "daemon.status", json!({})).await {
        app.uptime_secs = status
            .get("uptime_secs")
            .and_then(Value::as_u64)
            .unwrap_or(0);
    }

    if let Ok(list) = call_daemon(
        socket,
        "plugin.list",
        json!({ "path": app.project_path }),
    )
    .await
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

    if let Ok(procs) = call_daemon(
        socket,
        "process.list",
        json!({ "path": app.project_path }),
    )
    .await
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
    refresh_state(&socket, &mut app).await;

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let run_res = run_loop(&mut terminal, &socket, &mut app).await;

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
    loop {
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

        match app.mode {
            InputMode::Normal => match key.code {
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
                                let args: Value = parts
                                    .next()
                                    .and_then(|s| serde_json::from_str(s).ok())
                                    .unwrap_or_else(|| json!({}));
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
                            InputMode::Normal => {}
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
}
