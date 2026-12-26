import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { readFileSync } from "node:fs";
import type { IncomingMessage } from "node:http";
import { connect } from "node:net";
import { after, test, type TestContext } from "node:test";
import { WebSocket } from "ws";
import { type Config, defaults } from "../src/config.ts";
import { clientIp } from "../src/limits.ts";
import { clientMessage, hello } from "../src/protocol.ts";
import { roomIdFor } from "../src/rooms.ts";
import { startServer } from "../src/server.ts";

const samples = JSON.parse(readFileSync(new URL("../../protocol/samples.json", import.meta.url), "utf8"));
const key = (bytes = 32) => randomBytes(bytes).toString("base64url");
const PROFILE = "cHJvZmlsZQ";
const PLAY = { type: "playback", playing: true, position: 1000, rate: 1, at: 0 };

const roomKeys = () => {
  const hostKey = key();
  return { room: roomIdFor(hostKey), joinKey: key(), hostKey };
};

class Client {
  ws: WebSocket;
  #inbox: any[] = [];
  #wake = () => {};
  closed: Promise<number>;

  constructor(port: number, options: object = {}) {
    this.ws = new WebSocket(`ws://127.0.0.1:${port}/ws`, options);
    this.ws.on("message", (data) => {
      this.#inbox.push(JSON.parse(data.toString()));
      this.#wake();
    });
    this.ws.on("error", () => {});
    this.closed = new Promise((resolve) => this.ws.on("close", resolve));
  }
  async send(message: unknown) {
    if (this.ws.readyState === WebSocket.CONNECTING) await new Promise((resolve) => this.ws.once("open", resolve));
    this.ws.send(typeof message === "string" ? message : JSON.stringify(message));
  }
  /** Next message of the given type, skipping others. */
  async next(type: string): Promise<any> {
    const deadline = Date.now() + 2000;
    for (;;) {
      const index = this.#inbox.findIndex((m) => m.type === type);
      if (index >= 0) return this.#inbox.splice(0, index + 1).at(-1);
      if (Date.now() > deadline) throw new Error(`no "${type}" message arrived`);
      await new Promise<void>((resolve) => {
        this.#wake = resolve;
        setTimeout(resolve, 100);
      });
    }
  }
}

async function setup(t: TestContext, overrides: Partial<Config> = {}) {
  const server = await startServer({ ...defaults, port: 0, maxAttemptsPerMinute: 1000, ...overrides });
  t.after(() => server.close());
  const base = `http://127.0.0.1:${server.port}`;
  const post = (body: unknown, headers = {}) =>
    fetch(`${base}/rooms`, { method: "POST", headers: { "content-type": "application/json", ...headers }, body: JSON.stringify(body) });
  const newRoom = async () => {
    const keys = roomKeys();
    assert.equal((await post(keys)).status, 201);
    return keys;
  };
  const join = async (message: object) => {
    const client = new Client(server.port);
    await client.send({ type: "hello", v: 1, profile: PROFILE, ...message });
    return client;
  };
  const guestOf = ({ room, joinKey }: { room: string; joinKey: string }) => join({ room, joinKey });
  return { server, base, post, newRoom, join, guestOf };
}

test("shared client samples are accepted", () => {
  for (const sample of samples.client) assert.ok((sample.type === "hello" ? hello : clientMessage).safeParse(sample).success, JSON.stringify(sample));
});

test("room IDs match the app's", () => {
  assert.equal(roomIdFor("C".repeat(43)), readFileSync(new URL("../../protocol/room-id.txt", import.meta.url), "utf8").trim());
});

test("a guest receives the host's playback, including when joining late", async (t) => {
  const { newRoom, join, guestOf } = await setup(t);
  const room = await newRoom();
  const host = await join(room);
  assert.equal((await host.next("welcome")).playback, null);
  const guest = await guestOf(room);
  assert.deepEqual((await guest.next("welcome")).members.map((m: any) => m.host), [true, false]);
  assert.equal((await host.next("member")).member.host, false);

  const at = Date.now() - 100;
  await host.send({ ...PLAY, at });
  assert.deepEqual(await guest.next("playback"), { ...PLAY, at });
  const late = await guestOf(room);
  assert.deepEqual((await late.next("welcome")).playback, { ...PLAY, at });
});

test("server messages have the documented shape", async (t) => {
  const { newRoom, join, guestOf } = await setup(t);
  const room = await newRoom();
  const host = await join(room);
  const guest = await guestOf(room);
  await host.send({ ...PLAY, at: Date.now() });
  await guest.send({ type: "ping", t: 5 });
  await guest.send({ type: "status", state: "synced" });
  const seen = [await guest.next("welcome"), await host.next("member"), await guest.next("playback")];
  await guest.send({ type: "ping", t: 5 });
  seen.push(await guest.next("pong"));
  guest.ws.close();
  seen.push(await host.next("left"));
  for (const message of seen) {
    const sample = samples.server.find((s: any) => s.type === message.type);
    assert.deepEqual(Object.keys(message).sort(), Object.keys(sample).sort());
  }
});

