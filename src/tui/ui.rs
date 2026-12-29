use std::sync::atomic::Ordering;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Rect},
    style::{Style, Stylize},
    text::{Line, Span},
    widgets::{Block, List, ListItem, ListState, Paragraph, Wrap},
};

use super::{
    app::{App, ClientList, Form, MENU, MenuItem, Purpose, Screen},
    editor::Editor,
    qr::Qr,
};

use xuisub::{BulkOutcome, BulkPlan, BulkResult, BulkState, MAIN};

/// Unavailable servers listed before the rest is summed up.
const MAX_PROBLEMS: usize = 6;

pub fn draw(frame: &mut Frame, app: &App) {
    let status = status_lines(app);
    let status_height = match app.screen {
        // The code needs the space.
        Screen::Result { qr: Some(_), .. }
        | Screen::BulkResults { detail: true, .. }
        | Screen::ClientLink(_) => 0,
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
                MenuItem::BulkAdd => ListItem::new("Add clients in bulk"),
                MenuItem::Link => ListItem::new("Add subscription for existing client"),
                MenuItem::Bulk => ListItem::new("Add subscriptions in bulk"),
                MenuItem::Links => ListItem::new("Show links of existing clients"),
                MenuItem::Edit => ListItem::new("Edit client (not implemented yet)".dim()),
                MenuItem::Delete => ListItem::new("Delete client"),
                MenuItem::Quit => ListItem::new("Quit"),
            });
            draw_list(frame, area, " Menu ".into(), items.into(), *selected);
        }
        Screen::Group { selected, .. } => {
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
        Screen::NewClients {
            group,
            editor,
            note,
        } => draw_editor(frame, area, group, editor, note.as_deref()),
        Screen::Server { selected, .. } => {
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
            draw_list(
                frame,
                area,
                " Server of the existing clients ".into(),
                items,
                *selected,
            );
        }
        Screen::LinkGroup {
            clients,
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
            let title = match clients.as_slice() {
                [client] => format!(" Subscription group for {} ", client.email),
                _ => format!(" Subscription group for {} clients ", clients.len()),
            };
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
        Screen::ConfirmBulk {
            plan,
            yes,
            selected,
            ..
        } => draw_confirm_bulk(frame, area, plan, *yes, *selected),
        Screen::BulkResults {
            results,
            selected,
            detail,
            ..
        } => match results.get(*selected) {
            Some(result) if *detail => {
                let position = format!("{}/{}", selected + 1, results.len());
                draw_bulk_detail(frame, area, result, &position);
            }
            _ => draw_bulk_results(frame, area, results, *selected),
        },
        Screen::Clients(list) => {
            let visible = list.visible();
            let filter = match (list.filtering, list.filter.as_str()) {
                (true, filter) => format!(" /{filter}_ "),
                (false, "") => String::new(),
                (false, filter) => format!(" /{filter} "),
            };
            let action = match &list.purpose {
                Purpose::Delete => "Delete client".into(),
                Purpose::Links(_) => "Show link".into(),
                Purpose::Link(server) => format!("Client on {server}"),
                Purpose::Bulk(server) => {
                    format!("Clients on {server}: {} marked", list.marked.len())
                }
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
                    if matches!(list.purpose, Purpose::Bulk(_)) {
                        let marked = list.marked.contains(&c.email);
                        spans.insert(0, if marked { "[x] " } else { "[ ] " }.into());
                    }
                    spans.push(c.comment.as_str().dim());
                    if !c.enable {
                        spans.push("  [disabled]".yellow());
                    }
                    ListItem::new(Line::from(spans))
                })
                .collect();
            draw_list(frame, area, title, items, list.selected);
        }
        Screen::ClientLink(list) => draw_client_link(frame, area, list),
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
        Screen::Busy { label, stop, .. } => {
            let mut lines = vec![format!("{label}...").yellow().into()];
            if stop.as_ref().is_some_and(|s| s.load(Ordering::Relaxed)) {
                lines.push("Stopping after this client.".into());
            }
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

fn draw_confirm_bulk(frame: &mut Frame, area: Rect, plan: &BulkPlan, yes: bool, selected: usize) {
    let (mut ready, mut on_main, mut blocked) = (0, 0, 0);
    let items = plan
        .items
        .iter()
        .map(|item| {
            let state = match &item.state {
                BulkState::Ready(add) => {
                    ready += 1;
                    let missing = add.servers.iter().filter(|s| !add.existing.contains(s));
                    let create_on: Vec<_> = std::iter::once(MAIN)
                        .chain(missing.map(String::as_str))
                        .collect();
                    format!("create on {}", create_on.join(", ")).green()
                }
                BulkState::OnMain { .. } => {
                    on_main += 1;
                    "already on main".dim()
                }
                BulkState::Blocked { reason } => {
                    blocked += 1;
                    reason.as_str().red()
                }
            };
            let mut spans = vec![item.email.as_str().into(), "  ".into()];
            if !item.name.is_empty() {
                spans.extend([item.name.as_str().into(), "  ".into()]);
            }
            spans.push(state);
            ListItem::new(Line::from(spans))
        })
        .collect();
    let summary = vec![
        field(
            "Group",
            &format!("{} ({})", plan.group, plan.servers.join(", ")),
        ),
        Line::from(format!(
            "{ready} to create, {on_main} already on main, {blocked} can't be created"
        )),
        buttons(yes),
    ];
    let [top, bottom] = Layout::vertical([Constraint::Length(5), Constraint::Min(3)]).areas(area);
    draw_text(
        frame,
        top,
        " Create these subscriptions? ",
        Style::new(),
        summary,
    );
    draw_list(frame, bottom, " Clients ".into(), items, selected);
}

fn outcome_label(outcome: &BulkOutcome) -> Span<'static> {
    match outcome {
        BulkOutcome::Created { .. } => "created".green(),
        BulkOutcome::Existing { .. } => "existing".cyan(),
        BulkOutcome::Failed { .. } => "failed".red(),
        BulkOutcome::NotAttempted => "not attempted".yellow(),
    }
}

fn draw_bulk_results(frame: &mut Frame, area: Rect, results: &[BulkResult], selected: usize) {
    let items = results
        .iter()
        .map(|result| {
            let info = match &result.outcome {
                BulkOutcome::Failed { reason } => reason,
                outcome => outcome.url().unwrap_or_default(),
            };
            ListItem::new(Line::from(vec![
                result.email.as_str().into(),
                "  ".into(),
                outcome_label(&result.outcome),
                "  ".into(),
                info.dim(),
            ]))
        })
        .collect();
    let with_link = results.iter().filter(|r| r.outcome.url().is_some());
    let title = format!(
        " Subscriptions: {} of {} have a link ",
        with_link.count(),
        results.len()
    );
    draw_list(frame, area, title, items, selected);
}

fn draw_bulk_detail(frame: &mut Frame, area: Rect, result: &BulkResult, position: &str) {
    let mut lines = vec![
        field("Email", &result.email),
        field("Name", &result.name),
        Line::from(vec!["Status: ".dim(), outcome_label(&result.outcome)]),
        Line::default(),
    ];
    let title = format!(" Subscription {position} ");
    if let BulkOutcome::Failed { reason } = &result.outcome {
        lines.push(reason.as_str().into());
    }
    draw_link(frame, area, &title, lines, result.outcome.url());
}

fn draw_client_link(frame: &mut Frame, area: Rect, list: &ClientList) {
    let Some((client, url)) = list.selected_link() else {
        return;
    };
    let mut lines = vec![
        field("Email", &client.email),
        field("Name", &client.comment),
    ];
    if !client.enable {
        lines.push("This client is disabled.".yellow().into());
    }
    lines.push(Line::default());
    if url.is_none() {
        lines.push("No link: the client has no subscription ID.".into());
    }
    let title = format!(" Client {}/{} ", list.selected + 1, list.visible().len());
    draw_link(frame, area, &title, lines, url);
}

/// Text followed by the link, if there is one, and its QR code.
fn draw_link<'a>(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    mut lines: Vec<Line<'a>>,
    url: Option<&'a str>,
) {
    lines.extend(url.map(Line::from));
    match url.and_then(Qr::new) {
        Some(qr) => draw_with_qr(frame, area, title, Style::new(), lines, &qr),
        None => draw_text(frame, area, title, Style::new(), lines),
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

fn draw_editor(frame: &mut Frame, area: Rect, group: &str, editor: &Editor, note: Option<&str>) {
    let count = editor.lines().iter().filter(|l| !l.trim().is_empty());
    let title = format!(" New clients in {group}: {} ", count.count());
    let hint = match note {
        Some(note) => note.yellow(),
        None => "One client per line: tag, then an optional name. Paste works too.".dim(),
    };
    let [text_area, hint_area] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(2)]).areas(area);
    frame.render_widget(
        Paragraph::new(hint).wrap(Wrap { trim: false }),
        hint_area.inner(Margin::new(1, 0)),
    );

    let (row, column) = editor.cursor();
    let lines = editor.lines().iter().enumerate().map(|(i, line)| {
        if i != row {
            return Line::from(line.as_str());
        }
        let mut chars = line.chars();
        let before: String = chars.by_ref().take(column).collect();
        let at = chars.next().unwrap_or(' ').to_string();
        Line::from(vec![
            before.into(),
            at.reversed(),
            chars.collect::<String>().into(),
        ])
    });
    // Keeps the cursor line visible.
    let height = usize::from(text_area.height.saturating_sub(2));
    let hidden = (row + 1).saturating_sub(height);
    let lines: Vec<_> = lines.skip(hidden).take(height).collect();
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(title)),
        text_area,
    );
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
        Screen::NewClients { .. } => " Enter new line  Tab continue  Arrows move  Esc back",
        Screen::Form(_) => " Tab switch field  Enter next  Esc back",
        Screen::ConfirmAdd { .. } | Screen::ConfirmDelete { .. } => {
            " y yes  n/Esc no  h/l switch  Enter choose"
        }
        Screen::Clients(list) if list.filtering => {
            " Type to filter  Up/Down select  Enter apply  Esc clear"
        }
        Screen::ConfirmBulk { .. } => " y yes  n/Esc no  h/l switch  Enter choose  j/k scroll",
        Screen::BulkResults { detail: true, .. } | Screen::ClientLink(_) => {
            " j/k next/previous client  h/Esc back"
        }
        Screen::BulkResults { .. } => " j/k select  l/Enter link and QR code  h/Esc close",
        Screen::Clients(list) if matches!(list.purpose, Purpose::Bulk(_)) => {
            " Space mark  a mark all  j/k select  / filter  l/Enter continue  h/Esc back"
        }
        Screen::Clients(_) => {
            " j/k select  g/G first/last  Ctrl+D/U page  / filter  l/Enter choose  h/Esc back"
        }
        Screen::Busy { stop: Some(_), .. } => " Esc stop after the current client",
        Screen::Busy { writing: true, .. } => " Quitting is disabled until this finishes",
        Screen::Busy { .. } => " Ctrl+C quit",
        Screen::Result { .. } => " Enter continue",
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyCode, style::Color};
    use xuisub::{AddReport, BulkItem, ServerStatus, Subscription};

    use super::super::app::{
        Message, Task,
        tests::{app, client, fill_form, open_bulk, press, type_text},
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
    fn editor_scrolls_to_the_cursor() {
        let mut app = app();
        type_text(&mut app, "jll");
        let list: Vec<_> = (10..40).map(|i| format!("tag{i} Name")).collect();
        app.on_paste(&list.join("\n"));
        let screen = render(&app);
        assert!(screen.contains("New clients in private: 30"), "{screen}");
        assert!(
            screen.contains("tag39") && !screen.contains("tag10"),
            "{screen}"
        );
        press(&mut app, KeyCode::Tab);
        let screen = render(&app);
        assert!(screen.contains("30 to create"), "{screen}");
        assert!(
            screen.contains("Name  create on main, nl1, de1"),
            "{screen}"
        );
    }

    #[test]
    fn bulk_screens() {
        let mut app = app();
        open_bulk(
            &mut app,
            vec![client("ann-1", "Ann"), client("bob-1", "Bob")],
        );
        type_text(&mut app, " ");
        let screen = render(&app);
        assert!(screen.contains("1 marked (2/2)"), "{screen}");
        assert!(
            screen.contains("[x] ann-1") && screen.contains("[ ] bob-1"),
            "{screen}"
        );

        let item = |email: &str, state| BulkItem {
            email: email.into(),
            name: String::new(),
            state,
        };
        let blocked = BulkState::Blocked {
            reason: "some conflict".into(),
        };
        let on_main = BulkState::OnMain {
            sub_id: "sub".into(),
        };
        app.on_message(Message::BulkPlanned(Ok(BulkPlan {
            group: "private".into(),
            servers: vec!["nl1".into()],
            items: vec![item("ann-1", on_main), item("bob-1", blocked)],
        })));
        let screen = render(&app);
        for text in [
            "0 to create, 1 already on main, 1 can't be created",
            "ann-1  already on main",
            "bob-1  some conflict",
        ] {
            assert!(screen.contains(text), "{screen}");
        }

        let url = |n| format!("https://main.example.com:2096/sub/g8o0mhty5exg5b9{n}");
        let result = |email: &str, outcome| BulkResult {
            email: email.into(),
            name: String::new(),
            outcome,
        };
        app.on_message(Message::BulkAdded(Ok(vec![
            result("ann-1", BulkOutcome::Created { url: url(1) }),
            result("bob-1", BulkOutcome::Existing { url: url(2) }),
            result(
                "cat-1",
                BulkOutcome::Failed {
                    reason: "broken".into(),
                },
            ),
            result("dan-1", BulkOutcome::NotAttempted),
        ])));
        let screen = render(&app);
        assert!(screen.contains("2 of 4 have a link"), "{screen}");
        type_text(&mut app, "l");
        assert_eq!(scan(&app, 80, 24), Some(url(1)));
        type_text(&mut app, "j");
        assert_eq!(scan(&app, 80, 24), Some(url(2)));
        type_text(&mut app, "j");
        assert!(render(&app).contains("broken"));
        assert_eq!(scan(&app, 80, 24), None);
        type_text(&mut app, "h");
        assert!(render(&app).contains("> cat-1  failed"));
    }

    #[test]
    fn links_of_existing_clients() {
        let mut app = app();
        type_text(&mut app, "jjjj");
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Some(Task::ListLinks)
        ));
        let url = |n| format!("https://main.example.com:2096/sub/g8o0mhty5exg5b9{n}");
        let subscription = |email: &str, url| Subscription {
            client: client(email, "Name"),
            url,
        };
        let mut disabled = subscription("bob-2", Some(url(2)));
        disabled.client.enable = false;
        app.on_message(Message::LinksListed(Ok(vec![
            subscription("bob-3", None),
            disabled,
            subscription("bob-1", Some(url(1))),
            subscription("ann-1", Some(url(0))),
        ])));
        type_text(&mut app, "/bob");
        press(&mut app, KeyCode::Enter); // ends filtering
        type_text(&mut app, "l");
        assert_eq!(scan(&app, 80, 24), Some(url(1)));
        type_text(&mut app, "j");
        assert_eq!(scan(&app, 80, 24), Some(url(2)));
        assert!(render(&app).contains("disabled"));
        type_text(&mut app, "jj"); // stays on the last one
        let screen = render(&app);
        assert!(screen.contains("Client 3/3"), "{screen}");
        assert!(screen.contains("no subscription ID"), "{screen}");
        type_text(&mut app, "h");
        assert!(render(&app).contains("> bob-3"));
        type_text(&mut app, "h");
        assert!(render(&app).contains("> Add client"));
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
