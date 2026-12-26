//! Screen state and transitions, independent of the terminal.

use std::sync::Arc;

use super::qr::Qr;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use xuisub::{
    AddPlan, AddReport, Client, DeleteReport, Error, MAIN, Manager, NewClient, ServerStatus,
};

pub enum Task {
    Check,
    List,
    Add(AddPlan),
    Delete(Client),
}

pub enum Message {
    Checked(Vec<ServerStatus>),
    Listed(xuisub::Result<Vec<Client>>),
    Added(AddPlan, xuisub::Result<AddReport>),
    Deleted(DeleteReport),
    Crashed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItem {
    Add,
    Edit,
    Delete,
    Quit,
}

pub const MENU: [MenuItem; 4] = [
    MenuItem::Add,
    MenuItem::Edit,
    MenuItem::Delete,
    MenuItem::Quit,
];

#[derive(Debug, Default, Clone)]
pub struct Form {
    pub group: String,
    pub tag: String,
    pub name: String,
    pub on_name: bool,
    pub error: Option<String>,
}

#[derive(Debug)]
pub struct ClientList {
    pub clients: Vec<Client>,
    pub filter: String,
    /// Typing edits the filter instead of navigating.
    pub filtering: bool,
    pub selected: usize,
}

impl ClientList {
    pub fn visible(&self) -> Vec<&Client> {
        let needle = self.filter.to_lowercase();
        self.clients
            .iter()
            .filter(|c| {
                c.email.to_lowercase().contains(&needle)
                    || c.comment.to_lowercase().contains(&needle)
            })
            .collect()
    }

    fn navigate(&mut self, key: KeyCode) {
        let len = self.visible().len();
        move_selection(&mut self.selected, len, key);
    }
}

#[derive(Debug)]
pub enum Screen {
    Menu {
        selected: usize,
    },
    Group {
        selected: usize,
    },
    Form(Form),
    ConfirmAdd {
        plan: AddPlan,
        yes: bool,
    },
    Clients(ClientList),
    ConfirmDelete {
        client: Client,
        list: ClientList,
        yes: bool,
    },
    /// `writing` blocks quitting, which would skip a rollback.
    Busy {
        label: &'static str,
        writing: bool,
    },
    Result {
        ok: bool,
        title: &'static str,
        lines: Vec<String>,
        qr: Option<Qr>,
        next: Box<Screen>,
    },
}

pub struct App {
    pub manager: Arc<Manager>,
    pub screen: Screen,
    pub statuses: Vec<ServerStatus>,
    pub checking: bool,
    pub quit: bool,
}

/// Rows moved by Ctrl+D and Ctrl+U.
const PAGE: usize = 10;

const HOME: Screen = Screen::Menu { selected: 0 };

impl App {
    pub fn new(manager: Arc<Manager>) -> Self {
        Self {
            manager,
            screen: HOME,
            statuses: Vec::new(),
            checking: false,
            quit: false,
        }
    }

    pub fn check(&mut self) -> Task {
        self.checking = true;
        Task::Check
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Option<Task> {
        let mut code = key.code;
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            code = match code {
                KeyCode::Char('d') => KeyCode::PageDown,
                KeyCode::Char('u') => KeyCode::PageUp,
                KeyCode::Char('c') => {
                    self.quit |= !matches!(self.screen, Screen::Busy { writing: true, .. });
                    return None;
                }
                _ => return None,
            };
        }
        let screen = std::mem::replace(&mut self.screen, HOME);
        let (screen, task) = self.transition(screen, code);
        self.screen = screen;
        task
    }

