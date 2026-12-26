import { createHash, timingSafeEqual } from "node:crypto";
import type { Config } from "./config.ts";
import type { CreateRoom, Hello, Member, Playback, ServerMessage, Status } from "./protocol.ts";

/** What a room needs from a connection; the WebSocket details stay in server.ts. */
export interface Peer {
  send(data: string, droppable: boolean): void;
  replaced(): void;
}

const digest = (value: string) => createHash("sha256").update(value).digest();
const matches = (value: string, expected: Buffer) => timingSafeEqual(digest(value), expected);

export class Room {
  readonly id: string;
  readonly joinHash: Buffer;
  readonly hostHash: Buffer;
  readonly #members = new Map<number, { member: Member; peer: Peer }>();
  #nextId = 1;
  #playback: Playback | null = null;
  expiry: NodeJS.Timeout | undefined;

  constructor(id: string, joinHash: Buffer, hostHash: Buffer) {
    this.id = id;
    this.joinHash = joinHash;
    this.hostHash = hostHash;
  }

  get size() {
    return this.#members.size;
  }

  get host() {
    return this.#members.values().find((entry) => entry.member.host);
  }

  join(peer: Peer, host: boolean, profile: string): Member {
    const member: Member = { id: this.#nextId++, host, profile, state: "waiting" };
    this.#members.set(member.id, { member, peer });
    this.#broadcast({ type: "member", member }, member.id);
    const members = [...this.#members.values()].map((entry) => entry.member);
    peer.send(JSON.stringify({ type: "welcome", self: member.id, now: Date.now(), members, playback: this.#playback } satisfies ServerMessage), false);
    return member;
  }

  leave(member: Member): void {
    if (!this.#members.delete(member.id)) return;
    if (member.host && this.#playback?.playing) {
      // Freeze where the host was, so late joiners do not run ahead alone.
      const now = Date.now();
      const { position, rate, at } = this.#playback;
      this.#playback = { ...this.#playback, playing: false, position: position + (now - at) * rate, at: now };
    }
    this.#broadcast({ type: "left", id: member.id });
  }

  setProfile(member: Member, profile: string): void {
    member.profile = profile;
    this.#broadcast({ type: "member", member }, member.id);
  }

  setState(member: Member, state: Status): void {
    if (member.state === state) return;
    member.state = state;
    this.#broadcast({ type: "member", member }, member.id);
  }

  setPlayback(member: Member, playback: Playback): void {
    const now = Date.now();
    // The host stamps in estimated server time; never trust it far from ours.
    this.#playback = { ...playback, at: Math.min(now, Math.max(now - 2000, playback.at)) };
    // Droppable: only the newest state matters to a slow connection.
    this.#broadcast(this.#playback, member.id, true);
  }

  #broadcast(message: ServerMessage, except?: number, droppable = false): void {
    const data = JSON.stringify(message);
    for (const [id, { peer }] of this.#members) if (id !== except) peer.send(data, droppable);
  }
}

export class Rooms {
  readonly #rooms = new Map<string, Room>();
  readonly #config: Config;

  constructor(config: Config) {
    this.#config = config;
  }

  get count() {
    return this.#rooms.size;
  }

  /** Safe to repeat: a host reconnecting after a server restart recreates its room. */
  create({ room: id, joinKey, hostKey }: CreateRoom): "created" | "exists" | "conflict" | "full" {
    const existing = this.#rooms.get(id);
    if (existing) return matches(joinKey, existing.joinHash) && matches(hostKey, existing.hostHash) ? "exists" : "conflict";
    if (this.#rooms.size >= this.#config.maxRooms) return "full";
    const room = new Room(id, digest(joinKey), digest(hostKey));
    this.#rooms.set(id, room);
    this.#expireWithoutHost(room);
    return "created";
  }

  join(peer: Peer, hello: Hello): { room: Room; member: Member } | "invalid-invite" | "room-full" {
    const room = this.#rooms.get(hello.room);
    // Unknown room and wrong key look the same, so room IDs cannot be probed.
    if (!room || !matches(hello.joinKey, room.joinHash)) return "invalid-invite";
    const host = hello.hostKey !== undefined;
    if (host && !matches(hello.hostKey!, room.hostHash)) return "invalid-invite";
    const previous = host ? room.host : undefined;
    if (previous) {
      room.leave(previous.member);
      previous.peer.replaced();
    }
    // Guests cannot take the last seat, so the host can always return.
    if (!host && room.size >= this.#config.maxMembers - (room.host ? 0 : 1)) return "room-full";
    if (host) clearTimeout(room.expiry);
    return { room, member: room.join(peer, host, hello.profile) };
  }

  leave(room: Room, member: Member): void {
    room.leave(member);
    if (member.host && !room.host) this.#expireWithoutHost(room);
  }

  #expireWithoutHost(room: Room): void {
    clearTimeout(room.expiry);
    room.expiry = setTimeout(() => this.#rooms.delete(room.id), this.#config.hostGraceMs).unref();
  }
}
