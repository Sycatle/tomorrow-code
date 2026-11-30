// Budgets du premier chargement : JS et CSS référencés par index.html, compressés en brotli.
// Cibles de la spec § 1 : ≤ 40 Ko de JS, ≤ 10 Ko de CSS. Échoue au-delà.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { brotliCompressSync } from "node:zlib";

const DIST = "dist";
const LIMITS = { js: 40 * 1024, css: 10 * 1024 };

const html = readFileSync(join(DIST, "index.html"), "utf8");
const refs = [...html.matchAll(/(?:src|href)="(\/assets\/[^"]+)"/g)].map((m) => m[1] as string);

// Follows static imports of the entry modules: they load before first render.
const seen = new Set<string>();
const queue = refs.filter((r) => r.endsWith(".js"));
while (queue.length > 0) {
  const url = queue.pop() as string;
  if (seen.has(url)) continue;
  seen.add(url);
  const code = readFileSync(join(DIST, url), "utf8");
  for (const m of code.matchAll(/(?:from|import)\s*["']\.\/([^"']+\.js)["']/g)) queue.push(`/assets/${m[1]}`);
}

const size = (urls: string[]) =>
  urls.reduce((total, url) => total + brotliCompressSync(readFileSync(join(DIST, url))).length, 0);

const js = size([...seen]);
const css = size(refs.filter((r) => r.endsWith(".css")));
const kb = (n: number) => `${(n / 1024).toFixed(2)} Ko`;
console.log(`JS  ${kb(js)} brotli (limite ${kb(LIMITS.js)}) · ${seen.size} fichier(s)`);
console.log(`CSS ${kb(css)} brotli (limite ${kb(LIMITS.css)})`);
if (js > LIMITS.js || css > LIMITS.css) {
  console.error("Budget dépassé");
  process.exit(1);
}
