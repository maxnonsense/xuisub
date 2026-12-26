use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Style, Stylize},
    text::{Line, Span},
    widgets::{Block, List, ListItem, ListState, Paragraph, Wrap},
};

use super::{
    app::{App, Form, MENU, MenuItem, Purpose, Screen},
    qr::Qr,
};

use xuisub::MAIN;

/// Unavailable servers listed before the rest is summed up.
const MAX_PROBLEMS: usize = 6;

pub fn draw(frame: &mut Frame, app: &App) {
    let status = status_lines(app);
    let status_height = match app.screen {
        Screen::Result { qr: Some(_), .. } => 0, // the code needs the space
        _ => status.len() as u16 + 2,
    };
    let [status_area, body, help] = Layout::vertical([
        Constraint::Length(status_height),
        Constraint::Min(5),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    frame.render_widget(
        Paragraph::new(status).block(Block::bordered().title(" Servers ")),
        status_area,
    );
    draw_screen(frame, app, body);
    frame.render_widget(Line::from(help_text(app)).dim(), help);
}

fn status_lines(app: &App) -> Vec<Line<'_>> {
    if app.checking {
        return vec!["Checking servers...".yellow().into()];
    }
    let problems: Vec<_> = app
        .statuses
        .iter()
        .filter_map(|s| s.problem.as_ref().map(|p| (&s.name, p)))
        .collect();
    let total = app.statuses.len();
    if problems.is_empty() {
        return vec![format!("All {total} servers available").green().into()];
    }
    let mut lines = vec![
        format!("{} of {total} servers unavailable", problems.len())
            .red()
            .bold()
            .into(),
    ];
    lines.extend(problems.iter().take(MAX_PROBLEMS).map(|(name, problem)| {
        Line::from(vec![
            Span::from(name.as_str()).bold(),
            format!(": {problem}").into(),
        ])
    }));
    if problems.len() > MAX_PROBLEMS {
        lines.push(format!("...and {} more", problems.len() - MAX_PROBLEMS).into());
    }
    lines
}

fn draw_screen(frame: &mut Frame, app: &App, area: Rect) {
    match &app.screen {
        Screen::Menu { selected } => {
            let items = MENU.map(|item| match item {
                MenuItem::Add => ListItem::new("Add client"),
                MenuItem::Link => ListItem::new("Add subscription for existing client"),
                MenuItem::Edit => ListItem::new("Edit client (not implemented yet)".dim()),
                MenuItem::Delete => ListItem::new("Delete client"),
                MenuItem::Quit => ListItem::new("Quit"),
            });
            draw_list(frame, area, " Menu ".into(), items.into(), *selected);
        }
        Screen::Group { selected } => {
            let groups = app.manager.groups().iter();
            let items = groups
                .map(|(name, servers)| {
                    let servers = format!("  {}", servers.join(", ")).dim();
                    ListItem::new(Line::from(vec![name.as_str().into(), servers]))
                })
                .collect();
            draw_list(frame, area, " Subscription group ".into(), items, *selected);
        }
        Screen::Form(form) => draw_form(frame, area, form),
        Screen::Server { selected } => {
            let names = app.manager.server_names();
            let items = names
                .map(|name| {
                    let mut spans = vec![name.into()];
                    if app.groups_with(name).is_empty() {
                        spans.push("  not in any group".dim());
                    }
                    let mut statuses = app.statuses.iter();
                    if statuses.any(|s| s.name == name && s.problem.is_some()) {
                        spans.push("  unavailable".red());
                    }
                    ListItem::new(Line::from(spans))
                })
                .collect();
            draw_list(frame, area, " Client's server ".into(), items, *selected);
        }
        Screen::LinkGroup {
            client,
            server,
            selected,
            ..
        } => {
            let groups = app.groups_with(server).into_iter();
            let items = groups
                .map(|name| {
                    let servers = format!("  {}", app.manager.groups()[name].join(", "));
                    ListItem::new(Line::from(vec![name.into(), servers.dim()]))
                })
                .collect();
            let title = format!(" Subscription group for {} ", client.email);
            draw_list(frame, area, title, items, *selected);
        }
        Screen::ConfirmAdd { plan, yes, .. } => {
            let mut lines = vec![
                field("Email", &plan.email),
                field("Name", &plan.client.name),
                field("Group", &plan.client.group),
                field("Servers", &plan.servers.join(", ")),
                Line::default(),
                buttons(*yes),
            ];
            let mut title = " Create this client? ";
            if !plan.existing.is_empty() {
                title = " Create this subscription? ";
                let missing = plan.servers.iter().filter(|s| !plan.existing.contains(s));
                let create_on: Vec<_> = std::iter::once(MAIN)
                    .chain(missing.map(String::as_str))
                    .collect();
                let details = [
                    field("Already on", &plan.existing.join(", ")),
                    field("Will be created on", &create_on.join(", ")),
                ];
                lines.splice(4..4, details);
            }
            draw_text(frame, area, title, Style::new(), lines);
        }
        Screen::Clients(list) => {
            let visible = list.visible();
            let filter = match (list.filtering, list.filter.as_str()) {
                (true, filter) => format!(" /{filter}_ "),
                (false, "") => String::new(),
                (false, filter) => format!(" /{filter} "),
            };
            let action = match &list.purpose {
                Purpose::Delete => "Delete client".into(),
                Purpose::Link(server) => format!("Client on {server}"),
            };
            let title = format!(
                " {action} ({}/{}) {filter}",
                visible.len(),
                list.clients.len(),
            );
            let items = visible
                .iter()
                .map(|c| {
                    let mut spans = vec![c.email.as_str().into(), "  ".into()];
                    spans.push(c.comment.as_str().dim());
                    if !c.enable {
                        spans.push("  [disabled]".yellow());
                    }
                    ListItem::new(Line::from(spans))
                })
                .collect();
            draw_list(frame, area, title, items, list.selected);
        }
        Screen::ConfirmDelete { client, yes, .. } => {
            let lines = vec![
                field("Email", &client.email),
                field("Name", &client.comment),
                Line::default(),
                "It will be deleted from main and from all configured servers.".into(),
                Line::default(),
                buttons(*yes),
            ];
            let style = Style::new().red();
            draw_text(frame, area, " Delete this client? ", style, lines);
        }
        Screen::Busy { label, .. } => {
            let lines = vec![format!("{label}...").yellow().into()];
            draw_text(frame, area, " Please wait ", Style::new(), lines);
        }
        Screen::Result {
            ok,
            title,
            lines,
            qr,
            ..
        } => {
            let style = if *ok {
                Style::new().green()
            } else {
                Style::new().red()
            };
            let lines: Vec<_> = lines.iter().map(|l| Line::from(l.as_str())).collect();
            let title = format!(" {title} ");
            match qr {
                Some(qr) => draw_with_qr(frame, area, &title, style, lines, qr),
                None => draw_text(frame, area, &title, style, lines),
            }
        }
    }
}

/// Puts the code below the text, or beside it if the terminal is too low. A code
/// that fits neither way is left out, since a cropped one can't be scanned.
fn draw_with_qr(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    border: Style,
    mut lines: Vec<Line>,
    qr: &Qr,
) {
    const MIN_TEXT_WIDTH: u16 = 24;
    let block = Block::bordered().title(title).border_style(border);
    let inner = block.inner(area);
    let text = |lines| Paragraph::new(lines).wrap(Wrap { trim: false });
    let text_height = text(lines.clone()).line_count(inner.width) as u16;

    let (text_area, qr_area) =
        if inner.width >= qr.width() && inner.height > text_height + qr.height() {
            let [top, _, bottom] = Layout::vertical([
                Constraint::Length(text_height),
                Constraint::Length(1),
                Constraint::Length(qr.height()),
            ])
            .areas(inner);
            (top, Some(bottom))
        } else if inner.height >= qr.height() && inner.width > MIN_TEXT_WIDTH + qr.width() {
            let [left, _, right] = Layout::horizontal([
                Constraint::Min(MIN_TEXT_WIDTH),
                Constraint::Length(1),
                Constraint::Length(qr.width()),
            ])
            .areas(inner);
            (left, Some(right))
        } else {
            lines.push(Line::default());
            lines.push("Enlarge the terminal to see the QR code.".yellow().into());
            (inner, None)
        };
    frame.render_widget(block, area);
    frame.render_widget(text(lines), text_area);
    if let Some(area) = qr_area {
        let area = Rect {
            width: qr.width(),
            height: qr.height(),
            ..area
        };
        frame.render_widget(qr.text(), area);
    }
}

fn draw_list(frame: &mut Frame, area: Rect, title: String, items: Vec<ListItem>, selected: usize) {
    let list = List::new(items)
        .block(Block::bordered().title(title))
        .highlight_symbol("> ")
        .highlight_style(Style::new().bold().reversed());
    let mut state = ListState::default().with_selected(Some(selected));
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_text(frame: &mut Frame, area: Rect, title: &str, border: Style, lines: Vec<Line>) {
    let block = Block::bordered().title(title).border_style(border);
    let text = Paragraph::new(lines).wrap(Wrap { trim: false });
    frame.render_widget(text.block(block), area);
}

fn draw_form(frame: &mut Frame, area: Rect, form: &Form) {
    let input = |label: &str, value: &str, active: bool| {
        let line = format!("{label}: {value}{}", if active { "_" } else { "" });
        if active {
            Line::from(line).bold()
        } else {
            Line::from(line)
        }
    };
    let mut lines = vec![
        input("Tag ", &form.tag, !form.on_name),
        input("Name", &form.name, form.on_name),
        Line::default(),
        "The tag becomes the email prefix, the name is saved as comment."
            .dim()
            .into(),
    ];
    if let Some(error) = &form.error {
        lines.push(error.as_str().red().into());
    }
    let title = format!(" New client in {} ", form.group);
    draw_text(frame, area, &title, Style::new(), lines);
}

fn field<'a>(label: &'a str, value: &str) -> Line<'a> {
    Line::from(vec![format!("{label}: ").dim(), value.to_owned().into()])
}

