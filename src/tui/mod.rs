//! Terminal front end. Network calls run on a tokio runtime and report back
//! over a channel, so drawing never blocks.

mod app;
mod qr;
mod ui;

use std::{
    io,
    sync::{Arc, mpsc},
    time::Duration,
};

use ratatui::crossterm::event::{self, Event, KeyEventKind};
use xuisub::Manager;

use app::{App, Message, Task};

const TICK: Duration = Duration::from_millis(100);

pub fn run(manager: Manager) -> io::Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let manager = Arc::new(manager);
    let (sender, receiver) = mpsc::channel();
    let start = |task: Task| {
        let job = runtime.spawn(perform(manager.clone(), task));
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
        while !app.quit {
            terminal.draw(|frame| ui::draw(frame, &app))?;
            if event::poll(TICK)?
                && let Event::Key(key) = event::read()?
                && key.kind != KeyEventKind::Release
                && let Some(task) = app.on_key(key)
            {
                start(task);
            }
            while let Ok(message) = receiver.try_recv() {
                app.on_message(message);
            }
        }
        Ok(())
    })
}

async fn perform(manager: Arc<Manager>, task: Task) -> Message {
    match task {
        Task::Check => Message::Checked(manager.check_servers().await),
        Task::List => Message::Listed(manager.list_clients().await),
        Task::ListServer(server) => Message::Listed(manager.list_server_clients(&server).await),
        Task::PlanLink(request) => Message::Planned(manager.plan_subscription(request).await),
        Task::Add(plan) => {
            let result = manager.add_client(&plan).await;
            Message::Added(plan, result)
        }
        Task::Delete(client) => Message::Deleted(manager.delete_client(&client).await),
    }
}
