// Entry for the plan review webview (pages/plan.html → the "plan" window).
// A normal decorated window: it holds a long document the user reads for
// minutes, so it behaves like a document window rather than a tray popover.
//
// StrictMode is fine here — the effects are idempotent event subscriptions, not
// external resources like the terminal window's PTY channels.

import React from "react";
import ReactDOM from "react-dom/client";
import PlanApp from "./PlanApp";
import "../index.css";

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <PlanApp />
  </React.StrictMode>,
);
