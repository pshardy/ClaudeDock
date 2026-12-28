// The colors that mark other PCs. A PC's color comes from its name, so the same
// name has the same color in every dock and after every restart. Two names can
// therefore share a color. The user can pick another one in Settings.
//
// Every color has a contrast of at least 5:1 against the panel's background,
// its cards and a highlighted row, so the PC's name is readable in it. Each one
// is also clearly apart from the near-white of this PC's name, and from the
// colors that stand for a state: green, sky blue, amber, red and slate.

export const PC_COLORS = {
  violet: "#b79dfb",
  pink: "#f58cc4",
  blue: "#6f8dff",
  lime: "#b5cf4a",
  magenta: "#d86cf0",
  orange: "#d2902d",
} as const;

export type PcColor = keyof typeof PC_COLORS;

const NAMES = Object.keys(PC_COLORS) as PcColor[];

/** The colors that a name can get. Orange is only for the user to choose,
 *  because beside a failed job it looks like an error too. */
const FOR_NAMES: PcColor[] = NAMES.filter((n) => n !== "orange");

/** The color that belongs to a PC's name. Case and spaces around it don't
 *  matter. The hash is FNV-1a over the UTF-16 code units. Changing it, or the
 *  order or number of the colors, changes the colors that users know. */
export function colorForName(name: string): PcColor {
  let hash = 0x811c9dc5;
  for (const c of name.trim().toLowerCase()) {
    for (let i = 0; i < c.length; i++) {
      hash = Math.imul(hash ^ c.charCodeAt(i), 0x01000193) >>> 0;
    }
  }
  // The low bits of FNV-1a are its weakest, so the high ones are mixed in.
  const mixed = (hash ^ (hash >>> 15)) >>> 0;
  const first = NAMES[mixed % NAMES.length];
  // Only the names that fall on orange choose again, so all others keep the
  // color that they had when it was still given out.
  return FOR_NAMES.includes(first)
    ? first
    : FOR_NAMES[Math.floor(mixed / NAMES.length) % FOR_NAMES.length];
}

/** The CSS color of a PC: the user's choice, or the one for its name. */
export function pcColor(name: string, chosen: string | null | undefined): string {
  return PC_COLORS[
    chosen != null && chosen in PC_COLORS ? (chosen as PcColor) : colorForName(name)
  ];
}
