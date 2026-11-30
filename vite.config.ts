import { readFileSync } from "node:fs";
import { defineConfig } from "vite";

// Read name/version/repository from the workspace Cargo.toml so the browser
// dev mode (no Tauri backend) shows the same values as the packaged app.
const cargoToml = readFileSync(new URL("./Cargo.toml", import.meta.url), "utf8");
const field = (key: string) =>
  new RegExp(`^${key}\\s*=\\s*"([^"]*)"`, "m").exec(cargoToml)?.[1] ?? "";

const host = process.env.TAURI_DEV_HOST;

export default defineConfig({
  define: {
    __APP_VERSION__: JSON.stringify(field("version")),
    __APP_REPOSITORY__: JSON.stringify(field("repository")),
  },
  // Tauri expects a fixed port and must see Rust errors in the terminal.
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    watch: { ignored: ["**/src-tauri/**", "**/target/**"] },
  },
  envPrefix: ["VITE_", "TAURI_ENV_"],
  build: {
    outDir: "dist",
    target: process.env.TAURI_ENV_PLATFORM === "windows" ? "chrome105" : "safari13",
    minify: process.env.TAURI_ENV_DEBUG ? false : "esbuild",
    sourcemap: !!process.env.TAURI_ENV_DEBUG,
  },
});
