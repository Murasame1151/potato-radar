import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Tauri expects a fixed port and loads ./ relative assets from disk.
export default defineConfig({
  plugins: [react()],
  base: "./",
  server: { port: 5173, strictPort: true, host: "127.0.0.1" },
});
