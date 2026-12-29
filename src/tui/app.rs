//! Screen state and transitions, independent of the terminal.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use super::{editor::Editor, qr::Qr};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use xuisub::{
    AddPlan, AddReport, BulkPlan, BulkRequest, BulkResult, Client, DeleteReport, Error, MAIN,
    Manager, NewClient, NewClients, NewPerson, NewSubscription, ServerStatus, Subscription,
};

pub enum Task {
    Check,
    List,
    ListServer(String),
    ListLinks,
    PlanLink(NewSubscription),
    PlanBulk(BulkRequest),
    Add(AddPlan),
    /// Ends after the current client once the flag is set.
    AddBulk(BulkPlan, Arc<AtomicBool>),
    Delete(Client),
}

pub enum Message {
    Checked(Vec<ServerStatus>),
    Listed(xuisub::Result<Vec<Client>>),
    LinksListed(xuisub::Result<Vec<Subscription>>),
    Planned(xuisub::Result<AddPlan>),
    Added(AddPlan, xuisub::Result<AddReport>),
    BulkPlanned(xuisub::Result<BulkPlan>),
    /// Describes the current step of a running task.
    Progress(String),
    BulkAdded(xuisub::Result<Vec<BulkResult>>),
    Deleted(DeleteReport),
    Crashed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItem {
    Add,
    BulkAdd,
    Link,
    Bulk,
    Links,
    Edit,
    Delete,
    Quit,
}

pub const MENU: [MenuItem; 8] = [
    MenuItem::Add,
    MenuItem::BulkAdd,
    MenuItem::Link,
    MenuItem::Bulk,
    MenuItem::Links,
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

/// What a client is being selected for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    Delete,
    /// Subscription for a client of this server.
    Link(String),
    /// Subscriptions for all marked clients of this server.
    Bulk(String),
    /// Showing the link. Holds the links by email.
    Links(HashMap<String, String>),
}

#[derive(Debug)]
pub struct ClientList {
    pub purpose: Purpose,
    pub clients: Vec<Client>,
    pub filter: String,
    /// Typing edits the filter instead of navigating.
    pub filtering: bool,
    pub selected: usize,
    /// Emails, only used for [`Purpose::Bulk`].
    pub marked: HashSet<String>,
}

impl ClientList {
    fn new(purpose: Purpose, mut clients: Vec<Client>) -> Self {
        clients.sort_by_key(|c| c.email.to_lowercase());
        Self {
            purpose,
            clients,
            filter: String::new(),
            filtering: false,
            selected: 0,
            marked: HashSet::new(),
        }
    }

    fn toggle_selected(&mut self) {
        let email = self.visible().get(self.selected).map(|c| c.email.clone());
        if let Some(email) = email
            && !self.marked.remove(&email)
        {
            self.marked.insert(email);
        }
    }

    /// Marks all visible clients, or unmarks them if they all are. Disabled ones
    /// must be marked one by one, as a subscription gives them access again.
    fn toggle_visible(&mut self) {
        let clients = self.visible().into_iter().filter(|c| c.enable);
        let emails: Vec<_> = clients.map(|c| c.email.clone()).collect();
        if emails.iter().all(|email| self.marked.contains(email)) {
            self.marked.retain(|email| !emails.contains(email));
        } else {
            self.marked.extend(emails);
        }
    }

    /// Clients the chosen action applies to.
    fn chosen(&self) -> Vec<Client> {
        if matches!(self.purpose, Purpose::Bulk(_)) {
            let marked = |c: &&Client| self.marked.contains(&c.email);
            self.clients.iter().filter(marked).cloned().collect()
        } else {
            let visible = self.visible();
            visible
                .get(self.selected)
                .copied()
                .cloned()
                .into_iter()
                .collect()
        }
    }

