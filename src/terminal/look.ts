// How the dock's terminals look: the font, the spacing and the colors that the
// user picks under Settings > Terminal, as options for xterm.

import "@fontsource-variable/geist-mono";
import "@fontsource-variable/geist-mono/wght-italic.css";
import "@fontsource-variable/jetbrains-mono";
import "@fontsource-variable/jetbrains-mono/wght-italic.css";
import { useEffect, useMemo, useState } from "react";
import type { ITerminalOptions, ITheme } from "@xterm/xterm";
import { useSettings } from "@/store/settings";
import type { AppSettings } from "@/types";

type Font = AppSettings["terminalFont"];
type Spacing = AppSettings["terminalSpacing"];
type Colors = AppSettings["terminalColors"];

export interface TerminalLook {
  options: Pick<
    ITerminalOptions,
    "fontFamily" | "lineHeight" | "theme" | "cursorStyle" | "cursorWidth"
  >;
  /** Classes with the space between the window's edge and the text. */
  padding: string;
  /** The most columns that a terminal gets, or null for as many as fit. */
  maxCols: number | null;
}

/** The columns of a terminal while the setting "Limit line length" is on. */
const LIMITED_COLS = 120;

/** `lineHeight` multiplies the height that the font itself asks for. Cascadia
 *  Mono asks for less than the other two, so it needs a larger factor to get
 *  rows of about the same height. xterm refuses a factor below 1. */
const FONTS: Record<Font, { family: string; lineHeight: Record<Spacing, number> }> = {
  "geist-mono": {
    family: "Geist Mono Variable",
    lineHeight: { compact: 1, normal: 1.05, relaxed: 1.2 },
  },
  "jetbrains-mono": {
    family: "JetBrains Mono Variable",
    lineHeight: { compact: 1, normal: 1.05, relaxed: 1.2 },
  },
  cascadia: {
    family: "Cascadia Mono",
    lineHeight: { compact: 1, normal: 1.2, relaxed: 1.35 },
  },
};

/** Fonts for the characters that the chosen font lacks. Cascadia Mono ships
 *  with Windows 11 and has the braille characters that Claude Code animates
 *  with. Consolas is on every Windows. */
const FALLBACK_FONTS = '"Cascadia Mono", Consolas, monospace';

/** The right side has less, because xterm keeps room for its scrollbar there. */
const PADDING: Record<Spacing, string> = {
  compact: "p-1.5",
  normal: "pt-3.5 pr-1.5 pb-2 pl-5",
  relaxed: "pt-3.5 pr-1.5 pb-2 pl-5",
};

/** The default colors. The background is the app's own. All colors except
 *  black are light enough to read on it. */
const CLEAR: ITheme = {
  background: "#0A0A0A",
  foreground: "#D4D4D8",
  cursor: "#D4D4D8",
  selectionBackground: "#404040",
  black: "#18181B",
  red: "#F87171",
  green: "#4ADE80",
  yellow: "#FACC15",
  blue: "#60A5FA",
  magenta: "#C084FC",
  cyan: "#22D3EE",
  white: "#D4D4D8",
  brightBlack: "#8B8B94",
  brightRed: "#FCA5A5",
  brightGreen: "#86EFAC",
  brightYellow: "#FDE047",
  brightBlue: "#93C5FD",
  brightMagenta: "#D8B4FE",
  brightCyan: "#67E8F9",
  brightWhite: "#FAFAFA",
};

/** Campbell, the default colors of Windows Terminal. */
const CONSOLE: ITheme = {
  background: "#0C0C0C",
  foreground: "#CCCCCC",
  cursor: "#CCCCCC",
  selectionBackground: "#404040",
  black: "#0C0C0C",
  red: "#C50F1F",
  green: "#13A10E",
  yellow: "#C19C00",
  blue: "#0037DA",
  magenta: "#881798",
  cyan: "#3A96DD",
  white: "#CCCCCC",
  brightBlack: "#767676",
  brightRed: "#E74856",
  brightGreen: "#16C60C",
  brightYellow: "#F9F1A5",
  brightBlue: "#3B78FF",
  brightMagenta: "#B4009E",
  brightCyan: "#61D6D6",
  brightWhite: "#F2F2F2",
};

const COLORS: Record<Colors, Pick<ITerminalOptions, "theme" | "cursorStyle" | "cursorWidth">> = {
  clear: { theme: CLEAR, cursorStyle: "bar", cursorWidth: 2 },
  console: { theme: CONSOLE, cursorStyle: "block", cursorWidth: 1 },
};

/** How long the terminals wait for the settings, and then for the font, before
 *  they open without them. A font that loads later than this is only measured
 *  after the next change of the font or its size. */
const WAIT_MS = 1500;

/** Loads every file of a bundled font. The browser would otherwise load a file
 *  when its first character is drawn, and xterm would keep the picture of that
 *  character in another font. Never rejects. */
async function loadFont(font: Font): Promise<void> {
  const { family } = FONTS[font];
  const files = [...document.fonts].filter((f) => f.family.replace(/["']/g, "") === family);
  await Promise.race([
    Promise.allSettled(files.map((f) => f.load())),
    new Promise((resolve) => window.setTimeout(resolve, WAIT_MS)),
  ]);
}

/** The look from the settings, or null until its font has loaded. xterm
 *  measures the font when a terminal opens, so a terminal that opened earlier
 *  would get a grid of the wrong size and resize its program twice. After a
 *  change of the font, this keeps returning the old one until the new one has
 *  loaded. */
export function useTerminalLook(): TerminalLook | null {
  const settings = useSettings((s) => s.settings);
  const [waited, setWaited] = useState(false);
  useEffect(() => {
    const timer = window.setTimeout(() => setWaited(true), WAIT_MS);
    return () => window.clearTimeout(timer);
  }, []);

  const wanted: Font | null = settings?.terminalFont ?? (waited ? "geist-mono" : null);
  const [font, setFont] = useState<Font | null>(null);
  useEffect(() => {
    if (!wanted) return;
    let current = true;
    void loadFont(wanted).then(() => {
      if (current) setFont(wanted);
    });
    return () => {
      current = false;
    };
  }, [wanted]);

  const spacing = settings?.terminalSpacing ?? "normal";
  const colors = settings?.terminalColors ?? "clear";
  const limitWidth = settings?.terminalLimitWidth ?? false;
  return useMemo(() => {
    if (!font) return null;
    const { family, lineHeight } = FONTS[font];
    return {
      options: {
        fontFamily: `"${family}", ${FALLBACK_FONTS}`,
        lineHeight: lineHeight[spacing],
        ...COLORS[colors],
      },
      padding: PADDING[spacing],
      maxCols: limitWidth ? LIMITED_COLS : null,
    };
  }, [font, spacing, colors, limitWidth]);
}