    fn transition(&mut self, screen: Screen, key: KeyCode) -> (Screen, Option<Task>) {
        let next = match screen {
            Screen::Menu { mut selected } => {
                match key {
                    KeyCode::Char('r') if !self.checking => {
                        return (Screen::Menu { selected }, Some(self.check()));
                    }
                    KeyCode::Char('q') => self.quit = true,
                    KeyCode::Enter | KeyCode::Char('l') => match MENU[selected] {
                        MenuItem::Add => return (Screen::Group { selected: 0 }, None),
                        MenuItem::Edit => {}
                        MenuItem::Delete => {
                            let busy = Screen::Busy {
                                label: "Loading clients",
                                writing: false,
                            };
                            return (busy, Some(Task::List));
                        }
                        MenuItem::Quit => self.quit = true,
                    },
                    _ => move_selection(&mut selected, MENU.len(), key),
                }
                Screen::Menu { selected }
            }
            Screen::Group { mut selected } => match key {
                KeyCode::Esc | KeyCode::Char('h') => HOME,
                KeyCode::Enter | KeyCode::Char('l') => Screen::Form(Form {
                    group: self.group_name(selected),
                    ..Form::default()
                }),
                _ => {
                    move_selection(&mut selected, self.manager.groups().len(), key);
                    Screen::Group { selected }
                }
            },
            Screen::Form(form) => self.edit_form(form, key),
            Screen::ConfirmAdd { plan, yes } => match confirm(yes, key) {
                Choice::Undecided(yes) => Screen::ConfirmAdd { plan, yes },
                Choice::No => Screen::Form(form_of(&plan)),
                Choice::Yes => {
                    let busy = Screen::Busy {
                        label: "Creating client",
                        writing: true,
                    };
                    return (busy, Some(Task::Add(plan)));
                }
            },
            Screen::Clients(mut list) if list.filtering => {
                match key {
                    KeyCode::Enter => list.filtering = false,
                    KeyCode::Esc => {
                        list.filtering = false;
                        list.filter.clear();
                        list.selected = 0;
                    }
                    _ if edit_text(&mut list.filter, key) => list.selected = 0,
                    _ => list.navigate(key),
                }
                Screen::Clients(list)
            }
            Screen::Clients(mut list) => match key {
                KeyCode::Esc | KeyCode::Char('h') => HOME,
                KeyCode::Char('/') => {
                    list.filtering = true;
                    Screen::Clients(list)
                }
                KeyCode::Enter | KeyCode::Char('l') => {
                    match list.visible().get(list.selected).copied().cloned() {
                        Some(client) => Screen::ConfirmDelete {
                            client,
                            list,
                            yes: false,
                        },
                        None => Screen::Clients(list),
                    }
                }
                _ => {
                    list.navigate(key);
                    Screen::Clients(list)
                }
            },
            Screen::ConfirmDelete { client, list, yes } => match confirm(yes, key) {
                Choice::Undecided(yes) => Screen::ConfirmDelete { client, list, yes },
                Choice::No => Screen::Clients(list),
                Choice::Yes => {
                    let busy = Screen::Busy {
                        label: "Deleting client",
                        writing: true,
                    };
                    return (busy, Some(Task::Delete(client)));
                }
            },
            busy @ Screen::Busy { .. } => busy,
            Screen::Result { next, .. } if matches!(key, KeyCode::Enter | KeyCode::Esc) => *next,
            result @ Screen::Result { .. } => result,
        };
        (next, None)
    }

    fn group_name(&self, index: usize) -> String {
        let groups = self.manager.groups();
        groups
            .get_index(index)
            .map(|(name, _)| name.clone())
            .unwrap_or_default()
    }

    fn edit_form(&self, mut form: Form, key: KeyCode) -> Screen {
        match key {
            KeyCode::Esc => return Screen::Group { selected: 0 },
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Up | KeyCode::Down => {
                form.on_name = !form.on_name;
            }
            KeyCode::Enter if !form.on_name => form.on_name = true,
            KeyCode::Enter => {
                let client = NewClient {
                    group: form.group.clone(),
                    tag: form.tag.clone(),
                    name: form.name.clone(),
                };
                match self.manager.plan_add(client) {
                    Ok(plan) => return Screen::ConfirmAdd { plan, yes: true },
                    Err(e) => {
                        form.error = Some(e.to_string());
                        form.on_name = false;
                    }
                }
            }
            _ => {
                let field = if form.on_name {
                    &mut form.name
                } else {
                    &mut form.tag
                };
                if edit_text(field, key) {
                    form.error = None;
                }
            }
        }
        Screen::Form(form)
    }

