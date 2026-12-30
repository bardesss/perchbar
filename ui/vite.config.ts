import { defineConfig } from "vitest/config";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import { svelteTesting } from "@testing-library/svelte/vite";

// Built into ui/dist, which the Rust build embeds. Tauri serves it from its
// own protocol, so asset paths stay relative.
export default defineConfig({
  // svelteTesting only acts under vitest. A test that mounts a component
  // starts with `// @vitest-environment jsdom`.
  plugins: [svelte(), svelteTesting()],
  base: "./",
  clearScreen: false,
  // What's new shows the changelog, the one file from outside this folder.
  // Vite checks the path with and without `?raw`. Vitest only allows the one
  // without when it reads the importer from its cache, so both are listed.
  server: { fs: { allow: [".", "../CHANGELOG.md", "../CHANGELOG.md?raw"] } },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    target: "es2022",
  },
  test: {
    include: ["src/**/*.test.ts"],
  },
});
