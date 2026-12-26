//! Real sessions against the real server (needs Node and `npm ci` in `server/`), with simulated players.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command as Process, Stdio};
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep};
use watchparty_core::invite::{Invite, parse_server};
use watchparty_core::now_ms;
use watchparty_core::player::{Command, PlayState, Player, Reading, Tracked};
use watchparty_core::protocol::Status;
use watchparty_core::session::{Connection, FileInfo, PlayerStatus, Session, View};

struct Server {
    process: Child,
    port: u16,
}

impl Server {
    fn start(port: u16) -> Self {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server");
        let mut process = Process::new("node")
            .arg("src/main.ts")
            .current_dir(folder)
            .env("PORT", port.to_string())
            .stdout(Stdio::piped())
            .spawn()
            .expect("Node is needed for this test");
        let mut line = String::new();
        BufReader::new(process.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let port = line.trim().rsplit(' ').next().and_then(|p| p.parse().ok()).expect("run `npm ci` in server/ first");
        Self { process, port }
    }

    fn invite(&self) -> (Invite, String) {
        Invite::new(parse_server(&format!("http://127.0.0.1:{}", self.port)).unwrap())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// Behaves like VLC: refreshes its clock every 250 ms and is slow to start after a seek.
struct Fake {
    truth: watch::Receiver<(f64, PlayState)>,
    user: mpsc::Sender<Command>,
}

fn fake(start: f64) -> (Fake, Player) {
    let first = Reading { state: PlayState::Paused, position: start, length: 7_200_000.0, rate: 1.0, uri: String::new() };
    let (readings, readings_rx) = watch::channel(Tracked::new(first.clone(), now_ms()));
    let (commands, mut commands_rx) = mpsc::channel(16);
    let (user, mut user_rx) = mpsc::channel(16);
    let (truth_tx, truth) = watch::channel((start, PlayState::Paused));
    tokio::spawn(async move {
        let mut reading = first;
        let (mut position, mut last, mut refreshed, mut ready) = (start, now_ms(), 0.0, 0.0);
        loop {
            let command = tokio::select! {
                command = commands_rx.recv() => match command { None => return, some => some },
                Some(command) = user_rx.recv() => Some(command),
                () = sleep(Duration::from_millis(15)) => None,
            };
            let now = now_ms();
            if reading.state == PlayState::Playing && now > ready {
                position += (now - last.max(ready)) * reading.rate;
            }
            last = now;
            match command {
                Some(Command::Play) => reading.state = PlayState::Playing,
                Some(Command::Pause) => reading.state = PlayState::Paused,
                Some(Command::Rate(rate)) => reading.rate = rate,
                Some(Command::Seek(to)) => { position = to; reading.position = to; ready = now + 220.0; }
                Some(Command::Quit) => return,
                None => {}
            }
            if now - refreshed > 250.0 { refreshed = now; reading.position = position; }
            readings.send_modify(|t| t.update(reading.clone(), now));
            let _ = truth_tx.send((position, reading.state));
        }
    });
    (Fake { truth, user }, Player { readings: readings_rx, commands })
}

fn file() -> FileInfo {
    FileInfo { name: "film.mkv".into(), size: 5, length: 7_200_000.0 }
}

async fn until(session: &Session, what: &str, seconds: u64, check: impl Fn(&View) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while !check(&session.view.borrow()) {
        assert!(Instant::now() < deadline, "timed out: {what}\n{:#?}", *session.view.borrow());
        sleep(Duration::from_millis(20)).await;
    }
}

fn gap(a: &Fake, b: &Fake) -> f64 {
    (a.truth.borrow().0 - b.truth.borrow().0).abs()
}

#[tokio::test(flavor = "multi_thread")]
async fn guests_follow_the_host_through_everything() {
    let server = Server::start(0);
    let (invite, key) = server.invite();
    let host = Session::start(invite.clone(), Some(key), "Sam");
    until(&host, "host connects", 5, |v| v.connection == Connection::Connected).await;
    let guest = Session::start(Invite::parse(&invite.link()).unwrap(), None, "Ash");
    until(&guest, "guest sees host by name", 5, |v| v.people.iter().any(|p| p.host && p.name == "Sam")).await;

    let (host_vlc, player) = fake(60_000.0);
    host.attach(player, file());
    let (guest_vlc, player) = fake(0.0);
    guest.attach(player, file());
    until(&host, "host sees the guest's file", 5, |v| v.people.iter().any(|p| p.name == "Ash" && p.file == Some(file()))).await;

    host_vlc.user.send(Command::Play).await.unwrap();
    sleep(Duration::from_secs(6)).await;
    assert_eq!(guest_vlc.truth.borrow().1, PlayState::Playing);
    assert!(gap(&host_vlc, &guest_vlc) < 250.0, "after play: {}", gap(&host_vlc, &guest_vlc));
    until(&host, "host sees the guest in sync", 10, |v| v.people.iter().any(|p| p.name == "Ash" && p.state == Status::Synced)).await;

    host_vlc.user.send(Command::Seek(3_000_000.0)).await.unwrap();
    sleep(Duration::from_secs(5)).await;
    assert!(gap(&host_vlc, &guest_vlc) < 250.0, "after seek: {}", gap(&host_vlc, &guest_vlc));

    host_vlc.user.send(Command::Pause).await.unwrap();
    sleep(Duration::from_millis(1500)).await;
    assert_eq!(guest_vlc.truth.borrow().1, PlayState::Paused);
    assert!(gap(&host_vlc, &guest_vlc) < 120.0, "after pause: {}", gap(&host_vlc, &guest_vlc));

    // A guest cannot run off, unless they stop following.
    guest_vlc.user.send(Command::Play).await.unwrap();
    sleep(Duration::from_millis(1500)).await;
    assert_eq!(guest_vlc.truth.borrow().1, PlayState::Paused);
    guest.follow(false);
    sleep(Duration::from_millis(200)).await;
    guest_vlc.user.send(Command::Play).await.unwrap();
    sleep(Duration::from_millis(1500)).await;
    assert_eq!(guest_vlc.truth.borrow().1, PlayState::Playing);
    until(&host, "host sees the guest is away", 5, |v| v.people.iter().any(|p| p.state == Status::Away)).await;
    guest.follow(true);
    sleep(Duration::from_millis(1500)).await;
    assert_eq!(guest_vlc.truth.borrow().1, PlayState::Paused);

    // The host leaving pauses everyone.
    host_vlc.user.send(Command::Play).await.unwrap();
    sleep(Duration::from_secs(2)).await;
    assert_eq!(guest_vlc.truth.borrow().1, PlayState::Playing);
    drop(host);
    sleep(Duration::from_secs(5)).await;
    assert_eq!(guest_vlc.truth.borrow().1, PlayState::Paused);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_restart_is_survived() {
    let server = Server::start(0);
    let port = server.port;
    let (invite, key) = server.invite();
    let host = Session::start(invite.clone(), Some(key), "Sam");
    until(&host, "host connects", 5, |v| v.connection == Connection::Connected).await;
    let guest = Session::start(invite, None, "Ash");
    let (host_vlc, player) = fake(0.0);
    host.attach(player, file());
    let (guest_vlc, player) = fake(0.0);
    guest.attach(player, file());
    until(&guest, "guest joins", 5, |v| v.people.len() == 2).await;
    host_vlc.user.send(Command::Play).await.unwrap();
    sleep(Duration::from_secs(1)).await;

    drop(server);
    until(&host, "loss is noticed", 5, |v| v.connection == Connection::Reconnecting).await;
    sleep(Duration::from_secs(1)).await;
    assert_eq!(guest_vlc.truth.borrow().1, PlayState::Playing, "the film goes on");
    let _server = Server::start(port);
    until(&host, "host returns", 20, |v| v.connection == Connection::Connected && v.people.len() == 2).await;
    until(&guest, "guest returns", 20, |v| v.connection == Connection::Connected && v.people.len() == 2).await;
    sleep(Duration::from_secs(4)).await;
    assert!(gap(&host_vlc, &guest_vlc) < 250.0, "{}", gap(&host_vlc, &guest_vlc));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_invite_ends_with_a_reason() {
    let server = Server::start(0);
    let guest = Session::start(server.invite().0, None, "Ash");
    until(&guest, "refusal", 5, |v| matches!(&v.connection, Connection::Ended(why) if why.contains("invite"))).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_the_player_is_reported() {
    let server = Server::start(0);
    let (invite, key) = server.invite();
    let host = Session::start(invite, Some(key), "Sam");
    let (_, player) = fake(0.0);
    let (commands, gone) = mpsc::channel(1);
    let (sender, readings) = watch::channel(player.readings.borrow().clone());
    host.attach(Player { readings, commands }, file());
    until(&host, "player opens", 5, |v| v.player == PlayerStatus::Open).await;
    drop((sender, gone));
    until(&host, "player closes", 5, |v| v.player == PlayerStatus::None && v.problem.is_some()).await;
}