    pub fn on_message(&mut self, message: Message) {
        self.screen = match message {
            Message::Checked(statuses) => {
                self.statuses = statuses;
                self.checking = false;
                return;
            }
            Message::Listed(Ok(mut clients)) => {
                clients.sort_by_key(|c| c.email.to_lowercase());
                Screen::Clients(ClientList {
                    clients,
                    filter: String::new(),
                    filtering: false,
                    selected: 0,
                })
            }
            Message::Listed(Err(e)) => failed("Could not load clients", vec![e.to_string()], HOME),
            Message::Added(_, Ok(report)) => Screen::Result {
                ok: true,
                title: "Client created",
                lines: vec![
                    format!("Email: {}", report.email),
                    format!("Servers: {}", report.servers.join(", ")),
                    String::new(),
                    "Subscription:".into(),
                    report.subscription_url.clone(),
                ],
                qr: Qr::new(&report.subscription_url),
                next: Box::new(HOME),
            },
            Message::Added(plan, Err(e)) => failed(
                "Client was not created",
                explain(&plan, &e),
                Screen::Form(form_of(&plan)),
            ),
            Message::Deleted(report) => deleted(report),
            Message::Crashed(reason) => {
                self.checking = false;
                failed("Internal error", vec![reason], HOME)
            }
        };
    }
}

fn failed(title: &'static str, lines: Vec<String>, next: Screen) -> Screen {
    Screen::Result {
        ok: false,
        title,
        lines,
        qr: None,
        next: Box::new(next),
    }
}

fn explain(plan: &AddPlan, error: &Error) -> Vec<String> {
    let list = |failures: &[xuisub::ServerFailure]| -> Vec<String> {
        failures.iter().map(|f| format!("- {f}")).collect()
    };
    match error {
        Error::Unavailable(failures) => {
            let mut lines = vec!["Nothing was changed. Unavailable servers:".into()];
            lines.extend(list(failures));
            lines
        }
        Error::AddFailed {
            causes,
            not_cleaned,
        } => {
            let mut lines = list(causes);
            lines.push(String::new());
            if not_cleaned.is_empty() {
                lines.push("All changes were rolled back.".into());
            } else {
                lines.push(format!(
                    "Rollback failed. Check these servers for {} and delete it by hand:",
                    plan.email
                ));
                lines.extend(list(not_cleaned));
            }
            lines
        }
        other => vec![other.to_string()],
    }
}

fn deleted(report: DeleteReport) -> Screen {
    let ok = report.failures.is_empty();
    let mut lines = vec![format!("Email: {}", report.email)];
    if !report.deleted_from.is_empty() {
        lines.push(format!("Deleted from: {}", report.deleted_from.join(", ")));
    }
    if !report.not_found.is_empty() {
        lines.push(format!("Not present on: {}", report.not_found.join(", ")));
    }
    if !ok {
        lines.push(String::new());
        lines.push("Failed:".into());
        lines.extend(report.failures.iter().map(|f| format!("- {f}")));
        if report.failures.iter().all(|f| f.server != MAIN) {
            lines.push(String::new());
            lines.push("The client was kept on main, so you can delete it again later.".into());
        }
    }
    Screen::Result {
        ok,
        title: if ok {
            "Client deleted"
        } else {
            "Client was not fully deleted"
        },
        lines,
        qr: None,
        next: Box::new(HOME),
    }
}

fn form_of(plan: &AddPlan) -> Form {
    Form {
        group: plan.client.group.clone(),
        tag: plan.client.tag.clone(),
        name: plan.client.name.clone(),
        ..Form::default()
    }
}

enum Choice {
    Yes,
    No,
    Undecided(bool),
}

fn confirm(yes: bool, key: KeyCode) -> Choice {
    match key {
        KeyCode::Char('y') => Choice::Yes,
        KeyCode::Char('n') | KeyCode::Esc => Choice::No,
        KeyCode::Enter if yes => Choice::Yes,
        KeyCode::Enter => Choice::No,
        KeyCode::Left | KeyCode::Char('h') => Choice::Undecided(true),
        KeyCode::Right | KeyCode::Char('l') => Choice::Undecided(false),
        KeyCode::Tab => Choice::Undecided(!yes),
        _ => Choice::Undecided(yes),
    }
}

fn move_selection(selected: &mut usize, len: usize, key: KeyCode) {
    let last = len.saturating_sub(1);
    *selected = match key {
        KeyCode::Up | KeyCode::Char('k') => selected.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => (*selected + 1).min(last),
        KeyCode::PageUp => selected.saturating_sub(PAGE),
        KeyCode::PageDown => (*selected + PAGE).min(last),
        KeyCode::Home | KeyCode::Char('g') => 0,
        KeyCode::End | KeyCode::Char('G') => last,
        _ => return,
    };
}

/// Returns whether the key was a text edit.
fn edit_text(text: &mut String, key: KeyCode) -> bool {
    match key {
        KeyCode::Char(c) => text.push(c),
        KeyCode::Backspace => drop(text.pop()),
        _ => return false,
    }
    true
}

#[cfg(test)]
pub mod tests {
    use xuisub::{Config, ServerFailure};

    use super::*;

    pub fn app() -> App {
        let config = Config::parse(include_str!("../../config.example.yml")).unwrap();
        App::new(Arc::new(Manager::new(config).unwrap()))
    }

    pub fn press(app: &mut App, code: KeyCode) -> Option<Task> {
        app.on_key(KeyEvent::from(code))
    }

    pub fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    pub fn client(email: &str, comment: &str) -> Client {
        Client {
            email: email.into(),
            sub_id: "sub".into(),
            comment: comment.into(),
            enable: true,
        }
    }