    /// The selected client and its link, for [`Purpose::Links`].
    pub fn selected_link(&self) -> Option<(&Client, Option<&str>)> {
        let Purpose::Links(urls) = &self.purpose else {
            return None;
        };
        let client = self.visible().get(self.selected).copied()?;
        Some((client, urls.get(&client.email).map(String::as_str)))
    }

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
        /// The list entered so far, when adding several clients.
        bulk: Option<Editor>,
    },
    Form(Form),
    /// List of clients to create, one per line.
    NewClients {
        group: String,
        editor: Editor,
        note: Option<String>,
    },
    /// Server whose clients get a subscription.
    Server {
        selected: usize,
        bulk: bool,
    },
    /// Group for the subscriptions of existing clients.
    LinkGroup {
        clients: Vec<Client>,
        server: String,
        list: ClientList,
        selected: usize,
    },
    ConfirmAdd {
        plan: AddPlan,
        yes: bool,
        back: Box<Screen>,
    },
    ConfirmBulk {
        plan: BulkPlan,
        yes: bool,
        selected: usize,
        back: Box<Screen>,
    },
    BulkResults {
        results: Vec<BulkResult>,
        selected: usize,
        /// Shows the link and QR code of the selected client.
        detail: bool,
        next: Box<Screen>,
    },
    Clients(ClientList),
    /// Link and QR code of the client selected in the list.
    ClientLink(ClientList),
    ConfirmDelete {
        client: Client,
        list: ClientList,
        yes: bool,
    },
    /// `writing` blocks quitting, which would skip a rollback.
    Busy {
        label: String,
        writing: bool,
        /// Set by the user to end the task early, if it supports that.
        stop: Option<Arc<AtomicBool>>,
        /// Where to go if the task fails.
        back: Box<Screen>,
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
                        MenuItem::Add => return (group_screen(None), None),
                        MenuItem::BulkAdd => {
                            return (group_screen(Some(Editor::new(""))), None);
                        }
                        MenuItem::Link => return (server_screen(false), None),
                        MenuItem::Bulk => return (server_screen(true), None),
                        MenuItem::Links => {
                            return (loading(HOME), Some(Task::ListLinks));
                        }
                        MenuItem::Edit => {}
                        MenuItem::Delete => {
                            return (loading(HOME), Some(Task::List));
                        }
                        MenuItem::Quit => self.quit = true,
                    },
                    _ => move_selection(&mut selected, MENU.len(), key),
                }
                Screen::Menu { selected }
            }
            Screen::Group { mut selected, bulk } => match key {
                KeyCode::Esc | KeyCode::Char('h') => HOME,
                KeyCode::Enter | KeyCode::Char('l') => {
                    let group = self.group_name(selected);
                    match bulk {
                        Some(editor) => Screen::NewClients {
                            group,
                            editor,
                            note: None,
                        },
                        None => Screen::Form(Form {
                            group,
                            ..Form::default()
                        }),
                    }
                }
                _ => {
                    move_selection(&mut selected, self.manager.groups().len(), key);
                    Screen::Group { selected, bulk }
                }
            },
            Screen::Form(form) => self.edit_form(form, key),
            Screen::NewClients {
                group, mut editor, ..
            } => match key {
                KeyCode::Esc => group_screen(Some(editor)),
                KeyCode::Tab => {
                    let request = NewClients {
                        group: group.clone(),
                        clients: entries(&editor).map(parse_entry).collect(),
                    };
                    let planned = self.manager.plan_clients(request);
                    let note = planned.as_ref().err().map(ToString::to_string);
                    let screen = Screen::NewClients {
                        group,
                        editor,
                        note,
                    };
                    match planned {
                        Ok(plan) => Screen::ConfirmBulk {
                            plan,
                            yes: true,
                            selected: 0,
                            back: Box::new(screen),
                        },
                        Err(_) => screen,
                    }
                }
                _ => {
                    editor.on_key(key);
                    Screen::NewClients {
                        group,
                        editor,
                        note: None,
                    }
                }
            },
            Screen::Server { mut selected, bulk } => match key {
                KeyCode::Esc | KeyCode::Char('h') => HOME,
                KeyCode::Enter | KeyCode::Char('l') => {
                    let server = self.manager.server_names().nth(selected);
                    match server.map(str::to_owned) {
                        Some(server) if !self.groups_with(&server).is_empty() => {
                            let busy = loading(Screen::Server { selected, bulk });
                            return (busy, Some(Task::ListServer(server)));
                        }
                        _ => Screen::Server { selected, bulk },
                    }
                }
                _ => {
                    move_selection(&mut selected, self.manager.server_names().len(), key);
                    Screen::Server { selected, bulk }
                }
            },
            Screen::LinkGroup {
                clients,
                server,
                list,
                mut selected,
            } => {
                let groups = self.groups_with(&server);
                let task = match key {
                    KeyCode::Esc | KeyCode::Char('h') => return (Screen::Clients(list), None),
                    KeyCode::Enter | KeyCode::Char('l') => {
                        let group = groups.get(selected).map(|group| (*group).to_owned());
                        group.and_then(|group| link_task(&list.purpose, &clients, group))
                    }
                    _ => {
                        move_selection(&mut selected, groups.len(), key);
                        None
                    }
                };
                let screen = Screen::LinkGroup {
                    clients,
                    server,
                    list,
                    selected,
                };
                if let Some(task) = task {
                    return (
                        busy("Checking clients on all servers", false, screen),
                        Some(task),
                    );
                }
                screen
            }
            Screen::ConfirmAdd { plan, yes, back } => match confirm(yes, key) {
                Choice::Undecided(yes) => Screen::ConfirmAdd { plan, yes, back },
                Choice::No => *back,
                Choice::Yes => {
                    return (busy("Creating client", true, *back), Some(Task::Add(plan)));
                }
            },
            Screen::ConfirmBulk {
                plan,
                yes,
                mut selected,
                back,
            } => match confirm(yes, key) {
                Choice::Undecided(yes) => {
                    move_selection(&mut selected, plan.items.len(), key);
                    Screen::ConfirmBulk {
                        plan,
                        yes,
                        selected,
                        back,
                    }
                }
                Choice::No => *back,
                Choice::Yes => {
                    let stop = Arc::new(AtomicBool::new(false));
                    let busy = Screen::Busy {
                        label: "Checking servers".into(),
                        writing: true,
                        stop: Some(stop.clone()),
                        back,
                    };
                    return (busy, Some(Task::AddBulk(plan, stop)));
                }
            },
            Screen::BulkResults {
                results,
                mut selected,
                mut detail,
                next,
            } => {
                match key {
                    KeyCode::Esc | KeyCode::Char('h') if !detail => return (*next, None),
                    KeyCode::Esc | KeyCode::Char('h') => detail = false,
                    KeyCode::Enter | KeyCode::Char('l') => detail = true,
                    _ => move_selection(&mut selected, results.len(), key),
                }
                Screen::BulkResults {
                    results,
                    selected,
                    detail,
                    next,
                }
            }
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
                KeyCode::Esc | KeyCode::Char('h') => match &list.purpose {
                    Purpose::Delete | Purpose::Links(_) => HOME,
                    Purpose::Link(server) | Purpose::Bulk(server) => Screen::Server {
                        selected: self.server_index(server),
                        bulk: matches!(list.purpose, Purpose::Bulk(_)),
                    },
                },
                KeyCode::Char(c @ (' ' | 'a')) if matches!(list.purpose, Purpose::Bulk(_)) => {
                    if c == ' ' {
                        list.toggle_selected();
                    } else {
                        list.toggle_visible();
                    }
                    Screen::Clients(list)
                }
                KeyCode::Char('/') => {
                    list.filtering = true;
                    Screen::Clients(list)
                }
                KeyCode::Enter | KeyCode::Char('l') => {
                    let mut clients = list.chosen();
                    match list.purpose.clone() {
                        _ if clients.is_empty() => Screen::Clients(list),
                        Purpose::Delete => Screen::ConfirmDelete {
                            client: clients.remove(0),
                            list,
                            yes: false,
                        },
                        Purpose::Links(_) => Screen::ClientLink(list),
                        Purpose::Link(server) | Purpose::Bulk(server) => Screen::LinkGroup {
                            clients,
                            server,
                            list,
                            selected: 0,
                        },
                    }
                }
                _ => {
                    list.navigate(key);
                    Screen::Clients(list)
                }
            },
            Screen::ClientLink(mut list) => match key {
                KeyCode::Esc | KeyCode::Char('h') => Screen::Clients(list),
                _ => {
                    list.navigate(key);
                    Screen::ClientLink(list)
                }
            },
            Screen::ConfirmDelete { client, list, yes } => match confirm(yes, key) {
                Choice::Undecided(yes) => Screen::ConfirmDelete { client, list, yes },
                Choice::No => Screen::Clients(list),
                Choice::Yes => {
                    return (
                        busy("Deleting client", true, HOME),
                        Some(Task::Delete(client)),
                    );
                }
            },
            Screen::Result { next, .. } if matches!(key, KeyCode::Enter | KeyCode::Esc) => *next,
            result @ Screen::Result { .. } => result,
            busy => {
                if let (
                    Screen::Busy {
                        stop: Some(stop), ..
                    },
                    KeyCode::Esc,
                ) = (&busy, key)
                {
                    stop.store(true, Ordering::Relaxed);
                }
                busy
            }
        };
        (next, None)
    }

    /// Groups that contain the server.
    pub fn groups_with(&self, server: &str) -> Vec<&str> {
        let groups = self.manager.groups().iter();
        groups
            .filter(|(_, servers)| servers.iter().any(|s| s == server))
            .map(|(name, _)| name.as_str())
            .collect()
    }

    fn server_index(&self, server: &str) -> usize {
        let mut names = self.manager.server_names();
        names.position(|name| name == server).unwrap_or_default()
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
            KeyCode::Esc => return group_screen(None),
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
                    Ok(plan) => {
                        return Screen::ConfirmAdd {
                            plan,
                            yes: true,
                            back: Box::new(Screen::Form(Form {
                                on_name: false,
                                ..form
                            })),
                        };
                    }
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

    /// Pasted text goes to the active input, if there is one.
    pub fn on_paste(&mut self, text: &str) {
        let field = match &mut self.screen {
            Screen::NewClients { editor, note, .. } => {
                editor.insert(text);
                *note = None;
                return;
            }
            Screen::Form(form) if form.on_name => &mut form.name,
            Screen::Form(form) => &mut form.tag,
            Screen::Clients(list) if list.filtering => {
                list.selected = 0;
                &mut list.filter
            }
            _ => return,
        };
        field.extend(text.trim().chars().filter(|c| !c.is_control()));
    }

    pub fn on_message(&mut self, message: Message) {
        if let Message::Checked(statuses) = message {
            self.statuses = statuses;
            self.checking = false;
            return;
        }
        if let Message::Progress(step) = message {
            if let Screen::Busy { label, .. } = &mut self.screen {
                *label = step;
            }
            return;
        }
        // Everything else answers the task that the busy screen waits for.
        let back = match std::mem::replace(&mut self.screen, HOME) {
            Screen::Busy { back, .. } => *back,
            other => other,
        };
        self.screen = match message {
            Message::Checked(_) | Message::Progress(_) => unreachable!("handled above"),
            Message::Listed(Ok(clients)) => {
                let purpose = match back {
                    Screen::Server { selected, bulk } => {
                        let server = self.manager.server_names().nth(selected);
                        let server = server.unwrap_or_default().to_owned();
                        if bulk {
                            Purpose::Bulk(server)
                        } else {
                            Purpose::Link(server)
                        }
                    }
                    _ => Purpose::Delete,
                };
                Screen::Clients(ClientList::new(purpose, clients))
            }
            Message::LinksListed(Ok(subscriptions)) => {
                let mut urls = HashMap::new();
                let mut clients = Vec::new();
                for Subscription { client, url } in subscriptions {
                    if let Some(url) = url {
                        urls.insert(client.email.clone(), url);
                    }
                    clients.push(client);
                }
                Screen::Clients(ClientList::new(Purpose::Links(urls), clients))
            }
            Message::Listed(Err(e)) | Message::LinksListed(Err(e)) => {
                failed("Could not load clients", vec![e.to_string()], back)
            }
            Message::Planned(Ok(plan)) => Screen::ConfirmAdd {
                plan,
                yes: true,
                back: Box::new(back),
            },
            Message::Planned(Err(e)) => failed("Can't add a subscription", explain(&e, ""), back),
            Message::Added(plan, Ok(report)) => Screen::Result {
                ok: true,
                title: if plan.existing.is_empty() {
                    "Client created"
                } else {
                    "Subscription created"
                },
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
            Message::Added(plan, Err(e)) => {
                failed("Client was not created", explain(&e, &plan.email), back)
            }
            Message::BulkPlanned(Ok(plan)) => Screen::ConfirmBulk {
                plan,
                yes: true,
                selected: 0,
                back: Box::new(back),
            },
            Message::BulkPlanned(Err(e)) | Message::BulkAdded(Err(e)) => {
                failed("Can't add subscriptions", explain(&e, ""), back)
            }
            Message::BulkAdded(Ok(results)) => Screen::BulkResults {
                next: Box::new(remaining(back, &results)),
                results,
                selected: 0,
                detail: false,
            },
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

fn explain(error: &Error, email: &str) -> Vec<String> {
    let list = |failures: &[xuisub::ServerFailure]| -> Vec<String> {
        failures.iter().map(|f| format!("- {f}")).collect()
    };
    match error {
        Error::Unavailable(failures) => {
            let mut lines = vec!["Nothing was changed. Unavailable servers:".into()];
            lines.extend(list(failures));
            lines
        }
        Error::Conflict(conflicts) => {
            let mut lines = vec!["Nothing was changed. Conflicting clients:".into()];
            lines.extend(list(conflicts));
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
                    "Rollback failed. Check these servers for {email} and delete it by hand:"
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

fn group_screen(bulk: Option<Editor>) -> Screen {
    Screen::Group { selected: 0, bulk }
}

/// The lines of the list that describe a client.
fn entries(editor: &Editor) -> impl Iterator<Item = &str> {
    let lines = editor.lines().iter().map(|line| line.trim());
    lines.filter(|line| !line.is_empty())
}

/// Splits "tag optional name".
fn parse_entry(entry: &str) -> NewPerson {
    let (tag, name) = entry.split_once(char::is_whitespace).unwrap_or((entry, ""));
    NewPerson {
        tag: tag.to_owned(),
        name: name.trim().to_owned(),
    }
}

/// Where to go after the results: back to the list with the new clients that were
/// not created, if any, so that trying again doesn't duplicate the others.
fn remaining(back: Screen, results: &[BulkResult]) -> Screen {
    let Screen::NewClients { group, editor, .. } = back else {
        return HOME;
    };
    let left: Vec<_> = entries(&editor)
        .zip(results)
        .filter(|(_, result)| result.outcome.url().is_none())
        .map(|(entry, _)| entry)
        .collect();
    if left.is_empty() {
        return HOME;
    }
    Screen::NewClients {
        group,
        editor: Editor::new(&left.join("\n")),
        note: Some("These clients were not created. Tab tries again, Esc leaves.".into()),
    }
}

fn server_screen(bulk: bool) -> Screen {
    Screen::Server { selected: 0, bulk }
}

fn busy(label: &str, writing: bool, back: Screen) -> Screen {
    Screen::Busy {
        label: label.to_owned(),
        writing,
        stop: None,
        back: Box::new(back),
    }
}

fn loading(back: Screen) -> Screen {
    busy("Loading clients", false, back)
}

fn link_task(purpose: &Purpose, clients: &[Client], group: String) -> Option<Task> {
    match purpose {
        Purpose::Delete | Purpose::Links(_) => None,
        Purpose::Link(server) => clients.first().map(|client| {
            Task::PlanLink(NewSubscription {
                server: server.clone(),
                email: client.email.clone(),
                group,
            })
        }),
        Purpose::Bulk(server) => Some(Task::PlanBulk(BulkRequest {
            server: server.clone(),
            emails: clients.iter().map(|c| c.email.clone()).collect(),
            group,
        })),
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
    use xuisub::{BulkOutcome, Config, ServerFailure};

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
    fn link_flow() {
        let mut app = app();
        // Second server, de1, is in both groups.
        type_text(&mut app, "jjlj");
        let Some(Task::ListServer(server)) = press(&mut app, KeyCode::Enter) else {
            panic!("{:?}", app.screen)
        };
        assert_eq!(server, "de1");
        app.on_message(Message::Listed(Ok(vec![client("ann-1", "Ann")])));
        type_text(&mut app, "lj");
        let Some(Task::PlanLink(request)) = press(&mut app, KeyCode::Enter) else {
            panic!("{:?}", app.screen)
        };
        assert_eq!(
            (&*request.server, &*request.email, &*request.group),
            ("de1", "ann-1", "minimal")
        );

        // A failure returns to the group selection, and back leads through the steps.
        app.on_message(Message::Planned(Err(Error::Conflict(Vec::new()))));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.screen, Screen::LinkGroup { selected: 1, .. }));
        type_text(&mut app, "h");
        assert!(matches!(app.screen, Screen::Clients(_)));
        type_text(&mut app, "h");
        assert!(matches!(app.screen, Screen::Server { selected: 1, .. }));

        // The first server is only in one group.
        type_text(&mut app, "kl");
        app.on_message(Message::Listed(Ok(vec![client("bob-1", "Bob")])));
        type_text(&mut app, "lj");
        assert!(matches!(app.screen, Screen::LinkGroup { selected: 0, .. }));
    }

    /// Opens the client list of nl1 for bulk subscriptions.
    pub fn open_bulk(app: &mut App, clients: Vec<Client>) {
        type_text(app, "jjjll");
        app.on_message(Message::Listed(Ok(clients)));
    }

    #[test]
    fn bulk_flow() {
        let mut app = app();
        let mut disabled = client("dan-1", "");
        disabled.enable = false;
        let clients = vec![
            client("ann-1", ""),
            client("bob-1", ""),
            client("bob-2", ""),
            disabled,
        ];
        open_bulk(&mut app, clients);
        type_text(&mut app, "l");
        assert!(
            matches!(app.screen, Screen::Clients(_)),
            "nothing is marked"
        );

        let marked = |app: &App| match &app.screen {
            Screen::Clients(list) => list.chosen().into_iter().map(|c| c.email).collect(),
            other => panic!("{other:?}"),
        };
        type_text(&mut app, "a");
        let all: Vec<String> = marked(&app);
        assert_eq!(all, ["ann-1", "bob-1", "bob-2"], "without the disabled one");
        type_text(&mut app, "a");
        assert!(marked(&app).is_empty());

        // Marks outlive the filter they were made under.
        type_text(&mut app, "/bob");
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "aj ");
        type_text(&mut app, "/");
        press(&mut app, KeyCode::Esc);
        type_text(&mut app, "G ");
        assert_eq!(marked(&app), ["bob-1", "dan-1"]);

        type_text(&mut app, "l");
        let Some(Task::PlanBulk(request)) = press(&mut app, KeyCode::Enter) else {
            panic!("{:?}", app.screen)
        };
        assert_eq!((&*request.server, &*request.group), ("nl1", "private"));
        assert_eq!(request.emails, ["bob-1", "dan-1"]);

        let plan = BulkPlan {
            group: request.group,
            servers: vec!["nl1".into(), "de1".into()],
            items: Vec::new(),
        };
        app.on_message(Message::BulkPlanned(Ok(plan)));
        let Some(Task::AddBulk(_, stop)) = press(&mut app, KeyCode::Enter) else {
            panic!("{:?}", app.screen)
        };
        app.on_message(Message::Progress("Creating 1 of 2".into()));
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(!app.quit && !stop.load(Ordering::Relaxed));
        press(&mut app, KeyCode::Esc);
        assert!(stop.load(Ordering::Relaxed));
        assert!(matches!(&app.screen, Screen::Busy { label, .. } if label == "Creating 1 of 2"));
        app.on_message(Message::BulkAdded(Ok(Vec::new())));
        press(&mut app, KeyCode::Enter); // an empty result must not crash
        type_text(&mut app, "jhh");
        assert!(matches!(app.screen, Screen::Menu { .. }));
    }

    #[test]
    fn bulk_add_flow() {
        let mut app = app();
        type_text(&mut app, "jll");
        press(&mut app, KeyCode::Tab);
        assert!(
            matches!(&app.screen, Screen::NewClients { note: Some(_), .. }),
            "empty list"
        );

        app.on_paste("alex  Alex K\r\rbad/tag\r");
        type_text(&mut app, "jkl");
        press(&mut app, KeyCode::Tab);
        assert!(
            matches!(&app.screen, Screen::NewClients { note: Some(n), .. } if n.contains("client 2 (\"bad/tag\")")),
            "{:?}",
            app.screen
        );
        // Going back to the group keeps the text.
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Home);
        for _ in 0.."bad/".len() {
            press(&mut app, KeyCode::Delete);
        }
        press(&mut app, KeyCode::Tab);
        let Screen::ConfirmBulk { plan, .. } = &app.screen else {
            panic!("{:?}", app.screen)
        };
        let tags = plan
            .items
            .iter()
            .map(|i| i.email.split('-').next().unwrap());
        assert_eq!(tags.collect::<Vec<_>>(), ["alex", "tag", "jkl"]);
    }

    #[test]
    fn bulk_add_offers_the_rest_again() {
        let mut app = app();
        type_text(&mut app, "jll");
        app.on_paste("ann Ann A\nbob\n\ncat Cat C");
        press(&mut app, KeyCode::Tab);
        let Some(Task::AddBulk(plan, _)) = press(&mut app, KeyCode::Enter) else {
            panic!("{:?}", app.screen)
        };
        assert_eq!(plan.group, "private");
        assert_eq!((&*plan.items[0].name, &*plan.items[1].name), ("Ann A", ""));
        let outcomes = [
            BulkOutcome::Created { url: "u".into() },
            BulkOutcome::Failed { reason: "r".into() },
            BulkOutcome::NotAttempted,
        ];
        let results = plan.items.into_iter().zip(outcomes);
        let results = results.map(|(item, outcome)| BulkResult {
            email: item.email,
            name: item.name,
            outcome,
        });
        app.on_message(Message::BulkAdded(Ok(results.collect())));
        press(&mut app, KeyCode::Esc);
        let Screen::NewClients { editor, .. } = &app.screen else {
            panic!("{:?}", app.screen)
        };
        assert_eq!(editor.lines(), ["bob", "cat Cat C"]);
    }

    #[test]
    fn paste_fills_single_line_fields() {
        let mut app = app();
        app.on_paste("ignored in the menu");
        type_text(&mut app, "ll");
        app.on_paste("alex\r");
        press(&mut app, KeyCode::Tab);
        app.on_paste("Alex K");
        assert!(matches!(&app.screen, Screen::Form(f) if f.tag == "alex" && f.name == "Alex K"));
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
        type_text(&mut app, "jjjjjj");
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
        type_text(&mut app, "jjjjj");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert!(matches!(app.screen, Screen::Menu { selected: 5 }));
        assert!(matches!(
            press(&mut app, KeyCode::Char('r')),
            Some(Task::Check)
        ));
        assert!(press(&mut app, KeyCode::Char('r')).is_none());
    }
}