test("host timestamps are clamped to recent server time", async (t) => {
  const { newRoom, join, guestOf } = await setup(t);
  const room = await newRoom();
  const host = await join(room);
  const guest = await guestOf(room);
  await guest.next("welcome");
  await host.send({ ...PLAY, at: Date.now() + 1e9 });
  assert.ok((await guest.next("playback")).at <= Date.now());
  await host.send({ ...PLAY, at: 0 });
  assert.ok((await guest.next("playback")).at >= Date.now() - 2500);
});

test("a guest cannot control playback", async (t) => {
  const { newRoom, join, guestOf } = await setup(t);
  const room = await newRoom();
  const host = await join(room);
  const guest = await guestOf(room);
  await guest.next("welcome");
  await guest.send({ ...PLAY, at: Date.now() });
  assert.equal((await guest.next("error")).code, "invalid-message");
  assert.equal(await guest.closed, 1008);
  await host.next("left");
  await assert.rejects(host.next("playback"));
});

test("wrong keys and unknown rooms are refused identically", async (t) => {
  const { newRoom, join } = await setup(t);
  const { room, joinKey, hostKey } = await newRoom();
  for (const bad of [{ room, joinKey: key() }, { room: key(16), joinKey }, { room, joinKey, hostKey: key() }, { room, joinKey: hostKey }]) {
    assert.equal((await (await join(bad)).next("error")).code, "invalid-invite");
  }
});

test("creating a room is repeatable only with the same keys", async (t) => {
  const { newRoom, post } = await setup(t, { maxRooms: 1 });
  const room = await newRoom();
  assert.equal((await post(room)).status, 200);
  assert.equal((await post({ ...room, hostKey: key() })).status, 409);
  assert.equal((await post({ ...room, joinKey: key() })).status, 409);
  assert.equal((await post(roomKeys())).status, 503);
  assert.equal((await post({ room: "short" })).status, 400);
  assert.equal((await post({ ...room, extra: "x".repeat(2000) })).status, 413);
});

test("a guest cannot recreate the room as its host", async (t) => {
  const { post } = await setup(t);
  // The server has restarted, so the room is unknown. A guest knows its ID and join key.
  const { room, joinKey, hostKey } = roomKeys();
  assert.equal((await post({ room, joinKey, hostKey: key() })).status, 409);
  assert.equal((await post({ room, joinKey, hostKey })).status, 201);
});

test("rooms nobody joins are removed quickly", async (t) => {
  const { server, newRoom } = await setup(t, { newRoomMs: 50 });
  await newRoom();
  await new Promise((resolve) => setTimeout(resolve, 150));
  assert.equal(server.rooms.count, 0);
});

test("the total number of connections is limited", async (t) => {
  const { server, newRoom, guestOf } = await setup(t, { maxConnections: 1 });
  await (await guestOf(await newRoom())).next("welcome");
  assert.equal(await new Client(server.port).closed, 1006);
});

test("malformed, oversized and too-frequent messages end the connection", async (t) => {
  const { newRoom, guestOf } = await setup(t);
  const room = await newRoom();
  for (const bad of ["not json", "null", "[]", '{"type":"nope"}', '{"type":"ping","t":"x"}', '{"type":"ping","t":1,"extra":1}', '{"type":"__proto__"}']) {
    const guest = await guestOf(room);
    await guest.next("welcome");
    await guest.send(bad);
    assert.equal((await guest.next("error")).code, "invalid-message", bad);
  }
  const big = await guestOf(room);
  await big.next("welcome");
  await big.send(JSON.stringify({ type: "profile", profile: "x".repeat(5000) }));
  assert.equal(await big.closed, 1009);

  const flood = await guestOf(room);
  await flood.next("welcome");
  for (let i = 0; i < 100; i++) await flood.send({ type: "ping", t: i });
  assert.equal((await flood.next("error")).code, "too-fast");
});

test("connections that never say hello are dropped", async (t) => {
  const { server } = await setup(t, { helloTimeoutMs: 100 });
  const silent = new Client(server.port);
  assert.equal(await silent.closed, 1006);
});

test("browsers and wrong paths cannot open a socket", async (t) => {
  const { server } = await setup(t);
  const refusal = (path: string, options: object) =>
    new Promise((resolve) => {
      const ws = new WebSocket(`ws://127.0.0.1:${server.port}${path}`, options);
      ws.on("unexpected-response", (_req, res) => resolve(res.statusCode));
      ws.on("error", () => {});
    });
  assert.equal(await refusal("/ws", { origin: "https://evil.example" }), 403);
  assert.equal(await refusal("/other", {}), 404);
});

