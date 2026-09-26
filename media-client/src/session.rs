use std::time::Duration;

use media_protocol::{ClientCommand, ServerMessage, StateSnapshot};
use tokio::sync::{mpsc, watch};

use crate::{ArtworkFrame, ConnectionConfig, MediaClient};

// Retry transient session failures after two seconds to avoid a rapid reconnect loop.
const RECONNECT_DELAY: Duration = Duration::from_secs(2);

pub enum SessionEvent {
    Connecting,
    Connected,
    State(StateSnapshot),
    Artwork(ArtworkFrame),
    Disconnected(Option<String>),
}

pub struct MediaSession {
    commands: mpsc::UnboundedSender<ClientCommand>,
    config: watch::Sender<ConnectionConfig>,
    events: mpsc::UnboundedReceiver<SessionEvent>,
}

impl MediaSession {
    pub fn spawn(config: ConnectionConfig) -> Self {
        let (commands, command_receiver) = mpsc::unbounded_channel();
        let (config_sender, config_receiver) = watch::channel(config.clone());
        let (event_sender, events) = mpsc::unbounded_channel();
        tokio::spawn(run(config, config_receiver, command_receiver, event_sender));

        Self {
            commands,
            config: config_sender,
            events,
        }
    }

    pub fn send_command(&self, command: ClientCommand) -> bool {
        self.commands.send(command).is_ok()
    }

    pub fn set_config(&self, config: ConnectionConfig) {
        self.config.send_replace(config);
    }

    pub async fn receive(&mut self) -> Option<SessionEvent> {
        self.events.recv().await
    }
}

async fn run(
    mut config: ConnectionConfig,
    mut config_changes: watch::Receiver<ConnectionConfig>,
    mut commands: mpsc::UnboundedReceiver<ClientCommand>,
    events: mpsc::UnboundedSender<SessionEvent>,
) {
    loop {
        if events.send(SessionEvent::Connecting).is_err() {
            return;
        }

        let connection = MediaClient::connect(config.clone());
        tokio::pin!(connection);
        let mut client = tokio::select! {
            result = &mut connection => match result {
                Ok(client) => client,
                Err(error) => {
                    if events.send(SessionEvent::Disconnected(Some(error.to_string()))).is_err()
                        || !wait_to_retry(&mut config, &mut config_changes).await
                    {
                        return;
                    }
                    continue;
                }
            },
            changed = config_changes.changed() => {
                if changed.is_err() {
                    return;
                }
                config = config_changes.borrow_and_update().clone();
                continue;
            }
        };

        while commands.try_recv().is_ok() {}
        if events.send(SessionEvent::Connected).is_err() {
            return;
        }

        // Artwork arrives on server-initiated streams. Give it its own task: inside the select
        // below, an unfinished `accept_uni` future would be dropped whenever a state line wins
        // the race, losing the stream and with it the cover image.
        let mut artwork = client.artwork_receiver();
        let artwork_events = events.clone();
        let artwork_task = tokio::spawn(async move {
            loop {
                match artwork.receive_next().await {
                    Ok(frame) => {
                        if artwork_events.send(SessionEvent::Artwork(frame)).is_err() {
                            return;
                        }
                    }
                    Err(_) => return,
                }
            }
        });

        let mut disconnect_reason = None;
        let mut config_changed = false;
        loop {
            tokio::select! {
                incoming = client.receive_message() => match incoming {
                    Ok(Some(ServerMessage::State(snapshot))) => {
                        if events.send(SessionEvent::State(*snapshot)).is_err() {
                            return;
                        }
                    }
                    Ok(Some(ServerMessage::Error { message })) => {
                        disconnect_reason = Some(message);
                        break;
                    }
                    Ok(None) => break,
                    Err(error) => {
                        disconnect_reason = Some(error.to_string());
                        break;
                    }
                },
                command = commands.recv() => match command {
                    Some(command) => if let Err(error) = client.send_command(&command).await {
                        disconnect_reason = Some(error.to_string());
                        break;
                    },
                    None => {
                        artwork_task.abort();
                        return;
                    }
                },
                changed = config_changes.changed() => {
                    if changed.is_err() {
                        artwork_task.abort();
                        return;
                    }
                    config = config_changes.borrow_and_update().clone();
                    config_changed = true;
                    break;
                }
            }
        }
        artwork_task.abort();

        while commands.try_recv().is_ok() {}
        if events
            .send(SessionEvent::Disconnected(disconnect_reason))
            .is_err()
        {
            return;
        }
        if !config_changed && !wait_to_retry(&mut config, &mut config_changes).await {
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
            if changed.is_err() {
                false
            } else {
                *config = changes.borrow_and_update().clone();
                true
            }
        }
    }
}
