import type { IncomingMessage } from "node:http";
import { isIPv6 } from "node:net";

/**
 * The address limits apply to. Only the entries added by our own proxies are
 * trusted; anything further left in X-Forwarded-For is client-supplied.
 */
export function clientIp(req: IncomingMessage, proxyHops: number): string {
  const direct = req.socket.remoteAddress ?? "unknown";
  if (proxyHops === 0) return normalize(direct);
  const forwarded = [req.headers["x-forwarded-for"] ?? []].flat().join(",").split(",").map((s) => s.trim()).filter(Boolean);
  const chain = [...forwarded, direct];
  return normalize(chain[Math.max(0, chain.length - 1 - proxyHops)]!);
}

function normalize(ip: string): string {
  const v4 = /^::ffff:(\d+\.\d+\.\d+\.\d+)$/i.exec(ip);
  if (v4) return v4[1]!;
  if (!isIPv6(ip)) return ip;
  // One IPv6 customer normally controls a whole /64, so limit by that.
  const [head = "", tail] = ip.split("%")[0]!.split("::");
  const left = head ? head.split(":") : [];
  const right = tail ? tail.split(":") : [];
  const full = tail === undefined ? left : [...left, ...Array(Math.max(0, 8 - left.length - right.length)).fill("0"), ...right];
  return full.slice(0, 4).map((part) => parseInt(part, 16).toString(16)).join(":") + "::/64";
}

/** Counts events per key in one-minute windows. */
export class AttemptLimiter {
  #counts = new Map<string, number>();
  #max: number;
  #timer: NodeJS.Timeout;

  constructor(max: number) {
    this.#max = max;
    this.#timer = setInterval(() => this.#counts.clear(), 60_000).unref();
  }
  blocked(key: string): boolean {
    return (this.#counts.get(key) ?? 0) >= this.#max;
  }
  record(key: string): void {
    this.#counts.set(key, (this.#counts.get(key) ?? 0) + 1);
  }
  stop(): void {
    clearInterval(this.#timer);
  }
}

/** Token bucket for one connection. */
export class MessageBudget {
  #tokens: number;
  #last = performance.now();
  #perSecond: number;

  constructor(perSecond: number) {
    this.#perSecond = perSecond;
    this.#tokens = perSecond * 2;
  }
  take(cost = 1): boolean {
    const now = performance.now();
    this.#tokens = Math.min(this.#perSecond * 2, this.#tokens + ((now - this.#last) / 1000) * this.#perSecond);
    this.#last = now;
    if (this.#tokens < cost) return false;
    this.#tokens -= cost;
    return true;
  }
}
