//! All TUI rendering. Visual language loosely mirrors the webapp: dark
//! background, cyan accents, status-colored badges.

use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, List, ListItem, Paragraph, Row, Table, Tabs, Wrap,
};
use ratatui::Frame;

use crate::api::BridgeMessage;
use crate::config::SettingSource;

use super::{App, BridgeField, Tab, SORT_FIELDS, STATUS_FILTERS};

const ACCENT: Color = Color::Cyan;
const DIM: Color = Color::DarkGray;

fn status_color(status: &str) -> Color {
    match status {
        "relayed" => Color::Green,
        "verified" | "relaying" => Color::LightGreen,
        "finalized" | "verifying" => Color::Yellow,
        "detected" | "finalizing" => Color::LightBlue,
        s if s.ends_with("_failed") => Color::Red,
        _ => Color::Gray,
    }
}

fn short(s: &str, n: usize) -> String {
    let characters: Vec<char> = s.chars().collect();
    if characters.len() <= n {
        s.to_string()
    } else if n > 11 {
        let head: String = characters[..n - 7].iter().collect();
        let tail: String = characters[characters.len() - 6..].iter().collect();
        format!("{head}…{tail}")
    } else {
        let head: String = characters[..n.saturating_sub(1)].iter().collect();
        format!("{head}…")
    }
}

fn fmt_duration(d: std::time::Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    }
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // tabs + status line
            Constraint::Min(5),    // body
            Constraint::Length(1), // footer
        ])
        .split(f.area());

    draw_header(f, app, chunks[0]);
    match app.tab {
        Tab::Bridge => draw_bridge(f, app, chunks[1]),
        Tab::Pipeline => draw_pipeline(f, app, chunks[1]),
        Tab::Explorer => draw_explorer(f, app, chunks[1]),
        Tab::Config => draw_config(f, app, chunks[1]),
    }
    draw_footer(f, app, chunks[2]);

    if app.detail.is_some() {
        draw_detail_popup(f, app);
    } else if app.confirming {
        draw_confirmation_popup(f, app);
    }
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(52), Constraint::Min(10)])
        .split(area);

    let titles: Vec<Line> = [Tab::Bridge, Tab::Pipeline, Tab::Explorer, Tab::Config]
        .iter()
        .enumerate()
        .map(|(i, t)| Line::from(format!(" {} {} ", i + 1, t.title())))
        .collect();
    let selected = match app.tab {
        Tab::Bridge => 0,
        Tab::Pipeline => 1,
        Tab::Explorer => 2,
        Tab::Config => 3,
    };
    let tabs = Tabs::new(titles)
        .select(selected)
        .style(Style::default().fg(DIM))
        .highlight_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
        .divider("│");
    f.render_widget(tabs, cols[0]);

    let mut spans = vec![Span::styled(
        "ASI BRIDGE ",
        Style::default().fg(ACCENT).bold(),
    )];
    let s = &app.status;
    spans.push(Span::styled(
        format!(
            "in-flight {}  relayed {}  proofs {}  loaded {}",
            s.messages.total,
            s.relayed.total,
            s.proofs.total,
            app.messages.len()
        ),
        Style::default().fg(Color::Gray),
    ));
    if let Some(err) = &app.api_error {
        spans.push(Span::styled(
            format!("  API ERROR: {}", short(err, 40)),
            Style::default().fg(Color::Red),
        ));
    } else if let Some(t) = app.last_refresh {
        spans.push(Span::styled(
            format!(
                "  updated {}",
                t.with_timezone(&chrono::Local).format("%H:%M:%S")
            ),
            Style::default().fg(DIM),
        ));
    }
    f.render_widget(
        Paragraph::new(Line::from(spans)).alignment(Alignment::Right),
        cols[1],
    );
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let hints = if app.confirming {
        "y confirm and submit  n/esc cancel"
    } else if app.force_quit_armed {
        "transaction may already be submitted  Ctrl-C again forces exit"
    } else {
        match app.tab {
        Tab::Bridge => "↑/↓ field  ←/→ chain  space swap  enter next/submit  tab view  r refresh  m more  q quit",
        Tab::Pipeline => "←/→ column  ↑/↓ select  enter details  tab view  r refresh  m more  q quit",
        Tab::Explorer => {
            if app.search_mode {
                "type to search  enter/esc done"
            } else {
                "↑/↓ select  enter details  / search  f filter  s sort  o order  m more  tab view  q quit"
            }
        }
        Tab::Config => {
            if app.config_editing {
                "type value  enter accept  esc cancel"
            } else {
                "↑/↓ field  enter edit  s save  v show/hide keys  tab view  q quit"
            }
        }
        }
    };
    f.render_widget(Paragraph::new(hints).style(Style::default().fg(DIM)), area);
}

