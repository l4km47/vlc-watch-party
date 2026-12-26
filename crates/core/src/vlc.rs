//! Finds, starts and controls the user's own VLC through `vlc/watchparty.lua`.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior, interval, sleep, timeout};

use crate::now_ms;
use crate::player::{Command, PlayState, Player, Reading, Tracked};

const SCRIPT: &str = include_str!("../../../vlc/watchparty.lua");
const POLL: Duration = Duration::from_millis(40);
const START_LIMIT: Duration = Duration::from_secs(20);
const REPLY_LIMIT: Duration = Duration::from_secs(5);
const MAX_REPLY: u64 = 64 * 1024;

/// `VLC_PATH` wins, then the installer's registry entry, then the usual folders.
pub fn find() -> Option<PathBuf> {
    let mut places: Vec<PathBuf> = std::env::var_os("VLC_PATH").map(PathBuf::from).into_iter().collect();
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let key = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(r"SOFTWARE\VideoLAN\VLC", KEY_READ | view);
            if let Ok(folder) = key.and_then(|key| key.get_value::<String, _>("InstallDir")) {
                places.push(Path::new(&folder).join("vlc.exe"));
            }
        }
    }
    for folder in ["ProgramFiles", "ProgramFiles(x86)"] {
        places.extend(std::env::var_os(folder).map(|base| Path::new(&base).join(r"VideoLAN\VLC\vlc.exe")));
    }
    places.into_iter().find(|path| path.is_file())
}

fn install_script() -> Result<(), String> {
    let base = std::env::var_os("APPDATA").ok_or("Windows did not say where app settings are kept.")?;
    let folder = Path::new(&base).join(r"vlc\lua\intf");
    let file = folder.join("watchparty.lua");
    if std::fs::read_to_string(&file).is_ok_and(|current| current == SCRIPT) {
        return Ok(());
    }
    std::fs::create_dir_all(&folder)
        .and_then(|()| std::fs::write(&file, SCRIPT))
        .map_err(|error| format!("Could not add the VLC script: {error}"))
}

/// Opens the video paused in a new VLC window and connects to it.
/// VLC stays open when the returned player is dropped.
pub async fn open(video: &Path, subtitle: Option<&Path>) -> Result<Player, String> {
    let vlc = find().ok_or("VLC was not found. Install it from videolan.org, then try again.")?;
    if !video.is_absolute() || !video.is_file() {
        return Err("That video file could not be opened.".to_owned());
    }
    install_script()?;

    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .and_then(|listener| listener.local_addr())
        .map_err(|error| format!("Could not reserve a local port: {error}"))?
        .port();
    // Hex only, so it needs no quoting on the command line.
    let password: String = crate::invite::random::<16>().iter().map(|byte| format!("{byte:02x}")).collect();

    let mut command = tokio::process::Command::new(vlc);
    command
        .args(["--extraintf=luaintf", "--lua-intf=watchparty"])
        .arg(format!("--lua-config=watchparty={{port={port},password=\"{password}\"}}"))
        .args(["--no-one-instance", "--start-paused", "--play-and-pause", "--no-loop", "--no-repeat"]);
    if let Some(subtitle) = subtitle {
        let mut option = std::ffi::OsString::from("--sub-file=");
        option.push(subtitle);
        command.arg(option);
    }
    let mut child = command.arg(video).spawn().map_err(|error| format!("Could not start VLC: {error}"))?;

    let deadline = Instant::now() + START_LIMIT;
    let stream = loop {
        if let Ok(stream) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await {
            break stream;
        }
        if child.try_wait().is_ok_and(|status| status.is_some()) {
            return Err("VLC closed while starting.".to_owned());
        }
        if Instant::now() > deadline {
            return Err("VLC started but did not respond. This app needs VLC 3.0.".to_owned());
        }
        sleep(Duration::from_millis(100)).await;
    };
    let mut link = Link::new(stream);
    let hello = link.request(&format!("auth {password}")).await?;
    if !field(&hello, "vlc").is_some_and(|version| version.starts_with("3.0")) {
        return Err("This app needs VLC 3.0.".to_owned());
    }

    let first = loop {
        let reading = link.read().await?;
        // Wait for the length, which VLC only knows once the file is open.
        if reading.length > 0.0 || Instant::now() > deadline {
            break reading;
        }
        sleep(POLL).await;
    };
    let (readings, readings_rx) = watch::channel(Tracked::new(first, now_ms()));
    let (commands, commands_rx) = mpsc::channel(16);
    tokio::spawn(async move {
        // Ends when VLC closes or the session no longer needs it.
        let _ = drive(link, readings, commands_rx).await;
    });
    Ok(Player { readings: readings_rx, commands })
}

