use std::{io, time::Duration};

use media_protocol::{ClientCommand, ServerMessage, StateSnapshot};
use tokio::{
    sync::{mpsc, watch},
    task::{JoinHandle, JoinSet},
};

use crate::{ArtworkFrame, ClientResult, ConnectionConfig, MediaClient};

// Retry transient failures after two seconds, without spinning on an unavailable host.
const RECONNECT_DELAY: Duration = Duration::from_secs(2);
// Bound both the handshake and the wait for the first authenticated state.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
// Four events cap queued two-megabyte artwork frames on the 256 MB panel.
const EVENT_QUEUE_CAPACITY: usize = 4;
// Queue short control bursts without retaining an unlimited backlog of stale commands.
const COMMAND_QUEUE_CAPACITY: usize = 32;

pub enum SessionEvent {
    Connecting,
    Connected,
    State(StateSnapshot),
    Artwork(ArtworkFrame),
    Error(String),
    Disconnected(Option<String>),
}

pub struct MediaSession {
    commands: mpsc::Sender<ClientCommand>,
    config: watch::Sender<ConnectionConfig>,
    events: mpsc::Receiver<SessionEvent>,
    task: JoinHandle<()>,
}

impl MediaSession {
    pub fn spawn(config: ConnectionConfig) -> Self {
        let (commands, command_receiver) = mpsc::channel(COMMAND_QUEUE_CAPACITY);
        let (config_sender, config_receiver) = watch::channel(config.clone());
        let (event_sender, events) = mpsc::channel(EVENT_QUEUE_CAPACITY);
        let task = tokio::spawn(run(config, config_receiver, command_receiver, event_sender));
        Self {
            commands,
            config: config_sender,
            events,
            task,
        }
    }

    pub fn send_command(&self, command: ClientCommand) -> ClientResult<()> {
        self.commands.try_send(command).map_err(|error| {
            let (kind, message) = match error {
                mpsc::error::TrySendError::Full(_) => (
                    io::ErrorKind::WouldBlock,
                    "control queue is full; try again",
                ),
                mpsc::error::TrySendError::Closed(_) => {
                    (io::ErrorKind::BrokenPipe, "media session stopped")
                }
            };
            io::Error::new(kind, message).into()
        })
    }

    pub fn set_config(&self, config: ConnectionConfig) {
        self.config.send_replace(config);
    }

    pub async fn receive(&mut self) -> Option<SessionEvent> {
        self.events.recv().await
    }
}

impl Drop for MediaSession {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn run(
    mut config: ConnectionConfig,
    mut config_changes: watch::Receiver<ConnectionConfig>,
    mut commands: mpsc::Receiver<ClientCommand>,
    events: mpsc::Sender<SessionEvent>,
) {
    loop {
        if events.send(SessionEvent::Connecting).await.is_err() {
            return;
        }
        // Never replay commands from a dead connection against a newly selected player.
        while commands.try_recv().is_ok() {}
        let connection =
            tokio::time::timeout(CONNECT_TIMEOUT, MediaClient::connect(config.clone()));
        tokio::pin!(connection);
        let mut client = tokio::select! {
            result = &mut connection => match result.unwrap_or_else(|_| {
                Err(io::Error::new(io::ErrorKind::TimedOut, "connection timed out; check the endpoint and network").into())
            }) {
                Ok(client) => client,
                Err(error) => {
                    let reason = error.to_string();
                    if events.send(SessionEvent::Disconnected(Some(reason))).await.is_err()
                        || !wait_to_retry(&mut config, &mut config_changes).await { return; }
                    continue;
                }
            },
            changed = config_changes.changed() => {
                if changed.is_err() { return; }
                config = config_changes.borrow_and_update().clone();
                continue;
            },
            () = events.closed() => return,
        };

        // A separate task owns each in-flight artwork read. JoinSet aborts it on every exit,
        // including dropping the session, so select cancellation cannot lose a cover stream.
        let mut artwork_tasks = JoinSet::new();
        let mut artwork = client.artwork_receiver();
        let artwork_events = events.clone();
        artwork_tasks.spawn(async move {
            while let Ok(frame) = artwork.receive_next().await {
                if artwork_events
                    .send(SessionEvent::Artwork(frame))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        });
        let first_state_deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
        let mut connected = false;
        let mut reason = None;
        let mut config_changed = false;
        loop {
            tokio::select! {
                incoming = client.receive_message() => match incoming {
                    Ok(Some(ServerMessage::State(snapshot))) => {
                        if !connected {
                            connected = true;
                            while commands.try_recv().is_ok() {}
                            if events.send(SessionEvent::Connected).await.is_err() { return; }
                        }
                        if events.send(SessionEvent::State(*snapshot)).await.is_err() { return; }
                    },
                    Ok(Some(ServerMessage::Error { message })) if connected => {
                        if events.send(SessionEvent::Error(message)).await.is_err() { return; }
                    },
                    Ok(Some(ServerMessage::Error { message })) => { reason = Some(message); break; },
                    Ok(None) => break,
                    Err(error) => { reason = Some(error.to_string()); break; },
                },
                command = commands.recv() => match command {
                    Some(command) if connected => {
                        if let Err(error) = client.send_command(&command).await {
                            reason = Some(error.to_string());
                            break;
                        }
                    },
                    Some(_) => {},
                    None => return,
                },
                changed = config_changes.changed() => {
                    if changed.is_err() { return; }
                    config = config_changes.borrow_and_update().clone();
                    config_changed = true;
                    break;
                },
                () = tokio::time::sleep_until(first_state_deadline), if !connected => {
                    reason = Some("host did not send an authenticated state in time".to_owned());
                    break;
                },
                () = events.closed() => return,
            }
        }
        drop(artwork_tasks);
        drop(client);
        // Switching endpoints is not a failure: Connecting follows at once, and a Disconnected
        // without a reason would erase the UI's own message about the switch.
        if config_changed {
            continue;
        }
        if events
            .send(SessionEvent::Disconnected(reason))
            .await
            .is_err()
            || !wait_to_retry(&mut config, &mut config_changes).await
        {
            return;
        }
    }
}

async fn wait_to_retry(
    config: &mut ConnectionConfig,
    changes: &mut watch::Receiver<ConnectionConfig>,
) -> bool {
    tokio::select! {
        () = tokio::time::sleep(RECONNECT_DELAY) => true,
        changed = changes.changed() => {
            if changed.is_err() { false } else {
                *config = changes.borrow_and_update().clone();
                true
            }
        }
    }
}
