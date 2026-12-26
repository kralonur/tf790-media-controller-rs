use std::{io, time::Duration};

use media_protocol::{ClientCommand, LyricLine, ServerMessage, StateSnapshot};
use tokio::{
    sync::{mpsc, watch},
    task::{JoinHandle, JoinSet},
};

use crate::{
    ArtworkFrame, ClientResult, ConnectionConfig, FirmwareUpdate, search::Search,
    update::ReadRootfs,
};

// Retry transient failures after two seconds, without spinning on an unavailable host.
const RECONNECT_DELAY: Duration = Duration::from_secs(2);
// The first authenticated state may take longer: the host first asks its players.
const FIRST_STATE_TIMEOUT: Duration = Duration::from_secs(10);
// Four events cap queued two-megabyte artwork frames on the 256 MB panel.
const EVENT_QUEUE_CAPACITY: usize = 4;
// Queue short control bursts without retaining an unlimited backlog of stale commands.
const COMMAND_QUEUE_CAPACITY: usize = 32;

pub enum SessionEvent {
    Connecting,
    Connected,
    State(Box<StateSnapshot>),
    Artwork(ArtworkFrame),
    Firmware(ClientResult<FirmwareUpdate>),
    /// Timed lyrics for the track in the last state.
    Lyrics(Vec<LyricLine>),
    Error(String),
    Disconnected(Option<String>),
}

// Where to connect, and whether to do so at once or at the next regular attempt. Every new target
// has a higher number, which its events carry.
#[derive(Clone)]
struct Target {
    config: ConnectionConfig,
    at_once: bool,
    number: u64,
}

#[derive(Clone)]
struct Events {
    sender: mpsc::Sender<(u64, SessionEvent)>,
    number: u64,
}

impl Events {
    async fn send(&self, event: SessionEvent) -> Result<(), ()> {
        self.sender.send((self.number, event)).await.map_err(|_| ())
    }

    async fn closed(&self) {
        self.sender.closed().await;
    }
}

pub struct MediaSession {
    commands: mpsc::Sender<ClientCommand>,
    target: watch::Sender<Target>,
    events: mpsc::Receiver<(u64, SessionEvent)>,
    task: JoinHandle<()>,
}

impl MediaSession {
    pub fn spawn(config: ConnectionConfig) -> Self {
        Self::start(config, None)
    }

    /// Only installed touchscreen panels opt in. The callback takes a read-only
    /// snapshot and is never used to install anything.
    pub fn updatable(config: ConnectionConfig, read_rootfs: ReadRootfs) -> Self {
        Self::start(config, Some(read_rootfs))
    }

