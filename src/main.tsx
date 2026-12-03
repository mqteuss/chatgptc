import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import { applyUiSettingsToDom, loadUiSettings } from "./lib/uiSettings";
import "./styles/tokens.css";
import "./styles/app.css";

applyUiSettingsToDom(loadUiSettings());

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
