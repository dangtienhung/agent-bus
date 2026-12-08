import { spawnSync } from "node:child_process";

export interface RunResult {
  ok: boolean;
  code: number;
  stdout: string;
  stderr: string;
}

export interface RunOptions {
  cwd?: string;
  input?: string;
  /** Extra environment variables, merged over process.env. */
  env?: Record<string, string>;
}

/** Run a command (no shell) and return its result. Never throws. */
export function run(cmd: string, args: string[], opts: RunOptions = {}): RunResult {
  const r = spawnSync(cmd, args, {
    cwd: opts.cwd,
    input: opts.input,
    env: opts.env ? { ...process.env, ...opts.env } : undefined,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  return {
    ok: r.status === 0,
    code: r.status ?? -1,
    stdout: (r.stdout ?? "").toString(),
    stderr: (r.stderr ?? (r.error ? String(r.error) : "")).toString(),
  };
}

/** Like `run`, but throws (with stderr) when the command fails. Returns stdout. */
export function must(cmd: string, args: string[], opts: RunOptions = {}): string {
  const r = run(cmd, args, opts);
  if (!r.ok) {
    throw new Error(`${cmd} ${args.join(" ")} failed (${r.code}): ${r.stderr.trim() || r.stdout.trim()}`);
  }
  return r.stdout;
}

/** Single-quote a string for bash. */
export function shq(s: string): string {
  return `'${s.replace(/'/g, `'\\''`)}'`;
}

/** A TOML basic string. A JSON string literal is valid TOML for every character we pass. */
export function tomlStr(s: string): string {
  return JSON.stringify(s);
}

/** Whether `bin` resolves to an executable in PATH. */
export function which(bin: string): boolean {
  return run("bash", ["-c", `command -v ${shq(bin)}`]).ok;
}

/** Absolute path of `bin` in PATH, or `bin` unchanged when it cannot be resolved. */
export function resolveBin(bin: string): string {
  const r = run("bash", ["-c", `command -v ${shq(bin)}`]);
  return r.ok ? r.stdout.trim() : bin;
}

/** Wait `ms` milliseconds, or less if `signal` aborts first. Never rejects. */
export const sleep = (ms: number, signal?: AbortSignal) =>
  new Promise<void>((resolve) => {
    if (signal?.aborted) return resolve();
    const done = () => {
      clearTimeout(timer);
      signal?.removeEventListener("abort", done);
      resolve();
    };
    const timer = setTimeout(done, ms);
    signal?.addEventListener("abort", done, { once: true });
  });
