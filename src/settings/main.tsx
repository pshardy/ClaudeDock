// Entry for the Settings webview (pages/settings.html → "settings" window).
// A normal decorated window (native title bar + close), shown from the tray.
// StrictMode is fine here — its only effects are idempotent event
// subscriptions.

import React from "react";
import ReactDOM from "react-dom/client";
import SettingsApp from "./SettingsApp";
import "../index.css";

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <SettingsApp />
  </React.StrictMode>,
);
