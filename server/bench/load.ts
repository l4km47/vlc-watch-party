// 1,000 connections in 200 rooms. The server runs in its own process; the time
// measured is host send -> guest receive, so it also includes this client's own work.
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { fileURLToPath } from "node:url";
import { WebSocket } from "ws";
import { roomIdFor } from "../src/rooms.ts";

const ROOMS = 200, GUESTS = 4, SECONDS = 15, PORT = 18099;
const key = (bytes = 32) => randomBytes(bytes).toString("base64url");

const server = spawn(process.execPath, [fileURLToPath(new URL("../src/main.ts", import.meta.url))], {
  env: { ...process.env, PORT: String(PORT), MAX_CONNECTIONS_PER_IP: "5000", MAX_ATTEMPTS_PER_MINUTE: "5000" },
  stdio: ["ignore", "pipe", "inherit"],
});
try {
  await new Promise((resolve) => server.stdout.once("data", resolve));
  const latencies: number[] = [];
  const open = (hello: object, onPlayback?: (position: number) => void) =>
    new Promise<WebSocket>((resolve, reject) => {
      const ws = new WebSocket(`ws://127.0.0.1:${PORT}/ws`, { perMessageDeflate: false });
      ws.on("error", reject);
      ws.on("open", () => ws.send(JSON.stringify({ type: "hello", v: 1, profile: "cA", ...hello })));
      ws.on("message", (data) => {
        const message = JSON.parse(data.toString());
        if (message.type === "welcome") resolve(ws);
        if (message.type === "playback") onPlayback?.(message.position);
      });
    });

  const hosts: WebSocket[] = [];
  for (let i = 0; i < ROOMS; i++) {
    const hostKey = key();
    const room = { room: roomIdFor(hostKey), joinKey: key(), hostKey };
    const res = await fetch(`http://127.0.0.1:${PORT}/rooms`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(room) });
    if (res.status !== 201) throw new Error(`create failed: ${res.status}`);
    hosts.push(await open(room));
    const { hostKey: _, ...guest } = room;
    await Promise.all(Array.from({ length: GUESTS }, () => open(guest, (sent) => latencies.push(performance.now() - sent))));
  }
  console.log(`${ROOMS * (GUESTS + 1)} connections open`);

  // Four times the app's real heartbeat rate, spread evenly like real rooms.
  let sent = 0;
  const timers = hosts.map((host, i) => setTimeout(() => {
    timers.push(setInterval(() => {
      sent++;
      host.send(JSON.stringify({ type: "playback", playing: true, position: performance.now(), rate: 1, at: Date.now() }));
    }, 500));
  }, (i / ROOMS) * 500));
  await new Promise((resolve) => setTimeout(resolve, SECONDS * 1000));
  timers.forEach((timer) => clearTimeout(timer));
  await new Promise((resolve) => setTimeout(resolve, 500));

  latencies.sort((a, b) => a - b);
  const at = (q: number) => latencies[Math.floor((latencies.length - 1) * q)]!.toFixed(2);
  console.log(`delivered ${latencies.length} of ${sent * GUESTS}; ms p50 ${at(0.5)}  p95 ${at(0.95)}  p99 ${at(0.99)}  max ${at(1)}`);
  process.exitCode = latencies.length === sent * GUESTS && Number(at(0.95)) < 20 ? 0 : 1;
} finally {
  server.kill();
}
process.exit();
