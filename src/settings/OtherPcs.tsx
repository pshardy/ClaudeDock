// The "Other PCs" section: whether docks on other PCs may use this one, and the
// PCs that this dock connects to. Every change is saved at once and applied to
// the running connections.
//
// A PC is entered as a host for `ssh`, and the backend turns it into the command
// that is stored. A PC with another command, written into settings.json by hand,
// keeps it, and only its name and color can be changed here.

import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { cn } from "@/lib/utils";
import { colorForName, PC_COLORS, pcColor, type PcColor } from "@/lib/pcColor";
import { useRemote } from "@/store/remote";
import { updateSettings, useSettings } from "@/store/settings";
import type { RemotePcSetting } from "@/types";

const input =
  "min-w-0 rounded-md border border-border bg-transparent px-2 py-1 text-xs text-foreground outline-none placeholder:text-muted-foreground focus-visible:ring-1 focus-visible:ring-ring disabled:opacity-60";
const button =
  "shrink-0 rounded-md border border-border px-2 py-1 text-xs text-foreground transition-colors hover:bg-accent disabled:opacity-40 disabled:hover:bg-transparent";

/** The host in a command that `remote_ssh_command` made, or null for another
 *  command. The host stands before the program to run. */
function hostOf(command: string[]): string | null {
  const last = command[command.length - 1] ?? "";
  return command[0] === "ssh" && last.includes("claude-dock-remote")
    ? (command[command.length - 2] ?? null)
    : null;
}

/** An id for a new PC that no other one has. It stays when the name changes. */
function newId(label: string, pcs: RemotePcSetting[]): string {
  const base = label.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "") || "pc";
  let id = base;
  for (let n = 2; pcs.some((p) => p.id === id); n++) id = `${base}-${n}`;
  return id;
}

export function OtherPcs({ pcs }: { pcs: RemotePcSetting[] }) {
  const [name, setName] = useState("");
  const [host, setHost] = useState("");
  const [error, setError] = useState<string | null>(null);

  // The list as it is now. A change can come after a wait, and must not undo
  // another one that was made in between.
  const present = () => useSettings.getState().settings?.remotePcs ?? pcs;
  const save = (remotePcs: RemotePcSetting[]) => updateSettings({ remotePcs });

  const add = async () => {
    try {
      const command = await invoke<string[]>("remote_ssh_command", { host });
      const all = present();
      await save([...all, { id: newId(name || host, all), name: name.trim(), command }]);
      setName("");
      setHost("");
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  };

  return (
    <>
      {pcs.map((pc) => (
        <PcRow
          key={pc.id}
          pc={pc}
          onChange={(change) => void save(present().map((p) => (p.id === pc.id ? change(p) : p)))}
          onRemove={() => void save(present().filter((p) => p.id !== pc.id))}
        />
      ))}
      <form
        className="flex flex-col gap-2 py-3"
        onSubmit={(e) => {
          e.preventDefault();
          void add();
        }}
      >
        <div className="flex flex-col gap-0.5">
          <span className="text-sm font-medium text-foreground">Add a PC</span>
          <span className="text-xs leading-relaxed text-muted-foreground">
            Claude Dock must run there and let other PCs connect. SSH must reach it with a key,
            without a password.
          </span>
        </div>
        <div className="flex gap-2">
          <input
            className={cn(input, "flex-1")}
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder="Name (optional)"
            aria-label="Name of the new PC"
          />
          <input
            className={cn(input, "flex-1")}
            value={host}
            onChange={(e) => setHost(e.target.value)}
            placeholder="user@pc"
            aria-label="SSH host of the new PC"
            spellCheck={false}
          />
          <button type="submit" disabled={!host.trim()} className={button}>
            Add
          </button>
        </div>
        {error && <span className="text-xs text-destructive">{error}</span>}
      </form>
    </>
  );
}

function PcRow({
  pc,
  onChange,
  onRemove,
}: {
  pc: RemotePcSetting;
  onChange: (change: (pc: RemotePcSetting) => RemotePcSetting) => void;
  onRemove: () => void;
}) {
  const live = useRemote((s) => s.pcs.find((p) => p.id === pc.id));
  const shownName = pc.name.trim() || live?.name || pc.id;
  const host = hostOf(pc.command);
  const [name, setName] = useState(pc.name);
  const [newHost, setNewHost] = useState(host ?? "");
  const [error, setError] = useState<string | null>(null);
  // Another window can change the settings too.
  useEffect(() => setName(pc.name), [pc.name]);
  useEffect(() => setNewHost(host ?? ""), [host]);

  const commitHost = async () => {
    if (host === null || newHost.trim() === host) return;
    try {
      const command = await invoke<string[]>("remote_ssh_command", { host: newHost });
      onChange((p) => ({ ...p, command }));
      setError(null);
    } catch (e) {
      setError(String(e));
      setNewHost(host);
    }
  };
  const leaveOnEnter = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter") e.currentTarget.blur();
  };

  const own = colorForName(shownName);
  const color = pcColor(shownName, pc.color);
  const pick = (c: PcColor) => {
    // The name's own color is stored as no choice, so it follows a new name.
    onChange(({ color: _, ...rest }) => (c === own ? rest : { ...rest, color: c }));
  };

  const status =
    live?.status === "connected"
      ? "Connected"
      : live?.status === "unreachable"
        ? `Not reachable${live.error ? `: ${live.error}` : ""}`
        : "Connecting…";

  return (
    <div className="flex flex-col gap-2 py-3">
      <div className="flex items-center gap-2">
        <input
          className={cn(input, "flex-1 font-medium")}
          style={{ color }}
          value={name}
          onChange={(e) => setName(e.target.value)}
          onBlur={() => name.trim() !== pc.name && onChange((p) => ({ ...p, name: name.trim() }))}
          onKeyDown={leaveOnEnter}
          placeholder={live?.name ?? pc.id}
          aria-label={`Name of ${shownName}`}
        />
        <input
          className={cn(input, "flex-1")}
          value={host === null ? "Own command" : newHost}
          disabled={host === null}
          onChange={(e) => setNewHost(e.target.value)}
          onBlur={() => void commitHost()}
          onKeyDown={leaveOnEnter}
          aria-label={`SSH host of ${shownName}`}
          title={pc.command.join(" ")}
          spellCheck={false}
        />
        <button
          type="button"
          onClick={onRemove}
          title="Stop showing this PC. Its terminals keep running there."
          className={button}
        >
          Remove
        </button>
      </div>
      <div className="flex items-center gap-1.5" role="radiogroup" aria-label={`Color of ${shownName}`}>
        {(Object.entries(PC_COLORS) as [PcColor, string][]).map(([key, value]) => (
          <button
            key={key}
            type="button"
            role="radio"
            aria-checked={value === color}
            aria-label={key}
            title={key === own ? `${key}, the color for this name` : key}
            onClick={() => pick(key)}
            style={{ backgroundColor: value }}
            className={cn(
              "h-4 w-4 shrink-0 rounded-full outline-offset-2 focus-visible:outline-2 focus-visible:outline-ring",
              value === color && "outline-2 outline-foreground",
            )}
          />
        ))}
        <span className="ml-2 min-w-0 truncate text-xs text-muted-foreground" title={status}>
          {status}
        </span>
      </div>
      {error && <span className="text-xs text-destructive">{error}</span>}
    </div>
  );
}