// --- Config view ---------------------------------------------------------

fn draw_config(f: &mut Frame, app: &App, area: Rect) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(4),
            Constraint::Min(5),
            Constraint::Length(4),
        ])
        .split(area);
    let path = crate::config::config_file_path()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "unavailable (HOME/XDG_CONFIG_HOME is not set)".to_string());
    f.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled("file       ", Style::default().fg(DIM)),
                Span::raw(path),
            ]),
            Line::from(Span::styled(
                "Effective values are preloaded; environment variables override the file.",
                Style::default().fg(DIM),
            )),
        ])
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Configuration ")
                .border_style(Style::default().fg(ACCENT)),
        ),
        rows[0],
    );

    let visible = rows[1].height.saturating_sub(2) as usize;
    let start = app
        .config_selected
        .saturating_sub(visible.saturating_sub(1));
    let items: Vec<ListItem> = app
        .config_items
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .map(|(index, item)| {
            let selected = index == app.config_selected;
            let mut value = if item.secret && !app.config_show_secrets {
                if item.value.is_empty() {
                    "(not set)".to_string()
                } else {
                    "••••••••••••••••".to_string()
                }
            } else if item.value.is_empty() {
                "(not set)".to_string()
            } else {
                item.value.clone()
            };
            if selected && app.config_editing {
                value.push('▏');
            }
            let style = if selected {
                Style::default().fg(Color::Black).bg(ACCENT)
            } else {
                Style::default()
            };
            let source_style = if selected {
                style
            } else if item.source == SettingSource::Environment {
                Style::default().fg(Color::Yellow)
            } else {
                Style::default().fg(DIM)
            };
            let dirty = if item.dirty { "*" } else { " " };
            let read_only = if item.source == SettingSource::Environment {
                " lock"
            } else {
                ""
            };
            ListItem::new(Line::from(vec![
                Span::styled(format!("{dirty}{:<19}", item.label), style),
                Span::styled(
                    format!(" {:<34}", item.key),
                    if selected {
                        style
                    } else {
                        Style::default().fg(DIM)
                    },
                ),
                Span::styled(
                    format!(" [{:<7}{read_only}]", item.source.as_str()),
                    source_style,
                ),
                Span::styled(format!(" {value}"), style),
            ]))
        })
        .collect();
    f.render_widget(
        List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Values ")
                .border_style(Style::default().fg(DIM)),
        ),
        rows[1],
    );

    let message = app.config_message.as_deref().unwrap_or(
        "* marks unsaved changes. Environment values are read-only. Press s to save and reload immediately.",
    );
    let color = if message.starts_with("save failed") {
        Color::Red
    } else {
        Color::Gray
    };
    f.render_widget(
        Paragraph::new(message)
            .style(Style::default().fg(color))
            .wrap(Wrap { trim: true })
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Status ")
                    .border_style(Style::default().fg(DIM)),
            ),
        rows[2],
    );
}

// --- Bridge view ---------------------------------------------------------

