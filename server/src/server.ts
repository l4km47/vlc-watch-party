import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import express from "express";
import { WebSocketServer, type WebSocket } from "ws";
import type { Config } from "./config.ts";
import { AttemptLimiter, clientIp, MessageBudget } from "./limits.ts";
import { clientMessage, createRoom, hello, type ErrorCode, type Member } from "./protocol.ts";
import { type Peer, type Room, Rooms } from "./rooms.ts";

const MAX_MESSAGE_BYTES = 4096;
/** Past this backlog, only the newest playback update waits; older ones are skipped. */
const DROP_BACKLOG_BYTES = 16 * 1024;
/** Past this one it is too slow to keep. */
const KILL_BACKLOG_BYTES = 256 * 1024;

const PAGE = `<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width">
<title>VLC Watch Party</title><body style="font:18px system-ui;max-width:32em;margin:15vh auto;padding:0 1em">
<h1>You're invited to a watch party</h1>
<p>Copy this page's full address and paste it into the VLC Watch Party app to join.</p>`;

export async function startServer(config: Config) {
  const rooms = new Rooms(config);
  const attempts = new AttemptLimiter(config.maxAttemptsPerMinute);
  const connections = new Map<string, number>();

  const app = express();
  app.disable("x-powered-by");
  app.use((_req, res, next) => {
    res.set({
      "Content-Security-Policy": "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
      "X-Content-Type-Options": "nosniff",
      "Referrer-Policy": "no-referrer",
      "Cache-Control": "no-store",
    });
    next();
  });
  app.get("/", (_req, res) => void res.type("html").send(PAGE));
  app.get("/healthz", (_req, res) => void res.json({ ok: true }));
  app.post("/rooms", (req, res, next) => {
    const ip = clientIp(req, config.proxyHops);
    if (attempts.blocked(ip)) return void res.status(429).json({ error: "too-many-attempts" });
    attempts.record(ip);
    next();
  }, express.json({ limit: 1024 }), (req, res) => {
    const body = createRoom.safeParse(req.body);
    if (!body.success) return void res.status(400).json({ error: "invalid-message" });
    const result = rooms.create(body.data);
    const status = { created: 201, exists: 200, conflict: 409, full: 503 }[result];
    res.status(status).json(status < 400 ? { ok: true } : { error: result });
  });
  app.use((_req, res) => void res.status(404).json({ error: "not-found" }));
  app.use(((error, _req, res, _next) => {
    // Body-parser errors carry a 4xx status. Never echo details.
    const status = error.status >= 400 && error.status < 500 ? error.status : 500;
    if (status === 500) console.error("request failed:", error.name);
    res.status(status).json({ error: status === 500 ? "internal" : "invalid-message" });
  }) satisfies express.ErrorRequestHandler);

  const http = createServer({ requestTimeout: 10_000, headersTimeout: 10_000, maxHeaderSize: 8192 }, app);
  const wss = new WebSocketServer({ noServer: true, maxPayload: MAX_MESSAGE_BYTES, perMessageDeflate: false });
  const alive = new WeakSet<WebSocket>();

  http.on("upgrade", (req, socket, head) => {
    const refuse = (status: string) => {
      socket.on("error", () => {});
      socket.end(`HTTP/1.1 ${status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n`);
    };
    const ip = clientIp(req, config.proxyHops);
    if (req.url !== "/ws") return refuse("404 Not Found");
    // Browsers always send Origin and our app never does, so no website can connect.
    if (req.headers.origin !== undefined) return refuse("403 Forbidden");
    if (attempts.blocked(ip) || (connections.get(ip) ?? 0) >= config.maxConnectionsPerIp) return refuse("429 Too Many Requests");
    wss.handleUpgrade(req, socket, head, (ws) => {
      connections.set(ip, (connections.get(ip) ?? 0) + 1);
      ws.on("close", () => {
        const left = connections.get(ip)! - 1;
        if (left > 0) connections.set(ip, left);
        else connections.delete(ip);
      });
      accept(ws, ip);
    });
  });

  function accept(ws: WebSocket, ip: string): void {
    let joined: { room: Room; member: Member } | undefined;
    const budget = new MessageBudget(config.messagesPerSecond);
    const helloTimer = setTimeout(() => ws.terminate(), config.helloTimeoutMs);

    const leave = () => {
      if (joined) rooms.leave(joined.room, joined.member);
      joined = undefined;
    };
    const fail = (code: ErrorCode) => {
      leave();
      ws.send(JSON.stringify({ type: "error", code }));
      ws.close(1008, code);
      // Do not wait on a client that ignores the close handshake.
      setTimeout(() => ws.terminate(), 2000).unref();
    };
    let waiting: string | undefined;
    const flushed = () => {
      if (waiting === undefined || ws.bufferedAmount > DROP_BACKLOG_BYTES) return;
      const data = waiting;
      waiting = undefined;
      peer.send(data, true);
    };
    const peer: Peer = {
      send(data, droppable) {
        if (ws.readyState !== ws.OPEN) return;
        if (ws.bufferedAmount > KILL_BACKLOG_BYTES) return ws.terminate();
        if (droppable) {
          waiting = undefined;
          if (ws.bufferedAmount > DROP_BACKLOG_BYTES) return void (waiting = data);
        }
        ws.send(data, flushed);
      },
      replaced() {
        joined = undefined;
        fail("replaced");
      },
    };

    alive.add(ws);
    ws.on("pong", () => alive.add(ws));
    ws.on("error", () => ws.terminate());
    ws.on("close", () => {
      clearTimeout(helloTimer);
      leave();
    });
    ws.on("message", (data, binary) => {
      if (ws.readyState !== ws.OPEN) return;
      if (!budget.take()) return fail("too-fast");
      let json: unknown;
      try {
        json = binary ? undefined : JSON.parse(data.toString());
      } catch {}

      if (!joined) {
        const message = hello.safeParse(json);
        if (!message.success) return fail("invalid-message");
        const result = rooms.join(peer, message.data);
        if (typeof result === "string") {
          attempts.record(ip);
          return fail(result);
        }
        clearTimeout(helloTimer);
        joined = result;
        return;
      }

      const message = clientMessage.safeParse(json);
      if (!message.success) return fail("invalid-message");
      const { room, member } = joined;
      switch (message.data.type) {
        case "ping":
          return peer.send(JSON.stringify({ type: "pong", t: message.data.t, now: Date.now() }), false);
        case "profile":
          return room.setProfile(member, message.data.profile);
        case "status":
          return room.setState(member, message.data.state);
        case "playback":
          // Host-only control is enforced here, whatever the app does.
          return member.host ? room.setPlayback(member, message.data) : fail("invalid-message");
      }
    });
  }

  const heartbeat = setInterval(() => {
    for (const ws of wss.clients) {
      if (!alive.delete(ws)) ws.terminate();
      else ws.ping();
    }
  }, config.heartbeatMs);

  await new Promise<void>((resolve, reject) => {
    http.once("error", reject);
    http.listen(config.port, resolve);
  });

  return {
    port: (http.address() as AddressInfo).port,
    rooms,
    async close() {
      clearInterval(heartbeat);
      attempts.stop();
      for (const ws of wss.clients) ws.terminate();
      http.closeAllConnections();
      await new Promise((resolve) => http.close(resolve));
    },
  };
}
