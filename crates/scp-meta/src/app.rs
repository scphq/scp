//! The app loop: the human's connection to the broker, the keys and the screen, over any ratatui backend.

use crate::model::{Action, Ask, Model};
use crate::render;
use crossterm::event::{Event, KeyEventKind};
use ratatui::Terminal;
use ratatui::backend::Backend;
use scp_mcp::client::{CallError, Client};
use serde_json::{Value, json};
use std::rc::Rc;
use tokio::sync::mpsc;

type Answer = Result<Value, CallError>;

/// a request the app sent, with what it came back with
enum Done {
    Snapshot(Answer),
    Mail(Answer),
    Sent(String, Answer),
    Answered(Ask, String, Answer),
    Acked(Answer),
}

/// the broker side: requests answer through `done`, one inbox read at a time
struct Link {
    client: Rc<Client>,
    done: mpsc::UnboundedSender<Done>,
    after: Value,
    reading: bool,
    again: bool,
}

/// the most deliveries one `inbox` returns (`LIMITS.inboxPage`)
const INBOX_PAGE: usize = 100;

impl Link {
    fn ask(
        &self,
        method: &'static str,
        params: Value,
        done: impl FnOnce(Answer) -> Done + 'static,
    ) {
        let (client, tx) = (self.client.clone(), self.done.clone());
        tokio::task::spawn_local(async move {
            let _ = tx.send(done(client.request(method, params).await));
        });
    }

    /// reads the human's unread mail past the last page, or again once the read in flight is back
    fn mail(&mut self) {
        if self.reading {
            self.again = true;
            return;
        }
        (self.reading, self.again) = (true, false);
        self.ask("inbox", json!({"after": self.after}), Done::Mail);
    }
}

/// runs until the human quits or `events` ends; `client` is bound as the human at a terminal
pub async fn run<B: Backend>(
    terminal: &mut Terminal<B>,
    events: &mut mpsc::UnboundedReceiver<Event>,
    client: Rc<Client>,
    model: &mut Model,
) -> Result<(), String> {
    let mut fleet = client.notifications();
    let (tx, mut done) = mpsc::unbounded_channel();
    let mut link = Link {
        client,
        done: tx,
        after: json!(0),
        reading: false,
        again: false,
    };
    link.ask("watch", json!({}), Done::Snapshot);
    if model.orch.is_some() {
        link.mail();
    }
    loop {
        terminal
            .draw(|frame| render::draw(frame, model))
            .map_err(|error| error.to_string())?;
        tokio::select! {
            line = fleet.recv() => {
                let Some(line) = line else {
                    return Err("the relay broker closed the connection".into());
                };
                let Ok(message) = serde_json::from_slice::<Value>(&line) else { continue };
                if message["method"] != "fleet" {
                    continue;
                }
                let event = &message["params"];
                let due = model.fleet(event);
                if event["type"] == "lagged" {
                    link.ask("watch", json!({}), Done::Snapshot);
                } else if due.snapshot {
                    link.ask("snapshot", json!({}), Done::Snapshot);
                }
                if due.mail && model.orch.is_some() {
                    link.mail();
                }
            }
            event = events.recv() => {
                let Some(event) = event else { return Ok(()) };
                let Event::Key(key) = event else { continue };
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                match model.key(key) {
                    Some(Action::Quit) => return Ok(()),
                    Some(Action::Picked) => link.mail(),
                    Some(Action::Send { to, text }) => {
                        let params = json!({"to": to, "body": text});
                        link.ask("send", params, move |answer| Done::Sent(text, answer));
                    }
                    Some(Action::Reply { ask, text }) => {
                        let params = json!({"to": ask.from, "body": text, "kind": "reply", "reply_to": ask.id, "thread": ask.thread});
                        link.ask("send", params, move |answer| Done::Answered(ask, text, answer));
                    }
                    None => {}
                }
            }
            Some(answer) = done.recv() => match answer {
                Done::Snapshot(Ok(snapshot)) => model.snapshot(&snapshot),
                Done::Mail(Ok(page)) => {
                    link.reading = false;
                    let messages = page["messages"].as_array().cloned().unwrap_or_default();
                    if !page["next"].is_null() {
                        link.after = page["next"].clone();
                    }
                    let seqs = model.mail(&messages);
                    if !seqs.is_empty() {
                        link.ask("ack", json!({"seqs": seqs}), Done::Acked);
                    }
                    if link.again || messages.len() >= INBOX_PAGE {
                        link.mail();
                    }
                }
                Done::Sent(text, Ok(_)) => model.sent(text),
                Done::Answered(ask, text, Ok(_)) => model.answered(&ask, text),
                Done::Acked(Ok(_)) => {}
                Done::Mail(Err(error)) => {
                    link.reading = false;
                    model.note(format!("reading your inbox failed: {}", error.message()));
                }
                Done::Snapshot(Err(error)) | Done::Acked(Err(error)) => {
                    model.note(error.message().to_owned());
                }
                Done::Sent(text, Err(error)) => {
                    model.note(format!("not sent ({}): {text}", error.message()));
                }
                Done::Answered(ask, text, Err(error)) => {
                    model.note(format!("answer to {} not sent ({}): {text}", ask.from, error.message()));
                }
            }
        }
    }
}