fn draw_bridge(f: &mut Frame, app: &App, area: Rect) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(42), Constraint::Min(40)])
        .split(area);

    draw_chain_list(f, app, cols[0]);

    let right = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // amount
            Constraint::Length(3), // recipient
            Constraint::Length(6), // route info
            Constraint::Length(3), // submit
            Constraint::Min(3),    // log
        ])
        .split(cols[1]);

    let focused = |field: BridgeField| {
        if app.field == field {
            Style::default().fg(ACCENT)
        } else {
            Style::default().fg(DIM)
        }
    };

    let amount_text = if app.amount.is_empty() && app.field != BridgeField::Amount {
        Span::styled("0.00000000", Style::default().fg(DIM))
    } else {
        Span::raw(format!(
            "{}{}",
            app.amount,
            if app.field == BridgeField::Amount {
                "▏"
            } else {
                ""
            }
        ))
    };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            amount_text,
            Span::styled("  ASI", Style::default().fg(Color::Gray)),
        ]))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Amount ")
                .border_style(focused(BridgeField::Amount)),
        ),
        right[0],
    );

    let rec_text = format!(
        "{}{}",
        app.recipient,
        if app.field == BridgeField::Recipient {
            "▏"
        } else {
            ""
        }
    );
    f.render_widget(
        Paragraph::new(rec_text).block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(
                    " Recipient on {} ",
                    app.cfg.chains[app.dst_idx].label
                ))
                .border_style(focused(BridgeField::Recipient)),
        ),
        right[1],
    );

    let src = &app.cfg.chains[app.src_idx];
    let dst = &app.cfg.chains[app.dst_idx];
    let amount_or_error = |value: &Option<String>, suffix: String, fallback: String| match value {
        Some(value)
            if value
                .chars()
                .all(|character| character.is_ascii_digit() || character == '.') =>
        {
            format!("{value}{suffix}")
        }
        Some(error) => error.clone(),
        None => fallback,
    };
    let mut info = vec![
        Line::from(vec![
            Span::styled("route     ", Style::default().fg(DIM)),
            Span::styled(src.label, Style::default().fg(ACCENT).bold()),
            Span::raw(" → "),
            Span::styled(dst.label, Style::default().fg(ACCENT).bold()),
        ]),
        Line::from(vec![
            Span::styled("balance   ", Style::default().fg(DIM)),
            Span::raw(amount_or_error(
                &app.src_balance,
                format!(" ASI on {}", src.label),
                format!("n/a on {}", src.label),
            )),
        ]),
        Line::from(vec![
            Span::styled("liquidity ", Style::default().fg(DIM)),
            Span::raw(amount_or_error(
                &app.dest_liq,
                format!(" ASI locked on {} (max receivable)", dst.label),
                format!("unknown on {}", dst.label),
            )),
        ]),
    ];
    if !src.can_send {
        info.push(Line::from(Span::styled(
            format!(
                "⚠ sending from {} requires the webapp (wallet extension)",
                src.label
            ),
            Style::default().fg(Color::Yellow),
        )));
    } else if let Err(error) = crate::bridge_op::validate_source_config(&app.cfg, src) {
        info.push(Line::from(Span::styled(
            format!("⚠ {}", short(&error.to_string(), 90)),
            Style::default().fg(Color::Yellow),
        )));
    }
    if let Some(t) = &app.tracking_hash {
        info.push(Line::from(vec![
            Span::styled("tracking  ", Style::default().fg(DIM)),
            Span::styled(t.clone(), Style::default().fg(Color::Green)),
        ]));
    }
    f.render_widget(
        Paragraph::new(info).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Route ")
                .border_style(Style::default().fg(DIM)),
        ),
        right[2],
    );

    let submit_label = if app.submitting {
        "⏳ bridging… (watch the log)"
    } else {
        "⏎  BRIDGE"
    };
    let submit_style = if app.submitting {
        Style::default().fg(Color::Yellow)
    } else if app.field == BridgeField::Submit && app.can_submit() {
        Style::default().fg(Color::Black).bg(ACCENT).bold()
    } else if app.field == BridgeField::Submit {
        Style::default().fg(ACCENT)
    } else {
        Style::default().fg(Color::Gray)
    };
    f.render_widget(
        Paragraph::new(submit_label)
            .alignment(Alignment::Center)
            .style(submit_style)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(focused(BridgeField::Submit)),
            ),
        right[3],
    );

    let log_h = right[4].height.saturating_sub(2) as usize;
    let items: Vec<ListItem> = app
        .log
        .iter()
        .rev()
        .take(log_h)
        .rev()
        .map(|l| {
            let style = if l.contains('✘') {
                Style::default().fg(Color::Red)
            } else if l.contains('✔') {
                Style::default().fg(Color::Green)
            } else {
                Style::default().fg(Color::Gray)
            };
            ListItem::new(Line::from(Span::styled(l.clone(), style)))
        })
        .collect();
    f.render_widget(
        List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Log ")
                .border_style(Style::default().fg(DIM)),
        ),
        right[4],
    );
}

