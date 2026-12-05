import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { adoptToken, takeTokenFromUrl } from "./api";
import "./styles.css";

// Before the UI reads its navigation state from the fragment. A token from
// the URL is tried before the first render, so that the first requests use
// it if the server accepts it.
const fromUrl = takeTokenFromUrl();
(fromUrl === null ? Promise.resolve(false) : adoptToken(fromUrl)).then(() =>
  createRoot(document.getElementById("root")!).render(
    <StrictMode>
      <App />
    </StrictMode>,
  ),
);
