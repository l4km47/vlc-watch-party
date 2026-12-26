// Collects the license texts of every crate built into the Windows app.
// Usage: node scripts/licenses.mjs > THIRD-PARTY-LICENSES.txt
import { execFileSync } from "node:child_process";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";

const target = "x86_64-pc-windows-msvc";
const run = (...args) => execFileSync("cargo", args, { encoding: "utf8", maxBuffer: 1e9 });
const used = new Set(run("tree", "-p", "vlc-watch-party", "--target", target, "-e", "normal", "--prefix", "none", "--format", "{p}")
  .split("\n").map((line) => line.split(" ").slice(0, 2).join(" ")));
const { packages } = JSON.parse(run("metadata", "--format-version", "1", "--locked", "--filter-platform", target));

const texts = new Map();
const missing = [];
for (const p of packages.filter((p) => p.source && used.has(`${p.name} v${p.version}`))) {
  const folder = dirname(p.manifest_path);
  const files = readdirSync(folder, { withFileTypes: true }).filter((f) => f.isFile() && /^(licen[sc]e|copying|notice|copyright)/i.test(f.name));
  const title = `${p.name} ${p.version} (${p.license ?? "see text"}) ${p.repository ?? ""}`;
  if (files.length === 0) missing.push(title);
  for (const file of files) {
    const text = readFileSync(join(folder, file.name), "utf8").replaceAll("\r\n", "\n").trim();
    texts.set(text, [...(texts.get(text) ?? []), title]);
  }
}
const line = "=".repeat(78);
console.log("VLC Watch Party includes the following open source software.\n");
for (const [text, titles] of texts) console.log(`${line}\n${titles.join("\n")}\n${line}\n\n${text}\n`);
console.log(`${line}\nPublished without a separate license file; the license is as named:\n${line}\n\n${missing.join("\n")}`);
console.error(`${used.size} crates, ${texts.size} texts, ${missing.length} without a file`);