fn draw_chain_list(f: &mut Frame, app: &App, area: Rect) {
    let mut items: Vec<ListItem> = Vec::new();
    for (i, c) in app.cfg.chains.iter().enumerate() {
        let is_src = i == app.src_idx;
        let is_dst = i == app.dst_idx;
        let marker = if is_src {
            Span::styled(" SRC ", Style::default().fg(Color::Black).bg(ACCENT).bold())
        } else if is_dst {
            Span::styled(
                " DST ",
                Style::default().fg(Color::Black).bg(Color::Magenta).bold(),
            )
        } else {
            Span::raw("     ")
        };
        let name_style = if is_src || is_dst {
            Style::default().fg(Color::White).bold()
        } else {
            Style::default().fg(Color::Gray)
        };
        let sendable = if c.can_send { "" } else { "  (view only src)" };
        items.push(ListItem::new(Line::from(vec![
            marker,
            Span::raw(" "),
            Span::styled(format!("{:<16}", c.label), name_style),
            Span::styled(format!("#{:<9}", c.route_id), Style::default().fg(DIM)),
            Span::styled(sendable, Style::default().fg(DIM)),
        ])));
    }
    let title = match app.field {
        BridgeField::SourceChain => " Chains — ←/→ picks SOURCE ",
        BridgeField::DestChain => " Chains — ←/→ picks DESTINATION ",
        _ => " Chains ",
    };
    let border = if matches!(app.field, BridgeField::SourceChain | BridgeField::DestChain) {
        Style::default().fg(ACCENT)
    } else {
        Style::default().fg(DIM)
    };
    f.render_widget(
        List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .title(title)
                .border_style(border),
        ),
        area,
    );
}

// --- Pipeline view --------------------------------------------------------

const PIPE_TITLES: [&str; 4] = ["Detected", "Finalized", "Verified", "Relayed"];

fn draw_pipeline(f: &mut Frame, app: &App, area: Rect) {
    let failed = app.failed_messages();
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(if failed.is_empty() {
            vec![Constraint::Min(5)]
        } else {
            vec![
                Constraint::Min(5),
                Constraint::Length((failed.len().min(4) + 2) as u16),
            ]
        })
        .split(area);

    let cols_area = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(25); 4])
        .split(rows[0]);

    let cols = app.pipeline_columns();
    for (i, col_msgs) in cols.iter().enumerate() {
        let selected_col = app.pipe_col == i;
        let border = if selected_col {
            Style::default().fg(ACCENT)
        } else {
            Style::default().fg(DIM)
        };
        let title = Line::from(vec![
            Span::styled(
                format!(" {} ", PIPE_TITLES[i]),
                Style::default()
                    .fg(status_color(PIPE_TITLES[i].to_lowercase().as_str()))
                    .bold(),
            ),
            Span::styled(format!("({}) ", col_msgs.len()), Style::default().fg(DIM)),
        ]);
        // each card is 3 lines
        let card_h = 3usize;
        let visible = (cols_area[i].height.saturating_sub(2) as usize / card_h).max(1);
        let sel = if selected_col {
            app.pipe_sel.min(col_msgs.len().saturating_sub(1))
        } else {
            0
        };
        let start = sel.saturating_sub(visible.saturating_sub(1));
        let items: Vec<ListItem> = col_msgs
            .iter()
            .enumerate()
            .skip(start)
            .take(visible)
            .map(|(j, m)| pipeline_card(app, m, selected_col && j == sel))
            .collect();
        f.render_widget(
            List::new(items).block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(title)
                    .border_style(border),
            ),
            cols_area[i],
        );
    }

    if !failed.is_empty() {
        let items: Vec<ListItem> = failed
            .iter()
            .take(4)
            .map(|m| {
                let err = m.last_error.clone().unwrap_or_default();
                ListItem::new(Line::from(vec![
                    Span::styled(
                        format!("{} ", m.effective_status()),
                        Style::default().fg(Color::Red).bold(),
                    ),
                    Span::raw(format!(
                        "{} → {}  {}  ",
                        app.cfg.chain_name(&m.source_chain),
                        app.cfg.chain_name(&m.destination_chain),
                        m.amount_display(&app.cfg)
                    )),
                    Span::styled(short(&err, 60), Style::default().fg(DIM)),
                ]))
            })
            .collect();
        f.render_widget(
            List::new(items).block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(format!(" Failed ({}) ", failed.len()))
                    .border_style(Style::default().fg(Color::Red)),
            ),
            rows[1],
        );
    }
}

