import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// `npm run dev` proxies the API to a running `filestore serve` (default port).
// The API needs the access token as a cookie, and cookies are per host: the
// dev server listens on the host that `filestore serve` prints in its URL,
// so opening that URL once lets http://127.0.0.1:5173/ use the API too.
export default defineConfig({
  plugins: [react()],
  server: {
    host: "127.0.0.1",
    proxy: { "/api": "http://127.0.0.1:7878" },
  },
});