test("per-address limits apply to connections and guesses", async (t) => {
  const { server, newRoom, guestOf, join, post } = await setup(t, { maxConnectionsPerIp: 2, maxAttemptsPerMinute: 3 });
  const room = await newRoom();
  const first = await guestOf(room);
  const second = await guestOf(room);
  await first.next("welcome");
  await second.next("welcome");
  assert.equal(await new Client(server.port).closed, 1006);
  first.ws.close();
  second.ws.close();
  await Promise.all([first.closed, second.closed]);
  await new Promise((resolve) => setTimeout(resolve, 50));
  for (let i = 0; i < 2; i++) await (await join({ room: room.room, joinKey: key() })).next("error");
  assert.equal(await new Client(server.port).closed, 1006);
  assert.equal((await post(room)).status, 429);
});

test("a full room keeps a seat for the host", async (t) => {
  const { newRoom, join, guestOf } = await setup(t, { maxMembers: 2 });
  const room = await newRoom();
  await (await guestOf(room)).next("welcome");
  assert.equal((await (await guestOf(room)).next("error")).code, "room-full");
  await (await join(room)).next("welcome");
});

test("a returning host replaces the old connection and keeps the room", async (t) => {
  const { server, newRoom, join, guestOf } = await setup(t, { hostGraceMs: 150 });
  const room = await newRoom();
  const old = await join(room);
  await old.next("welcome");
  await old.send({ ...PLAY, at: Date.now() });
  const guest = await guestOf(room);
  await guest.next("welcome");

  const fresh = await join(room);
  const welcome = await fresh.next("welcome");
  assert.equal((await old.next("error")).code, "replaced");
  assert.equal(welcome.playback.playing, false, "playback freezes while the host is away");
  assert.equal(welcome.members.filter((m: any) => m.host).length, 1);
  await new Promise((resolve) => setTimeout(resolve, 250));
  assert.equal(server.rooms.count, 1);

  fresh.ws.close();
  await new Promise((resolve) => setTimeout(resolve, 300));
  assert.equal(server.rooms.count, 0, "the room expires without its host");
  assert.equal((await guest.next("error")).code, "busy", "guests are told to reconnect");
  assert.equal(await guest.closed, 1008);
});

test("a dead connection is noticed", async (t) => {
  const { newRoom, join, guestOf } = await setup(t, { heartbeatMs: 100 });
  const room = await newRoom();
  const host = await join(room);
  const guest = await guestOf(room);
  await guest.next("welcome");
  (guest.ws as any)._socket.pause();
  assert.equal(typeof (await host.next("left")).id, "number");
});

test("a guest that stops reading does not slow others or pile up memory", async (t) => {
  const { newRoom, join, guestOf } = await setup(t, { messagesPerSecond: 1e6 });
  const room = await newRoom();
  const host = await join(room);
  const slow = await guestOf(room);
  const good = await guestOf(room);
  await slow.next("welcome");
  await good.next("welcome");
  (slow.ws as any)._socket.pause();
  const before = process.memoryUsage().rss;
  for (let i = 0; i < 20_000; i++) await host.send({ ...PLAY, position: i, at: Date.now() });
  await host.send({ ...PLAY, playing: false, at: Date.now() });
  let last;
  do last = await good.next("playback");
  while (last.playing);
  assert.ok(process.memoryUsage().rss - before < 300e6);
});

test("garbage on the socket does not take the server down", async (t) => {
  const { server, base } = await setup(t);
  for (const bytes of ["GET /ws HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n", "\0\0\0", "POST /rooms HTTP/1.1\r\nContent-Length: 5\r\n\r\n{"]) {
    const socket = connect(server.port, "127.0.0.1", () => socket.end(bytes));
    socket.on("error", () => {});
    socket.resume();
    await new Promise((resolve) => socket.on("close", resolve));
  }
  assert.equal((await fetch(`${base}/healthz`)).status, 200);
});

test("X-Forwarded-For is trusted only as far as configured", () => {
  const req = (remoteAddress: string, xff?: string) => ({ socket: { remoteAddress }, headers: { "x-forwarded-for": xff } }) as unknown as IncomingMessage;
  assert.equal(clientIp(req("9.9.9.9", "1.1.1.1"), 0), "9.9.9.9");
  assert.equal(clientIp(req("10.0.0.1", "6.6.6.6, 1.1.1.1"), 1), "1.1.1.1");
  assert.equal(clientIp(req("10.0.0.1"), 1), "10.0.0.1");
  assert.equal(clientIp(req("::ffff:1.2.3.4"), 0), "1.2.3.4");
  assert.equal(clientIp(req("2001:db8:1:2:3::9"), 0), clientIp(req("2001:db8:1:2:ffff::1"), 0));
  assert.notEqual(clientIp(req("2001:db8:1:2::9"), 0), clientIp(req("2001:db8:1:3::9"), 0));
});

after(() => setTimeout(() => process.exit(), 500).unref());