fn pipeline_card<'a>(app: &App, m: &BridgeMessage, selected: bool) -> ListItem<'a> {
    let base = if selected {
        Style::default().bg(Color::Rgb(30, 45, 55))
    } else {
        Style::default()
    };
    let dur = m
        .relay_duration()
        .filter(|_| m.relayed)
        .map(|d| format!("  ⏱{}", fmt_duration(d)))
        .unwrap_or_default();
    let time = m
        .timestamp()
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default();
    let retries = if m.retry_count > 0 {
        format!("  ↻{}", m.retry_count)
    } else {
        String::new()
    };
    let lines = vec![
        Line::from(vec![
            Span::styled(
                format!(
                    "{} → {}",
                    app.cfg.chain_name(&m.source_chain),
                    app.cfg.chain_name(&m.destination_chain)
                ),
                base.fg(Color::White).bold(),
            ),
            Span::styled(format!("  {}", m.amount_display(&app.cfg)), base.fg(ACCENT)),
        ]),
        Line::from(Span::styled(
            format!(
                "tx {}  to {}",
                short(m.display_src_tx(), 16),
                short(m.recipient(), 14)
            ),
            base.fg(Color::Gray),
        )),
        Line::from(Span::styled(format!("{time}{dur}{retries}"), base.fg(DIM))),
    ];
    ListItem::new(lines).style(base)
}

// --- Explorer view --------------------------------------------------------

fn draw_explorer(f: &mut Frame, app: &mut App, area: Rect) {
    let rows_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(3)])
        .split(area);

    // filter bar
    let mut bar = vec![
        Span::styled("search: ", Style::default().fg(DIM)),
        Span::styled(
            if app.search.is_empty() && !app.search_mode {
                "(press /)".into()
            } else {
                format!("{}{}", app.search, if app.search_mode { "▏" } else { "" })
            },
            if app.search_mode {
                Style::default().fg(ACCENT)
            } else {
                Style::default().fg(Color::Gray)
            },
        ),
        Span::styled("   status: ", Style::default().fg(DIM)),
        Span::styled(
            STATUS_FILTERS[app.status_filter],
            Style::default().fg(status_color(STATUS_FILTERS[app.status_filter])),
        ),
        Span::styled("   sort: ", Style::default().fg(DIM)),
        Span::styled(
            format!(
                "{} {}",
                SORT_FIELDS[app.sort_field],
                if app.sort_desc { "↓" } else { "↑" }
            ),
            Style::default().fg(Color::Gray),
        ),
    ];
    let total = app.explorer_rows().len();
    let load_state = if app.loading_more {
        "loading…"
    } else if app.all_loaded {
        "all loaded"
    } else {
        "m: more"
    };
    bar.push(Span::styled(
        format!("   {total} rows ({load_state})"),
        Style::default().fg(DIM),
    ));
    f.render_widget(Paragraph::new(Line::from(bar)), rows_layout[0]);

    let msgs = app.explorer_rows();
    let rows: Vec<Row> = msgs
        .iter()
        .map(|m| {
            let time = m
                .timestamp()
                .map(|t| {
                    t.with_timezone(&chrono::Local)
                        .format("%m-%d %H:%M:%S")
                        .to_string()
                })
                .unwrap_or_default();
            let dur = m
                .relay_duration()
                .filter(|_| m.relayed)
                .map(|d| format!(" ⏱{}", fmt_duration(d)))
                .unwrap_or_default();
            let status = m.effective_status().to_string();
            Row::new(vec![
                Cell::from(format!("{time}{dur}")),
                Cell::from(app.cfg.chain_name(&m.source_chain)),
                Cell::from(app.cfg.chain_name(&m.destination_chain)),
                Cell::from(short(m.display_src_tx(), 18)),
                Cell::from(m.block_number()),
                Cell::from(m.amount_display(&app.cfg)),
                Cell::from(Span::styled(
                    status.clone(),
                    Style::default().fg(status_color(&status)),
                )),
                Cell::from(short(m.recipient(), 18)),
            ])
        })
        .collect();

    let header = Row::new(vec![
        "Time",
        "Source",
        "Dest",
        "TX Hash",
        "Block",
        "Amount",
        "Status",
        "Recipient",
    ])
    .style(Style::default().fg(ACCENT).bold())
    .bottom_margin(0);
    let table = Table::new(
        rows,
        [
            Constraint::Length(21),
            Constraint::Length(15),
            Constraint::Length(15),
            Constraint::Length(20),
            Constraint::Length(9),
            Constraint::Length(16),
            Constraint::Length(15),
            Constraint::Min(14),
        ],
    )
    .header(header)
    .row_highlight_style(
        Style::default()
            .bg(Color::Rgb(30, 45, 55))
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("▶ ")
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(DIM)),
    );

    match (app.table_state.selected(), msgs.len()) {
        (_, 0) => app.table_state.select(None),
        (None, _) => app.table_state.select(Some(0)),
        (Some(selected), len) if selected >= len => app.table_state.select(Some(len - 1)),
        _ => {}
    }
    f.render_stateful_widget(table, rows_layout[1], &mut app.table_state);
}

