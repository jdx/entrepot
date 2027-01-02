/** Reading what a machine sent, and checking that it is from that machine. */

/** `report.rs` shortens the texts until a report fits. */
export const MAX_BODY_BYTES = 64 * 1024;
/** `config.rs` has these two as well. */
const MOST_CHECKS = 100;
const LONGEST_NAME = 200;
/** A day, in minutes. */
const LONGEST_WAIT = 24 * 60;
/** `checks.rs` has it as well. */
export const MOST_DISKS = 10;
export const FORMAT = 1;

/** Comes before the report in what is signed. The same is in `report.rs`. */
const PURPOSE = "entrepot health report\n";

export type State = "ok" | "warn" | "fail";

export interface Check {
  name: string;
  state: State;
  text: string;
  /** It has happened, so one report is enough. */
  certain: boolean;
  /** Minutes that it has to go on before it is a problem. entrepot 0.5.0 doesn't
   * send it. */
  wait?: number;
}

export interface Report {
  /** The machine's own time, in milliseconds. */
  at: number;
  /** Seconds since it started. */
  up: number;
  version: string;
  checks: Check[];
  /** entrepot 0.2.0 doesn't send them. */
  figures?: Figures;
}

/** Numbers for the page. Nothing is decided by them. Sizes are in bytes. */
export interface Figures {
  system: string;
  threads: number;
  /** In percent. */
  cpu?: number;
  /** 1-minute and 5-minute load averages, when reported by the OS. */
  load?: [number, number];
  memory?: { available: number; total: number };
  disks: Disk[];
  /** Running and queued entrepot worker jobs, when `[worker]` is configured. */
  jobs?: Jobs;
}

export interface Jobs {
  running: number;
  queued: number;
  slots?: number;
  oldest_wait_s?: number;
}

export interface Disk {
  path: string;
  free: number;
  total: number;
  percent: number;
}

/** What the settings say about a machine. */
export interface Machine {
  key: string;
  /** Machines at the same place lose their network or power together. */
  place?: string;
}

