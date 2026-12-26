import { z } from "zod";

export const PROTOCOL_VERSION = 1;

/** base64url, no padding, of exactly `bytes` bytes. */
const key = (bytes: number) => z.string().length(Math.ceil((bytes * 4) / 3)).regex(/^[A-Za-z0-9_-]+$/);

const roomId = key(16);
const secretKey = key(32);
/** Encrypted by the app (name, file details). The server cannot read it. */
const profile = z.string().min(1).max(2048).regex(/^[A-Za-z0-9_-]+$/);

export const createRoom = z.strictObject({ room: roomId, joinKey: secretKey, hostKey: secretKey });

export const hello = z.strictObject({
  type: z.literal("hello"),
  v: z.literal(PROTOCOL_VERSION),
  room: roomId,
  joinKey: secretKey,
  hostKey: secretKey.optional(),
  profile,
});

const playback = z.strictObject({
  type: z.literal("playback"),
  playing: z.boolean(),
  /** Position in the file, in ms, at server time `at`. */
  position: z.number().min(0).max(360_000_000),
  rate: z.number().min(0.25).max(4),
  at: z.number().finite(),
});

const status = z.strictObject({
  type: z.literal("status"),
  state: z.enum(["waiting", "synced", "adjusting", "away"]),
});

export const clientMessage = z.discriminatedUnion("type", [
  z.strictObject({ type: z.literal("ping"), t: z.number().finite() }),
  z.strictObject({ type: z.literal("profile"), profile }),
  playback,
  status,
]);

export type CreateRoom = z.infer<typeof createRoom>;
export type Hello = z.infer<typeof hello>;
export type Playback = z.infer<typeof playback>;
export type Status = z.infer<typeof status>["state"];

export interface Member {
  id: number;
  host: boolean;
  profile: string;
  state: Status;
}

export type ErrorCode = "invalid-message" | "invalid-invite" | "room-full" | "too-fast" | "replaced" | "busy";

export type ServerMessage =
  | { type: "welcome"; self: number; now: number; members: Member[]; playback: Playback | null }
  | { type: "member"; member: Member }
  | { type: "left"; id: number }
  | { type: "pong"; t: number; now: number }
  | { type: "error"; code: ErrorCode }
  | Playback;
