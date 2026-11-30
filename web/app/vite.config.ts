import { defineConfig } from "vite";
import solid from "vite-plugin-solid";

const DEV_SERVER = "http://127.0.0.1:8787";

export default defineConfig({
  plugins: [solid()],
  build: { target: "es2022", cssCodeSplit: true, assetsInlineLimit: 0 },
  server: { proxy: { "/snapshot": DEV_SERVER, "/events": DEV_SERVER, "/commands": DEV_SERVER } },
  test: { environment: "node" },
});
