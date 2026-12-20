import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  test: {
    environment: "jsdom",
    globals: false,
    include: ["src/**/*.test.{ts,tsx}", "tests/**/*.test.{ts,tsx}"],
    // No test loads a stylesheet into the page, but the theme test reads
    // the window's own as text (`?raw`) — which the runner hands over only
    // for a file it is told to process.
    css: { include: [/styles\.css/] },
  },
});
