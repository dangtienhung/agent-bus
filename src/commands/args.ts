/** Minimal argv helpers: the CLI has only a handful of flags, no parser dependency needed. */

export function flag(args: string[], name: string): boolean {
  return args.includes(name);
}

export function opt(args: string[], name: string, def?: string): string | undefined {
  const i = args.indexOf(name);
  return i >= 0 && args[i + 1] ? args[i + 1] : def;
}

export function intOpt(args: string[], name: string, def: number): number {
  const raw = opt(args, name);
  if (raw === undefined) return def;
  const n = Number(raw);
  if (!Number.isInteger(n) || n < 1) throw new Error(`${name} must be a positive integer (got '${raw}').`);
  return n;
}
