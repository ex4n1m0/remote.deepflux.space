/// <reference types="vite/client" />
import React from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import { applyTheme, readTheme } from "./theme";
import "./styles.css";

const root = document.getElementById("root");
if (!root) {
  throw new Error("#root missing in index.html");
}

// The look this machine kept goes on the root before the first draw, so
// the window never flashes the other theme (theme.ts).
applyTheme(readTheme());

createRoot(root).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
