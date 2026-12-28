// Entry for the terminal-viewport webview (pages/terminal.html → "terminal"
// window).
//
// Deliberately NO StrictMode: its dev-mode double-mounted effects would attach
// two output channels per PTY and double xterm instances. The panel keeps
// StrictMode; this window's effects manage external resources and must run
// exactly once.

import ReactDOM from "react-dom/client";
import TerminalApp from "./TerminalApp";
import "../index.css";
import "@xterm/xterm/css/xterm.css";
import "./xterm.css";

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <TerminalApp />,
);