    fn start(config: ConnectionConfig, read_rootfs: Option<ReadRootfs>) -> Self {
        let (commands, command_receiver) = mpsc::channel(COMMAND_QUEUE_CAPACITY);
        let (target, target_receiver) = watch::channel(Target {
            config: config.clone(),
            at_once: true,
            number: 0,
        });
        let (sender, events) = mpsc::channel(EVENT_QUEUE_CAPACITY);
        let task = tokio::spawn(run(
            config,
            target_receiver,
            command_receiver,
            Events { sender, number: 0 },
            read_rootfs,
        ));
        Self {
            commands,
            target,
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

    /// Drop any current connection and connect here instead.
    pub fn set_config(&self, config: ConnectionConfig) {
        self.set_target(config, true);
    }

    /// After a `Disconnected`, make the next attempt here. It still waits for the usual delay, so
    /// alternating between two dead links does not turn into a busy loop.
    pub fn retry_with(&self, config: ConnectionConfig) {
        self.set_target(config, false);
    }

    fn set_target(&self, config: ConnectionConfig, at_once: bool) {
        self.target.send_modify(|target| {
            *target = Target {
                config,
                at_once,
                number: target.number + 1,
            };
        });
    }

    /// The next event of the current target. What the one before it left in the queue is dropped:
    /// its failure must not be taken for a failure of the link that replaced it.
    pub async fn receive(&mut self) -> Option<SessionEvent> {
        loop {
            let (number, event) = self.events.recv().await?;
            if number == self.target.borrow().number {
                return Some(event);
            }
        }
    }
}

impl Drop for MediaSession {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn run(
    mut config: ConnectionConfig,
    mut targets: watch::Receiver<Target>,
    mut commands: mpsc::Receiver<ClientCommand>,
    mut events: Events,
    read_rootfs: Option<ReadRootfs>,
) {
    let mut search = Search::default();
    loop {
        if events.send(SessionEvent::Connecting).await.is_err() {
            return;
        }
        // Never replay commands from a dead connection against a newly selected player.
        while commands.try_recv().is_ok() {}
        let attempted = config.clone();
        let connection = tokio::time::timeout(
            attempted.connect_timeout,
            search.connect(attempted, read_rootfs.is_some()),
        );
        tokio::pin!(connection);
        let mut client = tokio::select! {
            result = &mut connection => match result.unwrap_or_else(|_| {
                let port = config.port;
                Err(io::Error::new(io::ErrorKind::TimedOut, format!("no answer from the PC; is the media host running there, and UDP port {port} open?")).into())
            }) {
                Ok(client) => client,
                Err(error) => {
                    let reason = error.to_string();
                    if events.send(SessionEvent::Disconnected(Some(reason))).await.is_err()
                        || !wait_to_retry(&mut config, &mut events.number, &mut targets).await { return; }
                    continue;
                }
            },
            changed = targets.changed() => {
                if changed.is_err() { return; }
                Target { config, number: events.number, .. } = targets.borrow_and_update().clone();
                continue;
            },
            () = events.closed() => return,
        };

        // A separate task owns each in-flight artwork read. JoinSet aborts it on every exit,
        // including dropping the session, so select cancellation cannot lose a cover stream.
        let mut transfers = JoinSet::new();
        let mut artwork = client.artwork_receiver();
        let artwork_events = events.clone();
        transfers.spawn(async move {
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
        let first_state_deadline = tokio::time::Instant::now() + FIRST_STATE_TIMEOUT;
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
                            if let Some(read) = read_rootfs {
                                let connection = client.connection.clone();
                                let events = events.clone();
                                transfers.spawn(async move {
                                    let result = FirmwareUpdate::receive(&connection, read).await;
                                    if connection.close_reason().is_none() {
                                        let _ = events.send(SessionEvent::Firmware(result)).await;
                                    }
                                });
                            }
                        }
                        if events.send(SessionEvent::State(snapshot)).await.is_err() { return; }
                    },
                    Ok(Some(ServerMessage::Lyrics { lines })) => {
                        if events.send(SessionEvent::Lyrics(lines)).await.is_err() { return; }
                    },
                    Ok(Some(ServerMessage::Error { message })) if connected => {
                        if events.send(SessionEvent::Error(message)).await.is_err() { return; }
                    },
                    Ok(Some(ServerMessage::Error { message })) => { reason = Some(message); break; },
                    Ok(None) => break,
                    Err(error) => {
                        reason = Some(client.ending().map_or_else(|| error.to_string(), str::to_owned));
                        break;
                    },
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
                changed = targets.changed() => {
                    if changed.is_err() { return; }
                    Target { config, number: events.number, .. } = targets.borrow_and_update().clone();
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
        drop(transfers);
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
            || !wait_to_retry(&mut config, &mut events.number, &mut targets).await
        {
            return;
        }
    }
}

async fn wait_to_retry(
    config: &mut ConnectionConfig,
    number: &mut u64,
    targets: &mut watch::Receiver<Target>,
) -> bool {
    let delay = tokio::time::sleep(RECONNECT_DELAY);
    tokio::pin!(delay);
    loop {
        tokio::select! {
            () = &mut delay => return true,
            changed = targets.changed() => {
                if changed.is_err() {
                    return false;
                }
                let target = targets.borrow_and_update().clone();
                *config = target.config;
                *number = target.number;
                if target.at_once {
                    return true;
                }
            }
        }
    }
}