fn buttons(yes: bool) -> Line<'static> {
    let button = |label: &'static str, active| {
        if active {
            label.bold().reversed()
        } else {
            label.into()
        }
    };
    Line::from(vec![
        button(" Yes ", yes),
        "  ".into(),
        button(" No ", !yes),
    ])
}

fn help_text(app: &App) -> &'static str {
    match &app.screen {
        Screen::Menu { .. } => " j/k select  l/Enter open  r re-check servers  q quit",
        Screen::Group { .. } | Screen::Server { .. } | Screen::LinkGroup { .. } => {
            " j/k select  l/Enter next  h/Esc back"
        }
        Screen::Form(_) => " Tab switch field  Enter next  Esc back",
        Screen::ConfirmAdd { .. } | Screen::ConfirmDelete { .. } => {
            " y yes  n/Esc no  h/l switch  Enter choose"
        }
        Screen::Clients(list) if list.filtering => {
            " Type to filter  Up/Down select  Enter apply  Esc clear"
        }
        Screen::Clients(_) => {
            " j/k select  g/G first/last  Ctrl+D/U page  / filter  l/Enter choose  h/Esc back"
        }
        Screen::Busy { writing: true, .. } => " Quitting is disabled until this finishes",
        Screen::Busy { .. } => " Ctrl+C quit",
        Screen::Result { .. } => " Enter continue",
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyCode, style::Color};
    use xuisub::{AddReport, ServerStatus};

    use super::super::app::{
        Message, Task,
        tests::{app, client, fill_form, press, type_text},
    };
    use super::*;

    fn render(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        terminal.backend().to_string()
    }

    #[test]
    fn shows_unavailable_servers_above_menu() {
        let mut app = app();
        app.on_message(Message::Checked(vec![
            ServerStatus {
                name: "main".into(),
                problem: None,
            },
            ServerStatus {
                name: "nl1".into(),
                problem: Some("timed out".into()),
            },
        ]));
        let screen = render(&app);
        assert!(screen.contains("1 of 2 servers unavailable"), "{screen}");
        assert!(screen.contains("nl1: timed out"), "{screen}");
        assert!(screen.contains("> Add client"), "{screen}");
    }

    #[test]
    fn confirmation_shows_all_details() {
        let mut app = app();
        fill_form(&mut app);
        let screen = render(&app);
        for text in [
            "Email: alex-",
            "Name: Alex K",
            "Group: minimal",
            "Servers: de1",
        ] {
            assert!(screen.contains(text), "{screen}");
        }
    }

    /// Reads the QR code back from the rendered screen, by cell colors.
    fn scan(app: &App, width: u16, height: u16) -> Option<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        const SCALE: usize = 4;
        let (w, h) = (width as usize * SCALE, height as usize * 2 * SCALE);
        let mut image = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| {
            let (x, y) = (x / SCALE, y / SCALE);
            let cell = &buffer[(x as u16, (y / 2) as u16)];
            let filled = match cell.symbol() {
                "█" => true,
                "▀" => y % 2 == 0,
                "▄" => y % 2 == 1,
                _ => false,
            };
            let white = cell.bg == Color::Indexed(231) && !filled;
            if white { 255 } else { 0 }
        });
        let grids = image.detect_grids();
        grids.first().map(|grid| grid.decode().unwrap().1)
    }

    #[test]
    fn new_subscription_can_be_scanned() {
        let mut app = app();
        fill_form(&mut app);
        let Some(Task::Add(plan)) = press(&mut app, KeyCode::Enter) else {
            panic!("{:?}", app.screen)
        };
        let url = "https://main.example.com:2096/some-long-path/g8o0mhty5exg5b9x";
        let report = AddReport {
            email: plan.email.clone(),
            subscription_url: url.into(),
            servers: plan.servers.clone(),
        };
        app.on_message(Message::Added(plan, Ok(report)));
        assert_eq!(scan(&app, 80, 24).as_deref(), Some(url)); // beside the text
        assert_eq!(scan(&app, 60, 40).as_deref(), Some(url)); // below the text
        assert_eq!(scan(&app, 80, 15), None);
        let mut small = Terminal::new(TestBackend::new(80, 15)).unwrap();
        small.draw(|frame| draw(frame, &app)).unwrap();
        assert!(small.backend().to_string().contains("Enlarge the terminal"));
    }

    #[test]
    fn client_list_is_filtered() {
        let mut app = app();
        let clients = vec![client("ann-1", "Ann"), client("bob-1", "Bob")];
        app.on_message(Message::Listed(Ok(clients)));
        type_text(&mut app, "/bo");
        let screen = render(&app);
        assert!(
            screen.contains("(1/2)") && screen.contains("> bob-1"),
            "{screen}"
        );
        assert!(!screen.contains("ann-1"), "{screen}");
        press(&mut app, KeyCode::Enter); // ends filtering
        press(&mut app, KeyCode::Enter);
        assert!(render(&app).contains("Delete this client?"));
    }
}
