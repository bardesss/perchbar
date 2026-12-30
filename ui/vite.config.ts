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
  build: {
    outDir: "dist",
    emptyOutDir: true,
    target: "es2022",
  },
  test: {
    include: ["src/**/*.test.ts"],
  },
});
