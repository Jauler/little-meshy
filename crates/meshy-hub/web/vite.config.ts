import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  // The page doesn't have to know its address
  base: "./",
  plugins: [react()],
  build: {
    target: ["chrome123", "firefox121", "safari17.5"],
    assetsInlineLimit: 0,
    modulePreload: false,
    rollupOptions: {
      output: {
        // The hub includes the files by these names, see build.rs
        entryFileNames: "app.js",
        assetFileNames: ({ names }) => {
          const name = names[0] ?? "";
          if (name.endsWith(".css")) return "app.css";
          return name.startsWith("geist-mono") ? "geist-mono.woff2" : "geist.woff2";
        },
      },
    },
  },
});