    /// Goes through the add dialog up to the confirmation.
    pub fn fill_form(app: &mut App) {
        press(app, KeyCode::Enter);
        press(app, KeyCode::Down);
        press(app, KeyCode::Enter);
        type_text(app, "alex");
        press(app, KeyCode::Enter);
        type_text(app, "Alex K");
        press(app, KeyCode::Enter);
    }

    #[test]
    fn add_flow() {
        let mut app = app();
        fill_form(&mut app);
        let Some(Task::Add(plan)) = press(&mut app, KeyCode::Enter) else {
            panic!("{:?}", app.screen)
        };
        assert_eq!(plan.client.group, "minimal");
        assert_eq!(plan.client.name, "Alex K");
        assert_eq!(plan.servers, ["de1"]);

        // Quitting now would skip the rollback.
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        app.on_key(ctrl_c);
        assert!(!app.quit);

        // After a failure the input is still there.
        let error = Error::Unavailable(vec![ServerFailure {
            server: "de1".into(),
            reason: "down".into(),
        }]);
        app.on_message(Message::Added(plan, Err(error)));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(&app.screen, Screen::Form(f) if f.tag == "alex" && f.name == "Alex K"));
        app.on_key(ctrl_c);
        assert!(app.quit);
    }

    #[test]
    fn invalid_tag_stays_on_form() {
        let mut app = app();
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "a b");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        assert!(matches!(&app.screen, Screen::Form(f) if f.error.is_some() && !f.on_name));
    }

    #[test]
    fn delete_flow_filters_and_defaults_to_no() {
        let mut app = app();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert!(matches!(press(&mut app, KeyCode::Enter), Some(Task::List)));
        let clients = vec![client("zed-1", "Bob"), client("ann-1", "Ann")];
        app.on_message(Message::Listed(Ok(clients)));
        type_text(&mut app, "/bob");
        press(&mut app, KeyCode::Enter); // ends filtering
        press(&mut app, KeyCode::Enter);
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert!(matches!(app.screen, Screen::Clients(_)));
        press(&mut app, KeyCode::Enter);
        let Some(Task::Delete(chosen)) = press(&mut app, KeyCode::Char('y')) else {
            panic!("{:?}", app.screen)
        };
        assert_eq!(chosen.email, "zed-1");
    }

    #[test]
    fn vim_keys_navigate() {
        let mut app = app();
        type_text(&mut app, "jjk");
        assert!(matches!(app.screen, Screen::Menu { selected: 1 }));
        type_text(&mut app, "gljl"); // Add client, second group
        type_text(&mut app, "hjkl/gG"); // plain text in the form
        assert!(
            matches!(&app.screen, Screen::Form(f) if f.group == "minimal" && f.tag == "hjkl/gG")
        );
        press(&mut app, KeyCode::Esc);
        type_text(&mut app, "h");
        assert!(matches!(app.screen, Screen::Menu { selected: 0 }));

        let clients = (10..40).map(|i| client(&format!("c{i}"), "")).collect();
        app.on_message(Message::Listed(Ok(clients)));
        let selected = |app: &App| match &app.screen {
            Screen::Clients(list) => list.selected,
            other => panic!("{other:?}"),
        };
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        app.on_key(ctrl('d'));
        type_text(&mut app, "j");
        assert_eq!(selected(&app), 11);
        app.on_key(ctrl('u'));
        assert_eq!(selected(&app), 1);
        type_text(&mut app, "Gj");
        assert_eq!(selected(&app), 29);
        type_text(&mut app, "/zzz"); // no match
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Esc); // clears the filter, stays on the list
        assert_eq!(selected(&app), 0);

        // In the dialog h is Yes on the left, l is No on the right.
        type_text(&mut app, "lhl");
        assert!(matches!(
            app.screen,
            Screen::ConfirmDelete { yes: false, .. }
        ));
        type_text(&mut app, "h");
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Some(Task::Delete(_))
        ));
    }

    #[test]
    fn enter_on_empty_list_does_nothing() {
        let mut app = app();
        app.on_message(Message::Listed(Ok(Vec::new())));
        press(&mut app, KeyCode::Down);
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert!(matches!(app.screen, Screen::Clients(_)));
    }

    #[test]
    fn edit_is_disabled_and_check_runs_once() {
        let mut app = app();
        press(&mut app, KeyCode::Down);
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert!(matches!(app.screen, Screen::Menu { selected: 1 }));
        assert!(matches!(
            press(&mut app, KeyCode::Char('r')),
            Some(Task::Check)
        ));
        assert!(press(&mut app, KeyCode::Char('r')).is_none());
    }
}
