# VLC Watch Party

Watch the same film with friends, each in your own VLC. When the host plays, pauses or seeks, everyone follows.

- **Your own VLC.** The app opens the VLC you already have. Your subtitles, audio track and settings stay yours.
- **Close together.** Usually within 0.1 seconds on a normal connection. Small drift is fixed by a slight speed change, not a jump.
- **Videos are never uploaded.** Everyone needs their own copy. Only playback state is shared.
- **Private.** Names and file details are encrypted with a key that is only in the invite, so the server cannot read them.

Windows 10 or 11, with [VLC 3.0](https://www.videolan.org/vlc/). Not affiliated with VideoLAN.

## Watching

1. Download the zip from [Releases](https://github.com/l4km47/vlc-watch-party/releases), extract it and run `vlc-watch-party.exe`. It is not code-signed, so Windows may show a "Windows protected your PC" notice; choose **More info**, then **Run anyway**.
2. **Host:** enter your server's address, choose **Create party**, then **Copy invite** and send it to your friends.
   **Everyone else:** paste the invite and choose **Join**.
3. Choose your copy of the video and **Open in VLC**.
4. When everyone shows **In sync**, the host presses play in VLC.

If you need to step away, **Stop following** lets you pause on your own, and **Rejoin** catches you up. If someone has a different copy of the film, the app says so. Copies of the same length normally work fine.

## Running a server

One small server is enough for many parties. It keeps everything in memory and needs no database.

```sh
docker build -t vlc-watch-party server
docker run -d --restart unless-stopped -p 127.0.0.1:8080:8080 -e PROXY_HOPS=1 vlc-watch-party
```

Or without Docker, using Node 24 or newer: `cd server && npm ci --omit=dev && npm start`

The app only connects over HTTPS (except to `localhost`), so put the server behind something that provides it. With [Caddy](https://caddyserver.com) that is the whole configuration:

```
party.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

A tunnel that gives you an HTTPS address works too, if you would rather run it at home.

| Setting | Default | |
|---|---|---|
| `PORT` | 8080 | |
| `PROXY_HOPS` | 0 | How many proxies sit in front. Set it to 1 behind Caddy or a tunnel, or everyone shares one address limit. Leave it at 0 with no proxy, or clients can fake their address. |
| `MAX_ROOMS` | 1000 | |
| `MAX_MEMBERS` | 20 | People in one party |
| `MAX_CONNECTIONS` | 5000 | |
| `MAX_CONNECTIONS_PER_IP` | 20 | |
| `MAX_ATTEMPTS_PER_MINUTE` | 20 | New parties plus failed joins, per address |

## Privacy and security

Anyone with the invite can join, so share it privately. Each party has a new one, and it stops working five minutes after the host leaves.

The server can see IP addresses, how many people are in a party, and play, pause, speed and position. It cannot see names or file names, and it does not log any of these. Only the host can control playback; the server enforces that.

The app adds one script, `%APPDATA%\vlc\lua\intf\watchparty.lua`, which VLC loads only when this app starts it. It listens on your own computer only, needs a one-time password, and can only play, pause, seek, change speed and close VLC. It cannot open files.

To report a security problem, use [private reporting](https://github.com/l4km47/vlc-watch-party/security/advisories/new) rather than a public issue.

## Troubleshooting

- **VLC started but did not respond:** VLC 4 and the Microsoft Store version are not supported. Install VLC 3.0 from videolan.org.
- **VLC was not found:** if it is somewhere unusual, set the `VLC_PATH` environment variable to the full path of `vlc.exe`.
- **Someone keeps "Catching up":** their computer may be struggling to play the file, or their copy may be a different cut.

## Building

Needs [Rust](https://rustup.rs), the Visual Studio C++ build tools, and Node 24 or newer for the server and its tests.

```sh
cd server && npm ci && npm test && cd ..
cargo test
cargo run -p vlc-watch-party
```

`cargo run --example two_vlcs -- C:\path\to\video.mkv 200` measures how closely two real VLC windows stay together, here with 200 ms of extra network delay. `npm run bench` in `server/` load-tests the server with 1,000 connections.

The app is Rust with [GPUI](https://gpui-kit.com), the server is [Express](https://expressjs.com) with [ws](https://github.com/websockets/ws), and `protocol/samples.json` holds example messages that both sides are tested against.

## License

[MIT](LICENSE)
