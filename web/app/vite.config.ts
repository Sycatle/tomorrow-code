import { createHash } from "node:crypto";
import { readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";
import { defineConfig, type Plugin, transformWithEsbuild } from "vite";
import solid from "vite-plugin-solid";

const DEV_SERVER = "http://127.0.0.1:8787";

function walk(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const full = join(dir, name);
    return statSync(full).isDirectory() ? walk(full) : [full];
  });
}

/** Writes `sw.js`: the template with the list of built files to precache and a version hashed from them. */
function serviceWorker(): Plugin {
  let outDir = "dist";
  return {
    name: "tmrw-service-worker",
    apply: "build",
    configResolved(config) {
      outDir = config.build.outDir;
    },
    async closeBundle() {
      const files = walk(outDir).filter((f) => !f.endsWith(".map") && !f.endsWith("sw.js"));
      const hash = createHash("sha256");
      for (const f of files.sort()) hash.update(f).update(readFileSync(f));
      const urls = ["/", ...files.map((f) => `/${relative(outDir, f)}`).filter((u) => u !== "/index.html")];
      const template = readFileSync("sw/sw.template.js", "utf8");
      const push = await transformWithEsbuild(readFileSync("src/sw/push.ts", "utf8"), "push.ts", {
        loader: "ts",
        format: "esm",
        target: "es2022",
      });
      const pushCode = push.code.replace(/^export \{[^}]*\};?$/gm, "").replace(/^export /gm, "");
      writeFileSync(
        join(outDir, "sw.js"),
        template
          .replace("__VERSION__", hash.digest("hex").slice(0, 12))
          .replaceAll("__PRECACHE__", JSON.stringify(urls))
          .replace("__PUSH__;", () => pushCode),
      );
    },
  };
}

export default defineConfig({
  plugins: [solid(), serviceWorker()],
  // The Code page loads these lazily: pre-bundled, so the dev server does not reload when they are first met.
  optimizeDeps: { include: ["@xterm/xterm", "@xterm/addon-fit"] },
  build: {
    target: "es2022",
    cssCodeSplit: true,
    assetsInlineLimit: 0,
    rollupOptions: {
      // One runtime chunk: left to itself the bundler splits solid-js into core, web and store, which compresses worse.
      output: { manualChunks: (id) => (id.includes("/solid-js/") ? "solid" : undefined) },
    },
  },
  server: { proxy: { "/api": { target: DEV_SERVER, ws: true } } },
  test: { environment: "node" },
});