export class Refused extends Error {
  readonly status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

/** Returns the body if the machine's key signed it. */
export async function authentic(
  request: Request,
  machines: Record<string, Machine>,
): Promise<{ machine: string; body: string }> {
  const machine = request.headers.get("Entrepot-Machine") ?? "";
  const key = Object.hasOwn(machines, machine) ? machines[machine]?.key : undefined;
  // The same answer for both, so that nobody can try names.
  const refused = new Refused(401, "not signed by a known machine");
  const signature = decode(request.headers.get("Entrepot-Signature") ?? "");
  if (!key || !signature) throw refused;
  const body = await readLimited(request);
  const type = { name: "ECDSA", namedCurve: "P-256" };
  const point = decode(key);
  if (!point) throw new Error(`the key of ${machine} in the settings is broken`);
  const imported = await crypto.subtle.importKey("raw", point, type, false, ["verify"]);
  const good = await crypto.subtle.verify(
    { name: "ECDSA", hash: "SHA-256" },
    imported,
    signature,
    new TextEncoder().encode(PURPOSE + body),
  );
  if (!good) throw refused;
  return { machine, body };
}

async function readLimited(request: Request): Promise<string> {
  const decoder = new TextDecoder();
  let size = 0;
  let result = "";
  for await (const chunk of request.body ?? []) {
    size += chunk.byteLength;
    if (size > MAX_BODY_BYTES) throw new Refused(413, "the report is too large");
    result += decoder.decode(chunk, { stream: true });
  }
  return result + decoder.decode();
}

function decode(text: string): Uint8Array<ArrayBuffer> | undefined {
  try {
    return Uint8Array.from(atob(text), (char) => char.charCodeAt(0));
  } catch {
    return undefined;
  }
}

/** Returns the format's number instead if it is another one. */
export function parse(body: string, machine: string): Report | number {
  const bad = new Refused(400, "this isn't a report");
  let value: Record<string, unknown>;
  try {
    value = JSON.parse(body);
  } catch {
    throw bad;
  }
  if (typeof value !== "object" || value === null || typeof value.format !== "number") throw bad;
  if (value.format !== FORMAT) return value.format;
  const { at, up, version, checks } = value;
  if (value.machine !== machine || !Number.isSafeInteger(at) || !Number.isSafeInteger(up)) {
    throw bad;
  }
  if (typeof version !== "string" || !Array.isArray(checks) || checks.length > MOST_CHECKS) throw bad;
  const names = new Set<string>();
  for (const check of checks as Partial<Check>[]) {
    if (
      typeof check !== "object" ||
      check === null ||
      typeof check.name !== "string" ||
      check.name.length > LONGEST_NAME ||
      typeof check.text !== "string" ||
      typeof check.certain !== "boolean" ||
      !(check.wait === undefined || isWait(check.wait)) ||
      !["ok", "warn", "fail"].includes(check.state ?? "") ||
      names.has(check.name)
    ) {
      throw bad;
    }
    names.add(check.name);
  }
  const figures = value.figures === undefined ? undefined : parseFigures(value.figures);
  if (figures === null) throw bad;
  return {
    ...(figures && { figures }),
    at: at as number,
    up: up as number,
    version: plain(version, 40),
    checks: (checks as Check[]).map(({ name, state, text, certain, wait }) => ({
      // As it is, or two could become the same. Mails clean it.
      name,
      state,
      text: plain(text, 400),
      certain,
      ...(wait !== undefined && { wait }),
    })),
  };
}

function isWait(n: unknown): boolean {
  return typeof n === "number" && Number.isSafeInteger(n) && n >= 0 && n <= LONGEST_WAIT;
}

/** Returns null if something is wrong with them. */
function parseFigures(value: unknown): Figures | null {
  const amount = (n: unknown): n is number => typeof n === "number" && n >= 0 && n < 2 ** 63;
  const count = (n: unknown): n is number => typeof n === "number" && Number.isSafeInteger(n) && n >= 0;
  const percent = (n: unknown): n is number => typeof n === "number" && Number.isFinite(n) && n >= 0 && n <= 100;
  const loadNumber = (n: unknown): n is number => typeof n === "number" && Number.isFinite(n) && n >= 0 && n < 1_000_000;
  if (typeof value !== "object" || value === null) return null;
  const { system, threads, cpu, load, memory, disks, jobs } = value as Partial<Record<keyof Figures, unknown>>;
  if (typeof system !== "string" || !amount(threads) || !Array.isArray(disks)) return null;
  if (disks.length > MOST_DISKS || !(cpu === undefined || cpu === null || percent(cpu))) return null;
  const figures: Figures = { system: plain(system, 20), threads, disks: [] };
  if (cpu !== undefined && cpu !== null) figures.cpu = cpu;
  if (load !== undefined && load !== null) {
    if (!Array.isArray(load) || load.length !== 2 || !loadNumber(load[0]) || !loadNumber(load[1])) {
      return null;
    }
    figures.load = [load[0], load[1]];
  }
  if (memory !== undefined && memory !== null) {
    const { available, total } = (memory ?? {}) as Partial<NonNullable<Figures["memory"]>>;
    if (!amount(available) || !amount(total)) return null;
    figures.memory = { available, total };
  }
  for (const disk of disks as (Partial<Disk> | null)[]) {
    const { path, free, total, percent: full } = disk ?? {};
    if (typeof path !== "string" || path.length > LONGEST_NAME) return null;
    if (!amount(free) || !amount(total) || !percent(full)) return null;
    figures.disks.push({ path, free, total, percent: full });
  }
  if (jobs !== undefined && jobs !== null) {
    if (typeof jobs !== "object") return null;
    const { running, queued, slots, oldest_wait_s } = jobs as Partial<Record<keyof Jobs, unknown>>;
    if (!count(running) || !count(queued)) return null;
    if (slots !== undefined && slots !== null && (!count(slots) || slots === 0)) return null;
    if (oldest_wait_s !== undefined && (!count(oldest_wait_s) || !queued)) return null;
    figures.jobs = {
      ...(oldest_wait_s !== undefined ? { oldest_wait_s } : {}),
      running,
      queued,
      ...(slots !== undefined && slots !== null ? { slots } : {}),
    };
  }
  return figures;
}

/** One line for a mail. Someone who took over a machine could write anything. */
export function plain(text: string, max: number): string {
  const line = text
    .replace(/[\p{C}\p{Zl}\p{Zp}\s]+/gu, " ")
    .replaceAll("://", ": //")
    .trim();
  const chars = [...line];
  return chars.length <= max ? line : `${chars.slice(0, max - 1).join("")}…`;
}
