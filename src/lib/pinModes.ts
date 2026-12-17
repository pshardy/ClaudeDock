// The dock's pin modes, as the header's pin menu and the Settings window show
// them. "always" floats above every window, "smart" floats but drops below
// whichever window you're actively using, and "off" is a normal window. The
// backend (win::topmost) enforces the mode; the chosen one lives in the shared
// settings store.

import type { AppSettings } from "@/types";

export const PIN_MODES: { value: AppSettings["pinMode"]; label: string; hint: string }[] = [
  { value: "always", label: "Always on top", hint: "Float above every window." },
  { value: "smart", label: "Smart", hint: "Yield to the window you're using." },
  { value: "off", label: "Unpinned", hint: "Normal window. Others can cover it." },
];