fn draw_confirmation_popup(f: &mut Frame, app: &App) {
    let area = centered_rect(72, 42, f.area());
    f.render_widget(Clear, area);
    let source = &app.cfg.chains[app.src_idx];
    let destination = &app.cfg.chains[app.dst_idx];
    let lines = vec![
        Line::from(Span::styled(
            "Review the irreversible on-chain transaction before signing.",
            Style::default().fg(Color::Yellow).bold(),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled("amount     ", Style::default().fg(DIM)),
            Span::styled(
                format!("{} ASI", app.amount.trim()),
                Style::default().fg(ACCENT).bold(),
            ),
        ]),
        Line::from(vec![
            Span::styled("route      ", Style::default().fg(DIM)),
            Span::raw(format!("{} → {}", source.label, destination.label)),
        ]),
        Line::from(vec![
            Span::styled("recipient  ", Style::default().fg(DIM)),
            Span::raw(app.recipient.trim()),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::styled("y", Style::default().fg(Color::Green).bold()),
            Span::raw(" confirm and submit    "),
            Span::styled("n / esc", Style::default().fg(Color::Red).bold()),
            Span::raw(" cancel"),
        ]),
    ];
    f.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Confirm bridge transaction ")
                .border_style(Style::default().fg(Color::Yellow)),
        ),
        area,
    );
}

// --- Detail popup ----------------------------------------------------------

fn draw_detail_popup(f: &mut Frame, app: &App) {
    let Some(m) = &app.detail else { return };
    let area = centered_rect(78, 70, f.area());
    f.render_widget(Clear, area);

    let field = |label: &str, value: String, color: Color| {
        Line::from(vec![
            Span::styled(format!("{label:<14}"), Style::default().fg(DIM)),
            Span::styled(value, Style::default().fg(color)),
        ])
    };
    let status = m.effective_status().to_string();
    let mut lines = vec![
        field("status", status.clone(), status_color(&status)),
        field(
            "route",
            format!(
                "{} → {}",
                app.cfg.chain_name(&m.source_chain),
                app.cfg.chain_name(&m.destination_chain)
            ),
            Color::White,
        ),
        field("amount", m.amount_display(&app.cfg), ACCENT),
        field("recipient", m.recipient().to_string(), Color::White),
    ];
    if !m.nonce().is_empty() {
        lines.push(field("nonce", m.nonce(), Color::Gray));
    }
    lines.push(field("tracking key", m.source_tx_hash.clone(), Color::Gray));
    let src_tx = m.display_src_tx().to_string();
    if src_tx != m.source_tx_hash {
        lines.push(field("src tx", src_tx.clone(), Color::Gray));
    }
    if let Some(c) = app.cfg.chain_by_route(&m.source_chain) {
        if let Some(url) = c.tx_url(&src_tx) {
            lines.push(field("src explorer", url, Color::Blue));
        }
    }
    if let Some(rt) = &m.relay_tx_hash {
        lines.push(field("dst tx", rt.clone(), Color::Gray));
        if let Some(c) = app.cfg.chain_by_route(&m.destination_chain) {
            if let Some(url) = c.tx_url(rt) {
                lines.push(field("dst explorer", url, Color::Blue));
            }
        }
    }
    if !m.block_number().is_empty() {
        lines.push(field("src block", m.block_number(), Color::Gray));
    }
    if let Some(pc) = m.proof_count {
        lines.push(field("proofs", pc.to_string(), Color::Gray));
    }
    if m.retry_count > 0 {
        lines.push(field("retries", m.retry_count.to_string(), Color::Yellow));
    }
    if let Some(e) = &m.last_error {
        lines.push(field("last error", e.clone(), Color::Red));
    }
    if let Some(t) = m.timestamp() {
        lines.push(field(
            "detected",
            t.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
            Color::Gray,
        ));
    }
    if m.relayed {
        if let Some(d) = m.relay_duration() {
            lines.push(field("lock→relayed", fmt_duration(d), Color::Green));
        }
    }

    f.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Transaction — esc to close ")
                .border_style(Style::default().fg(ACCENT)),
        ),
        area,
    );
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vert[1])[1]
}
