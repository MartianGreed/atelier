//! Terminal input and the event channel.
//!
//! Two producer threads feed one `mpsc` channel: a blocking reader for
//! terminal input, and a tick for animation. Agent workers push
//! [`Event::StateChanged`] through the same channel, so redraws are
//! event-driven rather than polled.

use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use crossterm::event::{self, Event as CtEvent};

use crate::key::Key;

/// Animation cadence for the busy spinner.
pub const TICK_INTERVAL: Duration = Duration::from_millis(150);

#[derive(Clone, Debug)]
pub enum Event {
    Key(Key),
    Mouse(crossterm::event::MouseEvent),
    Paste(String),
    Resize,
    Tick,
    /// The store changed underneath us — redraw.
    StateChanged,
    /// A session was created with an initial task that still needs dispatching.
    StartPendingTurn,
}

pub struct EventStream {
    rx: Receiver<Event>,
    tx: Sender<Event>,
}

impl EventStream {
    /// Start the reader and tick threads.
    pub fn spawn() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();

        {
            let tx = tx.clone();
            std::thread::Builder::new()
                .name("atelier-input".into())
                .spawn(move || loop {
                    match event::read() {
                        Ok(CtEvent::Key(k)) => {
                            if let Some(key) = Key::from_crossterm(k) {
                                if tx.send(Event::Key(key)).is_err() {
                                    return;
                                }
                            }
                        }
                        Ok(CtEvent::Mouse(m)) => {
                            if tx.send(Event::Mouse(m)).is_err() {
                                return;
                            }
                        }
                        Ok(CtEvent::Paste(text)) => {
                            if tx.send(Event::Paste(text)).is_err() {
                                return;
                            }
                        }
                        Ok(CtEvent::Resize(_, _)) => {
                            if tx.send(Event::Resize).is_err() {
                                return;
                            }
                        }
                        Ok(_) => {}
                        // The terminal went away; nothing left to read.
                        Err(_) => return,
                    }
                })
                .expect("spawn input thread");
        }

        {
            let tx = tx.clone();
            std::thread::Builder::new()
                .name("atelier-tick".into())
                .spawn(move || loop {
                    std::thread::sleep(TICK_INTERVAL);
                    if tx.send(Event::Tick).is_err() {
                        return;
                    }
                })
                .expect("spawn tick thread");
        }

        Self { rx, tx }
    }

    /// A handle other threads can use to wake the loop.
    pub fn sender(&self) -> Sender<Event> {
        self.tx.clone()
    }

    pub fn next(&self) -> Option<Event> {
        self.rx.recv().ok()
    }

    /// Drain anything already queued, so a burst of ticks or state changes
    /// collapses into a single redraw.
    pub fn drain_pending(&self) -> Vec<Event> {
        self.rx.try_iter().collect()
    }
}
