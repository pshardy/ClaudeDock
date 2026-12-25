// The mouse's back and forward buttons, for the panel and the terminal window.
// Windows sends them to the window under the pointer, focused or not.

import { useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";

export type NavDirection = "back" | "forward";

/** Goes to the previous or next visited session. A failure, such as an elevated
 *  IDE, reaches the panel's banner through the `nav-error` event. */
export function navigate(direction: NavDirection) {
  void invoke("nav_go", { direction }).catch(() => {});
}

/** `MouseEvent.button` for the back and forward buttons. */
const DIRECTIONS: Record<number, NavDirection | undefined> = { 3: "back", 4: "forward" };

/** Makes the mouse's back and forward buttons navigate between sessions in this
 *  window. The listeners run in the capture phase and stop the event, so
 *  neither WebView2's page history nor xterm's mouse reporting sees it. */
export function useMouseNav() {
  useEffect(() => {
    const onMouse = (e: MouseEvent) => {
      const direction = DIRECTIONS[e.button];
      if (!direction) return;
      e.preventDefault();
      e.stopPropagation();
      if (e.type === "mouseup") navigate(direction);
    };
    const types = ["mousedown", "mouseup", "auxclick"] as const;
    for (const type of types) document.addEventListener(type, onMouse, true);
    return () => {
      for (const type of types) document.removeEventListener(type, onMouse, true);
    };
  }, []);
}