async fn drive(mut link: Link, readings: watch::Sender<Tracked>, mut commands: mpsc::Receiver<Command>) -> Result<(), String> {
    let mut poll = interval(POLL);
    poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            command = commands.recv() => {
                let Some(command) = command else { return Ok(()) };
                link.request(&match command {
                    Command::Play => "play".to_owned(),
                    Command::Pause => "pause".to_owned(),
                    Command::Seek(ms) => format!("seek {:.0}", ms * 1000.0),
                    Command::Rate(rate) => format!("rate {rate:.4}"),
                    Command::Quit => "quit".to_owned(),
                }).await?;
            }
            _ = poll.tick() => {}
        }
        let reading = link.read().await?;
        readings.send_modify(|tracked| tracked.update(reading, now_ms()));
    }
}

struct Link {
    lines: tokio::io::Take<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
    next: u64,
}

impl Link {
    fn new(stream: TcpStream) -> Self {
        let _ = stream.set_nodelay(true);
        let (reader, writer) = stream.into_split();
        Self { lines: BufReader::new(reader).take(MAX_REPLY), writer, next: 1 }
    }

    /// Fails only when VLC is gone. A refused command, such as seeking with no
    /// video open, is an empty reply.
    async fn request(&mut self, command: &str) -> Result<String, String> {
        let closed = || "VLC was closed.".to_owned();
        let id = self.next;
        self.next += 1;
        let work = async {
            self.writer.write_all(format!("{id} {command}\n").as_bytes()).await.ok()?;
            self.lines.set_limit(MAX_REPLY);
            let mut line = String::new();
            self.lines.read_line(&mut line).await.ok()?;
            let reply = line.strip_suffix('\n')?.strip_prefix(&format!("{id} "))?;
            Some(reply.strip_prefix("ok").unwrap_or_default().trim().to_owned())
        };
        timeout(REPLY_LIMIT, work).await.ok().flatten().ok_or_else(closed)
    }

    async fn read(&mut self) -> Result<Reading, String> {
        Ok(parse(&self.request("get").await?))
    }
}

fn field<'a>(reply: &'a str, name: &str) -> Option<&'a str> {
    reply.split(' ').find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
}

fn parse(reply: &str) -> Reading {
    let number = |name| field(reply, name).and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()).unwrap_or(0.0);
    let state = match field(reply, "state") {
        Some("playing") => PlayState::Playing,
        Some("paused") => PlayState::Paused,
        Some("opening") => PlayState::Loading,
        _ => PlayState::Stopped,
    };
    Reading {
        state,
        position: (number("time") / 1000.0).max(0.0),
        length: (number("length") / 1000.0).max(0.0),
        rate: Some(number("rate")).filter(|rate| *rate > 0.0).unwrap_or(1.0),
        uri: field(reply, "uri").unwrap_or_default().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_are_parsed() {
        let reading = parse("state=playing time=61250500 length=600000000 rate=1.0500 uri=file%3A%2F%2F%2FC%3A%2Fa.mkv");
        assert_eq!(reading.state, PlayState::Playing);
        assert_eq!((reading.position, reading.length, reading.rate), (61_250.5, 600_000.0, 1.05));
        assert_eq!(parse("state=stopped").state, PlayState::Stopped);
        assert_eq!(parse("state=playing time=nan rate=inf").rate, 1.0);
        assert_eq!(parse("").state, PlayState::Stopped);
    }
}
