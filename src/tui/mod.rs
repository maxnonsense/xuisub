//! Terminal front end. Network calls run on a tokio runtime and report back
//! over a channel, so drawing never blocks.

mod app;
mod editor;
mod qr;
mod ui;

use std::{
    io,
    ops::ControlFlow,
    sync::{Arc, atomic::Ordering, mpsc},
    time::Duration,
};

use ratatui::crossterm::{
    event::{self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEventKind},
    execute,
};
use xuisub::{BulkProgress, Manager};

use app::{App, Message, Task};

const TICK: Duration = Duration::from_millis(100);

/// Makes the terminal deliver pasted text in one piece while it exists.
struct PasteMode;

impl PasteMode {
    fn enable() -> io::Result<Self> {
        execute!(io::stdout(), EnableBracketedPaste)?;
        Ok(Self)
    }
}

impl Drop for PasteMode {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), DisableBracketedPaste); // nothing left to do about it
    }
}

pub fn run(manager: Manager) -> io::Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let manager = Arc::new(manager);
    let (sender, receiver) = mpsc::channel();
    let start = |task: Task| {
        let job = runtime.spawn(perform(manager.clone(), task, sender.clone()));
        let sender = sender.clone();
        runtime.spawn(async move {
            let message = job
                .await
                .unwrap_or_else(|e| Message::Crashed(e.to_string()));
            let _ = sender.send(message); // the receiver is gone only on exit
        });
    };

    let mut app = App::new(manager.clone());
    start(app.check());
    // ratatui::run restores the terminal on return and on panic.
    ratatui::run(|terminal| {
        let _paste_mode = PasteMode::enable()?;
        while !app.quit {
            terminal.draw(|frame| ui::draw(frame, &app))?;
            if event::poll(TICK)? {
                match event::read()? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        app.on_key(key).into_iter().for_each(&start);
                    }
                    Event::Paste(text) => app.on_paste(&text),
                    _ => {}
                }
            }
            while let Ok(message) = receiver.try_recv() {
                app.on_message(message);
            }
        }
        Ok(())
    })
}

async fn perform(manager: Arc<Manager>, task: Task, sender: mpsc::Sender<Message>) -> Message {
    match task {
        Task::Check => Message::Checked(manager.check_servers().await),
        Task::List => Message::Listed(manager.list_clients().await),
        Task::ListServer(server) => Message::Listed(manager.list_server_clients(&server).await),
        Task::ListLinks => Message::LinksListed(manager.list_subscriptions().await),
        Task::PlanLink(request) => Message::Planned(manager.plan_subscription(request).await),
        Task::Add(plan) => {
            let result = manager.add_client(&plan).await;
            Message::Added(plan, result)
        }
        Task::PlanBulk(request) => Message::BulkPlanned(manager.plan_subscriptions(request).await),
        Task::AddBulk(plan, stop) => {
            let on_progress = |p: BulkProgress<'_>| {
                if stop.load(Ordering::Relaxed) {
                    return ControlFlow::Break(());
                }
                let step = format!("Creating {} of {}: {}", p.number, p.total, p.email);
                let _ = sender.send(Message::Progress(step));
                ControlFlow::Continue(())
            };
            Message::BulkAdded(manager.add_subscriptions(&plan, on_progress).await)
        }
        Task::Delete(client) => Message::Deleted(manager.delete_client(&client).await),
    }
}
