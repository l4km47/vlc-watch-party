//! One stay in a room: the server connection, the player, and what the window shows.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior, interval, sleep_until, timeout};
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};

use crate::clock::ServerClock;
use crate::follow::Follower;
use crate::invite::Invite;
use crate::now_ms;
use crate::player::{Command, PlayState, Player, Tracked};
use crate::protocol::{self, ClientMessage, CreateRoom, ErrorCode, Playback, ServerMessage, Status};
use crate::vlc;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const TICK: Duration = Duration::from_millis(100);
const CONNECT_LIMIT: Duration = Duration::from_secs(10);
/// The server answers pings, so this much silence means the connection is dead.
const SILENCE_LIMIT: f64 = 15_000.0;
const HEARTBEAT: f64 = 2000.0;
/// A jump this far from what guests expect is the host seeking.
const HOST_JUMP: f64 = 200.0;
/// Lets the host reconnect without stopping everyone's film.
const HOST_GRACE: f64 = 4000.0;
/// About three minutes, given the growing delay between tries.
const REJOIN_TRIES: u32 = 20;
const MAX_MESSAGE: usize = 256 * 1024;
/// More than any sensible server allows, so a bad one cannot flood the window.
const MAX_PEOPLE: usize = 64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileInfo {
    pub name: String,
    pub size: u64,
    /// In ms.
    pub length: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Profile {
    name: String,
    file: Option<FileInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileMatch {
    Same,
    /// Same length, so it should stay in step, but not the identical file.
    OtherCopy,
    Different,
}

pub fn compare(host: &FileInfo, other: &FileInfo) -> FileMatch {
    if (host.length - other.length).abs() > 2000.0 {
        FileMatch::Different
    } else if host.size == other.size {
        FileMatch::Same
    } else {
        FileMatch::OtherCopy
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub id: u64,
    pub me: bool,
    pub host: bool,
    pub name: String,
    pub file: Option<FileInfo>,
    pub state: Status,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Connection {
    Connecting,
    Connected,
    Reconnecting,
    /// Final: the session is over.
    Ended(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerStatus {
    None,
    Opening,
    Open,
}

/// Everything the window needs to draw a room.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub connection: Connection,
    pub people: Vec<Person>,
    pub player: PlayerStatus,
    pub following: bool,
    pub host_playing: bool,
    /// The last thing that went wrong with the player.
    pub problem: Option<String>,
}

enum Request {
    Open { video: PathBuf, subtitle: Option<PathBuf> },
    Attach(Player, FileInfo),
    Follow(bool),
}

/// Dropping this leaves the room. VLC stays open.
pub struct Session {
    requests: mpsc::UnboundedSender<Request>,
    pub view: watch::Receiver<View>,
}

impl Session {
    /// Needs a running tokio runtime. A host key makes this the room's host.
    pub fn start(invite: Invite, host_key: Option<String>, name: &str) -> Self {
        let view = View {
            connection: Connection::Connecting,
            people: vec![],
            player: PlayerStatus::None,
            following: true,
            host_playing: false,
            problem: None,
        };
        let (view_tx, view_rx) = watch::channel(view);
        let (requests, requests_rx) = mpsc::unbounded_channel();
        let room = Room {
            invite,
            host_key,
            profile: Profile { name: clean(name, 40), file: None },
            view: view_tx,
            clock: ServerClock::default(),
            player: None,
            follower: Follower::default(),
            playback: None,
            sent: None,
            host_left: None,
            status: Status::Waiting,
            reported: Status::Waiting,
            reported_at: 0.0,
            joined: false,
            failures: 0,
        };
        tokio::spawn(room.run(requests_rx));
        Self { requests, view: view_rx }
    }

    pub fn open(&self, video: PathBuf, subtitle: Option<PathBuf>) {
        let _ = self.requests.send(Request::Open { video, subtitle });
    }

    /// Uses a player that is already running instead of starting VLC.
    pub fn attach(&self, player: Player, file: FileInfo) {
        let _ = self.requests.send(Request::Attach(player, file));
    }

    pub fn follow(&self, on: bool) {
        let _ = self.requests.send(Request::Follow(on));
    }
}

/// Text from other people: drop control and direction-changing characters and limit the length.
fn clean(text: &str, max: usize) -> String {
    let hidden = |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
    // Joiners are needed to write Sinhala, Hindi, Persian and emoji correctly.
    text.chars().filter(|&c| matches!(c, '\u{200c}' | '\u{200d}') || !hidden(c)).take(max).collect::<String>().trim().to_owned()
}

fn clean_file(file: FileInfo) -> Option<FileInfo> {
    file.length.is_finite().then(|| FileInfo { name: clean(&file.name, 160), ..file })
}

struct Room {
    invite: Invite,
    host_key: Option<String>,
    profile: Profile,
    view: watch::Sender<View>,
    clock: ServerClock,
    player: Option<Player>,
    follower: Follower,
    /// The host's latest state, for guests.
    playback: Option<Playback>,
    /// What we last told guests and when, for the host.
    sent: Option<(Playback, f64)>,
    host_left: Option<f64>,
    status: Status,
    reported: Status,
    reported_at: f64,
    /// Whether we have been in the room at all.
    joined: bool,
    /// Connection attempts since we were last in the room.
    failures: u32,
}

enum Lost {
    Retry,
    Fatal(String),
}

impl Room {
    async fn run(mut self, mut requests: mpsc::UnboundedReceiver<Request>) {
        let (opened_tx, mut opened) = mpsc::unbounded_channel();
        let mut opening: Option<tokio::task::AbortHandle> = None;
        let mut tick = interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut socket: Option<Socket> = None;
        let mut retry_at = Instant::now();
        let mut heard = 0.0;
        let mut pinged = 0.0;
        let mut pings = 0;
        let mut connecting = Some(Box::pin(connect(self.invite.clone(), self.host_key.clone())));

        loop {
            let lost = tokio::select! {
                request = requests.recv() => match request {
                    // The window is gone. Leave the player at normal speed.
                    None => {
                        self.command(Command::Rate(1.0));
                        return;
                    }
                    Some(Request::Open { video, subtitle }) => {
                        if let Some(old) = opening.take() { old.abort(); }
                        self.view.send_modify(|v| { v.player = PlayerStatus::Opening; v.problem = None; });
                        let done = opened_tx.clone();
                        opening = Some(tokio::spawn(async move {
                            let result = vlc::open(&video, subtitle.as_deref()).await.map(|player| {
                                let info = describe(&video, &player);
                                (player, info)
                            });
                            let _ = done.send(result);
                        }).abort_handle());
                        None
                    }
                    Some(Request::Attach(player, file)) => self.use_player(player, file, &mut socket).await,
                    Some(Request::Follow(on)) => {
                        self.follower = Follower::default();
                        self.view.send_modify(|v| v.following = on);
                        if !on { self.command(Command::Rate(1.0)); }
                        None
                    }
                },
                Some(result) = opened.recv() => match result {
                    Ok((player, file)) => self.use_player(player, file, &mut socket).await,
                    Err(problem) => {
                        let status = if self.player.is_some() { PlayerStatus::Open } else { PlayerStatus::None };
                        self.view.send_modify(|v| { v.player = status; v.problem = Some(problem); });
                        None
                    }
                },
                result = async { connecting.as_mut().unwrap().await }, if connecting.is_some() => {
                    connecting = None;
                    match result {
                        Ok(mut new) => {
                            let hello = ClientMessage::Hello {
                                v: protocol::VERSION,
                                room: self.invite.room(),
                                join_key: self.invite.join_key(),
                                host_key: self.host_key.clone(),
                                profile: self.sealed_profile(),
                            };
                            heard = now_ms();
                            pinged = 0.0;
                            pings = 0;
                            // The server may have restarted with a different clock.
                            self.clock = ServerClock::default();
                            match send(&mut new, &hello).await {
                                Ok(()) => { socket = Some(new); None }
                                Err(lost) => Some(lost),
                            }
                        }
                        Err(lost) => Some(lost),
                    }
                }
                message = async { socket.as_mut().unwrap().next().await }, if socket.is_some() => {
                    heard = now_ms();
                    match message {
                        Some(Ok(Message::Text(text))) => match serde_json::from_str(&text) {
                            Ok(message) => {
                                // Act on the host's change now, not at the next tick.
                                if matches!(message, ServerMessage::Playback(_)) { tick.reset_immediately(); }
                                self.receive(message, heard)
                            }
                            // From a newer server; anything essential would fail elsewhere.
                            Err(_) => None,
                        },
                        Some(Ok(Message::Close(_)) | Err(_)) | None => Some(Lost::Retry),
                        Some(Ok(_)) => None,
                    }
                }
                () = sleep_until(retry_at), if socket.is_none() && connecting.is_none() => {
                    connecting = Some(Box::pin(connect(self.invite.clone(), self.host_key.clone())));
                    None
                }
                _ = tick.tick() => {
                    let now = now_ms();
                    let mut messages = self.tick(now, socket.is_some());
                    // Several quick pings settle the clock, then an occasional one keeps it right.
                    let gap = if pings < 10 { 200.0 } else { 4000.0 };
                    if now - pinged > gap {
                        pinged = now;
                        pings += 1;
                        messages.push(ClientMessage::Ping { t: now });
                    }
                    match &mut socket {
                        Some(_) if now - heard > SILENCE_LIMIT => Some(Lost::Retry),
                        Some(socket) => send_all(socket, &messages).await,
                        None => None,
                    }
                }
            };

            match lost {
                None => {}
                Some(Lost::Fatal(reason)) => {
                    self.command(Command::Rate(1.0));
                    self.view.send_modify(|v| v.connection = Connection::Ended(reason));
                    return;
                }
                Some(Lost::Retry) => {
                    socket = None;
                    connecting = None;
                    self.sent = None;
                    self.failures += 1;
                    // 0.5 s doubling to 10 s, spread out so a restart is not a stampede.
                    let base = 500.0 * f64::from(1u32 << self.failures.min(5).saturating_sub(1));
                    let spread = 0.7 + 0.6 * f64::from(crate::invite::random::<1>()[0]) / 255.0;
                    retry_at = Instant::now() + Duration::from_secs_f64((base.min(10_000.0) * spread) / 1000.0);
                    self.view.send_modify(|v| {
                        if v.connection != Connection::Connecting { v.connection = Connection::Reconnecting; }
                    });
                }
            }
        }
    }

    async fn use_player(&mut self, player: Player, file: FileInfo, socket: &mut Option<Socket>) -> Option<Lost> {
        // One window at a time: close the one this replaces.
        self.command(Command::Quit);
        self.player = Some(player);
        self.follower = Follower::default();
        self.sent = None;
        self.set_file(Some(file));
        self.view.send_modify(|v| { v.player = PlayerStatus::Open; v.problem = None; });
        let message = ClientMessage::Profile { profile: self.sealed_profile() };
        match socket {
            Some(socket) => send(socket, &message).await.err(),
            None => None,
        }
    }

    fn set_file(&mut self, file: Option<FileInfo>) {
        self.profile.file = file.clone().and_then(clean_file);
        self.view.send_modify(|v| {
            if let Some(me) = v.people.iter_mut().find(|p| p.me) { me.file = file; }
        });
    }

    fn sealed_profile(&self) -> String {
        self.invite.seal(&serde_json::to_vec(&self.profile).expect("plain data"))
    }

    fn command(&self, command: Command) {
        if let Some(player) = &self.player {
            // Full only if VLC hangs, and then the next tick decides afresh.
            let _ = player.commands.try_send(command);
        }
    }

    fn receive(&mut self, message: ServerMessage, now: f64) -> Option<Lost> {
        match message {
            ServerMessage::Welcome { me, now: server, members, playback } => {
                // Good enough until the first ping returns.
                self.clock.add(now - 1000.0, server, now);
                self.follower = Follower::default();
                self.reported = Status::Waiting;
                self.joined = true;
                self.failures = 0;
                self.host_left = (!members.iter().any(|m| m.host)).then_some(now);
                self.playback = playback.map(sensible);
                let people = members.into_iter().take(MAX_PEOPLE).map(|m| self.person(m, me)).collect();
                self.view.send_modify(|v| {
                    v.connection = Connection::Connected;
                    v.people = people;
                });
            }
            ServerMessage::Member { member } => {
                if member.host { self.host_left = None; }
                let person = self.person(member, u64::MAX);
                self.view.send_modify(|v| {
                    if let Some(known) = v.people.iter_mut().find(|p| p.id == person.id) {
                        *known = person;
                    } else if v.people.len() < MAX_PEOPLE {
                        v.people.push(person);
                    }
                });
            }
            ServerMessage::Left { id } => {
                if self.view.borrow().people.iter().any(|p| p.id == id && p.host) { self.host_left = Some(now); }
                self.view.send_modify(|v| v.people.retain(|p| p.id != id));
            }
            ServerMessage::Pong { t, now: server } => self.clock.add(t, server, now),
            ServerMessage::Playback(playback) => self.playback = Some(sensible(playback)),
            ServerMessage::Error { code } => return Some(match code {
                ErrorCode::InvalidInvite if self.host_key.is_some() => Lost::Retry,
                // After a server restart the room is missing until the host is back.
                ErrorCode::InvalidInvite if self.joined && self.failures < REJOIN_TRIES => Lost::Retry,
                ErrorCode::InvalidInvite => Lost::Fatal("This party has ended, or the invite is wrong.".to_owned()),
                ErrorCode::RoomFull => Lost::Fatal("This party is full.".to_owned()),
                ErrorCode::Replaced => Lost::Fatal("You joined as host from somewhere else.".to_owned()),
                ErrorCode::InvalidMessage => Lost::Fatal("This app and the server do not match. Update the app.".to_owned()),
                ErrorCode::TooFast | ErrorCode::Busy => Lost::Retry,
            }),
        }
        None
    }

    fn person(&self, member: protocol::Member, me: u64) -> Person {
        let profile: Profile = self.invite.open(&member.profile).and_then(|json| serde_json::from_slice(&json).ok()).unwrap_or_default();
        let name = clean(&profile.name, 40);
        Person {
            id: member.id,
            me: member.id == me,
            host: member.host,
            name: if name.is_empty() { "Someone".to_owned() } else { name },
            file: profile.file.and_then(clean_file),
            state: member.state,
        }
    }

    fn tick(&mut self, now: f64, online: bool) -> Vec<ClientMessage> {
        let mut messages = vec![];
        // The channel closes when VLC does.
        if self.player.as_ref().is_some_and(|p| p.readings.has_changed().is_err()) {
            self.player = None;
            self.set_file(None);
            self.view.send_modify(|v| {
                if v.player == PlayerStatus::Open { v.player = PlayerStatus::None; }
                v.problem = Some("VLC was closed. Open the video again to continue.".to_owned());
            });
            messages.push(ClientMessage::Profile { profile: self.sealed_profile() });
        }
        let tracked = self.player.as_ref().map(|p| p.readings.borrow().clone());

        if self.host_key.is_some() {
            self.status = if tracked.is_some() { Status::Synced } else { Status::Waiting };
            if online { messages.extend(self.lead(tracked, now)); }
        } else {
            self.status = self.trail(tracked, now);
        }

        if online && self.status != self.reported && now - self.reported_at > 1000.0 {
            self.reported = self.status;
            self.reported_at = now;
            messages.push(ClientMessage::Status { state: self.status });
        }
        let (status, playing) = (self.status, match self.host_key {
            Some(_) => self.sent.is_some_and(|(p, _)| p.playing),
            None => self.playback.is_some_and(|p| p.playing),
        });
        self.view.send_if_modified(|v| {
            let mut changed = std::mem::replace(&mut v.host_playing, playing) != playing;
            if let Some(me) = v.people.iter_mut().find(|p| p.me) {
                changed |= std::mem::replace(&mut me.state, status) != status;
            }
            changed
        });
        messages
    }

    /// Host: tell guests at once when something changes, and every two seconds regardless.
    fn lead(&mut self, tracked: Option<Tracked>, now: f64) -> Option<ClientMessage> {
        let at = self.clock.to_server(now)?;
        let last = self.sent;
        let mut playback = match &tracked {
            Some(t) if !matches!(t.reading.state, PlayState::Loading | PlayState::Stopped) => Playback {
                playing: t.reading.state == PlayState::Playing,
                position: t.position(now),
                rate: t.reading.rate,
                at,
            },
            // VLC closed or between files: hold guests where they are.
            _ => {
                let (last, _) = last?;
                Playback { playing: false, position: crate::follow::target_position(&last, at), rate: last.rate, at }
            }
        };
        playback.rate = playback.rate.clamp(0.25, 4.0);
        let news = last.is_none_or(|(last, _)| {
            last.playing != playback.playing
                || (last.rate - playback.rate).abs() > 0.001
                || (crate::follow::target_position(&last, at) - playback.position).abs() > HOST_JUMP
        });
        if !news && last.is_some_and(|(_, sent)| now - sent < HEARTBEAT) {
            return None;
        }
        self.sent = Some((playback, now));
        Some(ClientMessage::Playback(playback))
    }

    /// Guest: do whatever keeps the player with the host.
    fn trail(&mut self, tracked: Option<Tracked>, now: f64) -> Status {
        let following = self.view.borrow().following;
        let (Some(tracked), Some(mut host), Some(server)) = (tracked, self.playback, self.clock.to_server(now)) else {
            return Status::Waiting;
        };
        if !following {
            return Status::Away;
        }
        if self.host_left.is_some_and(|since| now - since > HOST_GRACE) && host.playing {
            host = Playback { playing: false, position: crate::follow::target_position(&host, server), at: server, ..host };
            self.playback = Some(host);
        }
        let (status, commands) = self.follower.tick(&host, &tracked, now, server);
        for command in commands {
            self.command(command);
        }
        status
    }
}

/// Keeps values from the server within what a real host can send.
fn sensible(playback: Playback) -> Playback {
    Playback { position: playback.position.clamp(0.0, 3.6e8), rate: playback.rate.clamp(0.25, 4.0), ..playback }
}

fn describe(video: &Path, player: &Player) -> FileInfo {
    FileInfo {
        name: video.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        size: std::fs::metadata(video).map_or(0, |m| m.len()),
        length: player.readings.borrow().reading.length,
    }
}

async fn connect(invite: Invite, host_key: Option<String>) -> Result<Socket, Lost> {
    if let Some(host_key) = host_key {
        // Harmless when the room exists, and brings it back after a server restart.
        let url = invite.create_url();
        let body = CreateRoom { room: invite.room(), join_key: invite.join_key(), host_key };
        let status = tokio::task::spawn_blocking(move || {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_global(Some(CONNECT_LIMIT))
                .max_redirects(0)
                .http_status_as_error(false)
                .build()
                .into();
            agent.post(url.as_str()).send_json(&body).map(|response| response.status().as_u16())
        }).await;
        match status {
            Ok(Ok(200 | 201)) => {}
            Ok(Ok(400 | 404 | 405)) => return Err(Lost::Fatal("That address is not a watch party server.".to_owned())),
            Ok(Ok(409)) => return Err(Lost::Fatal("The server refused to open this party. Create a new one.".to_owned())),
            _ => return Err(Lost::Retry),
        }
    }
    let config = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    match timeout(CONNECT_LIMIT, connect_async_with_config(invite.socket_url().as_str(), Some(config), true)).await {
        Ok(Ok((socket, _))) => Ok(socket),
        _ => Err(Lost::Retry),
    }
}

async fn send(socket: &mut Socket, message: &ClientMessage) -> Result<(), Lost> {
    let text = serde_json::to_string(message).expect("plain data");
    match timeout(CONNECT_LIMIT, socket.send(Message::text(text))).await {
        Ok(Ok(())) => Ok(()),
        _ => Err(Lost::Retry),
    }
}

async fn send_all(socket: &mut Socket, messages: &[ClientMessage]) -> Option<Lost> {
    for message in messages {
        if let Err(lost) = send(socket, message).await {
            return Some(lost);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_others_are_cleaned() {
        assert_eq!(clean(" Sam\u{202e}\n\u{7} ", 40), "Sam");
        assert_eq!(clean("ශ්‍රී", 40), "ශ්‍රී");
        assert_eq!(clean(&"x".repeat(100), 40).len(), 40);
    }

    #[test]
    fn files_are_compared_by_length_then_size() {
        let file = |size, length| FileInfo { name: String::new(), size, length };
        assert_eq!(compare(&file(5, 1000.0), &file(5, 1000.0)), FileMatch::Same);
        assert_eq!(compare(&file(5, 1000.0), &file(6, 1900.0)), FileMatch::OtherCopy);
        assert_eq!(compare(&file(5, 1000.0), &file(5, 9000.0)), FileMatch::Different);
    }
}
