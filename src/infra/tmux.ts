import { must, run, sleep } from "./shell.js";

/**
 * Thin wrapper around tmux. Every command goes through the socket saved by `agent-bus up`, so that
 * the MCP server and hooks running under Codex (filtered env, no $TMUX) still reach the right server.
 */
export class Tmux {
  constructor(
    private socket: string | null,
    private bin = "tmux",
  ) {}

  private args(rest: string[]): string[] {
    return this.socket ? ["-S", this.socket, ...rest] : rest;
  }

  run(rest: string[]) {
    return run(this.bin, this.args(rest));
  }

  must(rest: string[]): string {
    return must(this.bin, this.args(rest));
  }

  hasSession(session: string): boolean {
    return this.run(["has-session", "-t", `=${session}`]).ok;
  }

  paneAlive(pane: string | null): boolean {
    if (!pane) return false;
    const r = this.run(["display-message", "-p", "-t", pane, "#{pane_id} #{pane_dead}"]);
    if (!r.ok) return false;
    const [id, dead] = r.stdout.trim().split(" ");
    return id === pane && dead !== "1";
  }

  windowOf(pane: string): string {
    return this.must(["display-message", "-p", "-t", pane, "#{window_id}"]).trim();
  }

  /** Split a new pane next to `target`, running `command` in `cwd`. Returns the pane id (e.g. %7). */
  split(target: string, cwd: string, command: string): string {
    const id = this.must(["split-window", "-h", "-d", "-t", target, "-c", cwd, "-P", "-F", "#{pane_id}", command]).trim();
    const win = this.windowOf(target);
    // Lead takes the left half of the window; workers stack vertically on the right.
    this.run(["set-window-option", "-t", win, "main-pane-width", "50%"]);
    this.run(["select-layout", "-t", win, "main-vertical"]);
    return id;
  }

  /** Name shown in the pane border (see `pane-border-format` set by `agent-bus up`). */
  label(pane: string, name: string): void {
    this.run(["set-option", "-p", "-t", pane, "@agent", name]);
  }

  /**
   * Type one line into a pane, then press Enter. The pause before Enter keeps the agent TUIs
   * (Codex/Claude) from treating the burst as a paste and swallowing Enter as a newline.
   */
  async type(pane: string, text: string): Promise<void> {
    const line = text.replace(/\s*\n\s*/g, " ").trim();
    this.must(["send-keys", "-t", pane, "-l", line]);
    await sleep(Number(process.env.AGENT_BUS_ENTER_DELAY_MS ?? 700));
    this.must(["send-keys", "-t", pane, "Enter"]);
  }

  capture(pane: string, lines = 80): string {
    return this.must(["capture-pane", "-p", "-J", "-t", pane, "-S", `-${lines}`]);
  }
}
