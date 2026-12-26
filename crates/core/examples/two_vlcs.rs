//! Measures how closely two real VLC windows stay together.
//!
//! Start the server, then: `cargo run --example two_vlcs -- C:\path\to\video.mkv [delay_ms]`
//! With a delay, the guest's connection gets that much extra each way, plus up to half again as jitter.

use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep, sleep_until};
use watchparty_core::invite::{Invite, parse_server, random, random_key};
use watchparty_core::player::{Command, PlayState, Player, Tracked};
use watchparty_core::session::{Connection, FileInfo, Session};
use watchparty_core::{now_ms, vlc};

type Eyes = watch::Receiver<Tracked>;

async fn pipe(mut from: impl AsyncReadExt + Unpin + Send + 'static, mut to: impl AsyncWriteExt + Unpin + Send + 'static, delay: u64) {
    let (tx, mut rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    tokio::spawn(async move {
        while let Some((at, data)) = rx.recv().await {
            sleep_until(at).await;
            if to.write_all(&data).await.is_err() { return; }
        }
    });
    let mut buffer = vec![0; 16 * 1024];
    while let Ok(n @ 1..) = from.read(&mut buffer).await {
        let jitter = u64::from(random::<1>()[0]) * delay / 512;
        let _ = tx.send((Instant::now() + Duration::from_millis(delay + jitter), buffer[..n].to_vec()));
    }
}

async fn slow_road(server: u16, delay: u64) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((near, _)) = listener.accept().await {
            let far = TcpStream::connect(("127.0.0.1", server)).await.unwrap();
            let (near_read, near_write) = near.into_split();
            let (far_read, far_write) = far.into_split();
            tokio::spawn(pipe(near_read, far_write, delay));
            tokio::spawn(pipe(far_read, near_write, delay));
        }
    });
    port
}

async fn seat(session: &Session, video: &Path) -> (Eyes, mpsc::Sender<Command>) {
    let player = vlc::open(video, None).await.expect("VLC opens");
    let (eyes, hands) = (player.readings.clone(), player.commands.clone());
    let length = eyes.borrow().reading.length;
    session.attach(Player { readings: player.readings, commands: player.commands }, FileInfo { name: "test".into(), size: 1, length });
    (eyes, hands)
}

/// Prints how long the guest took to get within 300 ms, then the gap from there on.
async fn measure(what: &str, seconds: f64, host: &Eyes, guest: &Eyes) -> Vec<f64> {
    let start = now_ms();
    let mut samples = vec![];
    while now_ms() - start < seconds * 1000.0 {
        let now = now_ms();
        let (h, g) = (host.borrow().clone(), guest.borrow().clone());
        let gap = if h.reading.state == g.reading.state { g.position(now) - h.position(now) } else { f64::INFINITY };
        samples.push((now - start, gap));
        sleep(Duration::from_millis(50)).await;
    }
    let settled = samples.iter().rposition(|s| s.1.abs() > 300.0).map_or(0, |i| i + 1);
    let mut gaps: Vec<f64> = samples[settled..].iter().map(|s| s.1.abs()).collect();
    gaps.sort_by(f64::total_cmp);
    if gaps.is_empty() {
        println!("{what:<22} NEVER SETTLED, last gap {:.0} ms", samples.last().unwrap().1);
    } else {
        println!("{what:<22} within 300 ms for good after {:>5.0} ms; then median {:>3.0}, p95 {:>3.0}, max {:>3.0} ms",
            samples[settled].0, gaps[gaps.len() / 2], gaps[(gaps.len() - 1) * 95 / 100], gaps.last().unwrap());
    }
    samples.into_iter().map(|s| s.1.abs()).collect()
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let video = Path::new(&args[1]);
    let delay: u64 = args.get(2).map_or(0, |d| d.parse().unwrap());
    let port: u16 = std::env::var("PORT").map_or(8080, |p| p.parse().unwrap());

    let invite = Invite::new(parse_server(&format!("http://127.0.0.1:{port}")).unwrap());
    let host = Session::start(invite.clone(), Some(random_key()), "Host");
    while host.view.borrow().connection != Connection::Connected { sleep(Duration::from_millis(50)).await; }
    let road = if delay > 0 { slow_road(port, delay).await } else { port };
    let link = invite.link().replace(&format!(":{port}/"), &format!(":{road}/"));
    let guest = Session::start(Invite::parse(&link).unwrap(), None, "Guest");
    let ((host_eyes, host_hands), (guest_eyes, guest_hands)) = tokio::join!(seat(&host, video), seat(&guest, video));
    sleep(Duration::from_secs(3)).await;

    println!("extra delay each way: {delay} ms");
    let mut all = vec![];
    host_hands.send(Command::Play).await.unwrap();
    all.extend(measure("play", 14.0, &host_eyes, &guest_eyes).await);
    host_hands.send(Command::Seek(300_000.0)).await.unwrap();
    all.extend(measure("host seeks", 12.0, &host_eyes, &guest_eyes).await);
    host_hands.send(Command::Pause).await.unwrap();
    all.extend(measure("host pauses", 3.0, &host_eyes, &guest_eyes).await);
    host_hands.send(Command::Play).await.unwrap();
    all.extend(measure("host resumes", 8.0, &host_eyes, &guest_eyes).await);
    guest_hands.send(Command::Pause).await.unwrap();
    all.extend(measure("guest pauses (undone)", 8.0, &host_eyes, &guest_eyes).await);
    host_hands.send(Command::Rate(1.5)).await.unwrap();
    all.extend(measure("host at 1.5x", 8.0, &host_eyes, &guest_eyes).await);
    let close = all.iter().filter(|gap| **gap < 300.0).count();
    println!("overall, including every start and jump: {:.1}% of samples within 300 ms", close as f64 * 100.0 / all.len() as f64);
    assert_eq!(guest_eyes.borrow().reading.state, PlayState::Playing);
}
