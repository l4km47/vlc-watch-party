import { fromEnv } from "./config.ts";
import { startServer } from "./server.ts";

const server = await startServer(fromEnv(process.env));
console.log(`listening on port ${server.port}`);

for (const signal of ["SIGINT", "SIGTERM"] as const) {
  process.once(signal, () => void server.close().then(() => process.exit(0)));
}
