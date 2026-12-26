export interface Config {
  port: number;
  /** Number of reverse proxies in front of the server. 0 ignores X-Forwarded-For. */
  proxyHops: number;
  maxRooms: number;
  maxMembers: number;
  maxConnections: number;
  maxConnectionsPerIp: number;
  /** Room creations plus rejected joins allowed per IP per minute. */
  maxAttemptsPerMinute: number;
  /** Sustained messages per second for one connection; twice this may burst. */
  messagesPerSecond: number;
  /** How long a room survives without its host. */
  hostGraceMs: number;
  /** How long a new room waits for its host to connect. */
  newRoomMs: number;
  helloTimeoutMs: number;
  heartbeatMs: number;
}

export const defaults: Config = {
  port: 8080,
  proxyHops: 0,
  maxRooms: 1000,
  maxMembers: 20,
  maxConnections: 5000,
  maxConnectionsPerIp: 20,
  maxAttemptsPerMinute: 20,
  messagesPerSecond: 20,
  hostGraceMs: 5 * 60_000,
  newRoomMs: 30_000,
  helloTimeoutMs: 5_000,
  heartbeatMs: 15_000,
};

export function fromEnv(env: NodeJS.ProcessEnv): Config {
  const int = (name: string, fallback: number) => {
    const raw = env[name];
    if (raw === undefined || raw === "") return fallback;
    const value = Number(raw);
    if (!Number.isInteger(value) || value < 0) throw new Error(`${name} must be a whole number, got "${raw}"`);
    return value;
  };
  return {
    ...defaults,
    port: int("PORT", defaults.port),
    proxyHops: int("PROXY_HOPS", defaults.proxyHops),
    maxRooms: int("MAX_ROOMS", defaults.maxRooms),
    maxMembers: int("MAX_MEMBERS", defaults.maxMembers),
    maxConnections: int("MAX_CONNECTIONS", defaults.maxConnections),
    maxConnectionsPerIp: int("MAX_CONNECTIONS_PER_IP", defaults.maxConnectionsPerIp),
    maxAttemptsPerMinute: int("MAX_ATTEMPTS_PER_MINUTE", defaults.maxAttemptsPerMinute),
  };
}
