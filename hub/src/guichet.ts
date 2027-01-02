/**
 * Build and push bounded fleet health snapshots to Guichet's pluggable
 * `POST /integrations/v1/fleet` integration.
 */

import { type History, jobUsage, usage } from "./cpu.ts";
import { label, nobody } from "./mail.ts";
import { type Check } from "./report.ts";
import { groups, type Hub, type Level, type Machine, MISSED, type Past, SILENCE, SILENT } from "./rules.ts";

const MINUTE = 60_000;
const DAY = 24 * 60 * MINUTE;
const PUSH_TIMEOUT_MS = 8_000;
const PROVIDER_NAME = /^[a-z][a-z0-9-]{0,47}$/;

export interface GuichetConfig {
  url: string;
  provider: string;
  token: string;
  hubUrl?: string;
}

function httpsOrigin(value: unknown): string | undefined {
  if (typeof value !== "string" || !value.startsWith("https://")) return undefined;
  try {
    const parsed = new URL(value);
    if (parsed.protocol !== "https:" || parsed.username || parsed.password) return undefined;
    if (parsed.origin !== value && `${parsed.origin}/` !== value) return undefined;
    return parsed.origin;
  } catch {
    return undefined;
  }
}

export function parseGuichetConfig(raw: string | undefined): GuichetConfig | undefined {
  if (!raw?.trim()) return undefined;
  let data: Record<string, unknown>;
  try {
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return undefined;
    data = parsed as Record<string, unknown>;
  } catch {
    return undefined;
  }
  const url = httpsOrigin(data.url);
  const token = typeof data.token === "string" && data.token.trim() ? data.token.trim() : undefined;
  const provider = data.provider === undefined ? "entrepot" : data.provider;
  const hubUrl = data.hub_url === undefined ? undefined : httpsOrigin(data.hub_url);
  if (!url || !token || typeof provider !== "string" || !PROVIDER_NAME.test(provider)) return undefined;
  if (data.hub_url !== undefined && !hubUrl) return undefined;
  return { url, provider, token, ...(hubUrl ? { hubUrl } : {}) };
}

function series15(history: History | undefined, now: number) {
  const { bars, mean, peak, coverage, first } = usage(history, now, 15);
  return {
    bucket_m: 15,
    first,
    ...(mean !== undefined ? { mean } : {}),
    ...(peak !== undefined ? { peak } : {}),
    coverage,
    bars: bars.map((b) => (b.mean === undefined ? null : [b.mean, b.n])),
  };
}

function jobSeries15(history: History | undefined, now: number) {
  const { bars, mean, peak, coverage, first } = jobUsage(history, now, 15);
  return {
    bucket_m: 15,
    first,
    ...(mean !== undefined ? { mean } : {}),
    ...(peak !== undefined ? { peak } : {}),
    coverage,
    bars: bars.map((b) => (b.mean === undefined ? null : [b.mean, b.max ?? b.mean, b.n])),
  };
}

const level = (state: Check["state"] | Level) => (state === "fail" ? "failing" : "needs a look");

function count(value: number, unit: string) {
  return `${value} ${unit}${value === 1 ? "" : "s"}`;
}

function longSpan(span: number) {
  const hour = 60 * MINUTE;
  if (span < 2 * hour) return count(Math.max(Math.round(span / MINUTE), 1), "minute");
  if (span < 2 * DAY) return count(Math.round(span / hour), "hour");
  return count(Math.round(span / DAY), "day");
}

interface SnapshotNeed {
  title: string;
  machine: string;
  text: string;
  since?: number;
  mailed?: number;
  note?: string;
}

function collectNeeds(state: Hub, machines: Map<string, string>, now: number): SnapshotNeed[] {
  const silent = [...machines.keys()].filter((name) => {
    const machine = state.machines.get(name);
    return machine && now - machine.seen >= SILENT;
  });
  const found: SnapshotNeed[] = [];
  const told = new Set<string>();
  const reported = [...machines.keys()].filter((name) => state.machines.has(name));
  for (const { place, machines: group } of groups(reported, machines)) {
    if (!group.every((name) => silent.includes(name)) || group.every((name) => told.has(name))) continue;
    const seen = group.map((name) => state.machines.get(name)?.seen ?? 0);
    const together = Math.max(...seen) - Math.min(...seen) < MISSED;
    const cause = place ? "it is probably the network or the power there" : "maybe Cloudflare has a problem";
    for (const name of group) told.add(name);
    found.push({
      title: nobody(place),
      machine: "",
      text: `${group.join(", ")}. ${together ? `They stopped together, so ${cause}.` : "They stopped at different times."}`,
      since: Math.max(...seen),
    });
  }

  for (const name of machines.keys()) {
    const machine = state.machines.get(name);
    if (!machine) {
      found.push({ title: `${name} has never reported`, machine: name, text: "Nothing is known about it." });
      continue;
    }
    const age = now - machine.seen;
    if (age >= MISSED && !told.has(name)) {
      const why = machine.unusable && machine.unusable.at > machine.seen ? ` It reports, but ${machine.unusable.why}.` : "";
      const mailed = machine.problems.get(SILENCE);
      const mailedAt = mailed && mailed.ended === undefined && mailed.told ? mailed.toldAt : undefined;
      found.push({
        title: age >= SILENT ? `${name} is silent` : `${name} is late`,
        machine: name,
        text: `Its last report is ${longSpan(age)} old.${why}`,
        ...(mailedAt ? { mailed: mailedAt } : {}),
      });
    }
    const oldNote = age >= MISSED ? "In its last report" : undefined;
    const checks = new Map(machine.checks.map((check) => [check.name, check]));
    for (const check of machine.checks) {
      const problem = machine.problems.get(check.name);
      const open = problem && problem.ended === undefined ? problem : undefined;
      if (check.state === "ok" && !open) continue;
      const over = check.state === "ok";
      found.push({
        title: `${name}, ${label(check.name) || "(no name)"}: ${over ? "fine again" : level(check.state)}`,
        machine: name,
        text: over ? `Before: ${open?.text}. It is over once it stays fine for 5 minutes.` : `${check.text}.`,
        ...(open ? { since: open.since, ...(open.told && open.toldAt ? { mailed: open.toldAt } : {}) } : { note: oldNote ? `${oldNote} · New, so there was no mail yet` : "New, so there was no mail yet" }),
        ...(open && oldNote ? { note: oldNote } : {}),
      });
    }
    for (const [check, problem] of machine.problems) {
      if (check === SILENCE || checks.has(check) || problem.ended !== undefined) continue;
      found.push({
        title: `${name}, ${label(check)}: no longer checked`,
        machine: name,
        text: `Before: ${problem.text}.`,
        since: problem.since,
      });
    }
  }
  return found;
}

function machineStatus(machine: Machine | undefined, now: number) {
  if (!machine) return "never" as const;
  const age = now - machine.seen;
  const rejected = machine.unusable && machine.unusable.at > machine.seen ? machine.unusable : undefined;
  if (age >= SILENT) return "silent" as const;
  if (age >= MISSED) return "late" as const;
  if (rejected) return "unusable" as const;
  const bad = machine.checks.filter((c) => c.state !== "ok");
  if (bad.some((c) => c.state === "fail")) return "fail" as const;
  if (bad.length > 0) return "warn" as const;
  return "ok" as const;
}

export function buildGuichetSnapshot(
  state: Hub,
  names: Map<string, string>,
  now: number,
  unsent: boolean,
  timeZone: string,
  hubUrl?: string,
) {
  const machines = Array.from(names, ([name, place]) => {
    const m = state.machines.get(name);
    if (!m) return { name, place, state: "never" as const };
    const rejected = m.unusable && m.unusable.at > m.seen ? m.unusable : undefined;
    return {
      name,
      place,
      state: machineStatus(m, now),
      seen: m.seen,
      ...(m.up !== undefined ? { up: m.up } : {}),
      ...(m.restarted !== undefined ? { restarted: m.restarted } : {}),
      version: m.version,
      ...(rejected ? { rejected } : {}),
      checks: m.checks.map(({ name: checkName, state: checkState, text }) => ({
        name: checkName,
        state: checkState,
        text,
      })),
      ...(m.figures ? { figures: m.figures } : {}),
      cpu: series15(m.cpuHistory, now),
      memory: series15(m.memoryHistory, now),
      ...(m.jobsHistory ? { jobs: jobSeries15(m.jobsHistory, now) } : {}),
      disks: Array.from(m.disks ?? [], ([path, samples]) => ({
        path,
        samples: samples.filter((s) => s.at >= now - 7 * DAY),
      })),
    };
  });

  const allPast = [...names.keys()].flatMap((name) => {
    const { past = [], problems = new Map() } = state.machines.get(name) ?? {};
    const ended = [...problems].flatMap(([check, problem]) =>
      problem.ended === undefined ? [] : [{ ...problem, ended: problem.ended, check }],
    );
    return [...past, ...ended].map((item: Past) => ({
      machine: name,
      check: item.check === SILENCE ? "silence" : item.check,
      text: item.text,
      since: item.since,
      ended: item.ended,
      unchecked: Boolean(item.unchecked),
    }));
  });
  const earlier = allPast.sort((a, b) => b.ended - a.ended).slice(0, 10);

  return {
    format: 1,
    at: now,
    ...(state.looked !== undefined ? { looked: state.looked } : {}),
    unsent,
    time_zone: timeZone,
    ...(hubUrl ? { url: hubUrl } : {}),
    needs: collectNeeds(state, names, now),
    machines,
    earlier,
  };
}

export async function pushGuichetSnapshot(
  config: GuichetConfig,
  snapshot: ReturnType<typeof buildGuichetSnapshot>,
  fetchFn: typeof fetch = fetch,
): Promise<boolean> {
  const body = JSON.stringify(snapshot);
  const length = new TextEncoder().encode(body).byteLength;
  const response = await fetchFn(`${config.url}/integrations/v1/fleet`, {
    method: "POST",
    redirect: "manual",
    signal: AbortSignal.timeout(PUSH_TIMEOUT_MS),
    headers: {
      "content-type": "application/json",
      "content-length": String(length),
      "x-guichet-provider": config.provider,
      authorization: `Bearer ${config.token}`,
    },
    body,
  });
  await response.body?.cancel();
  if (!response.ok) {
    console.warn("guichet fleet push rejected", response.status);
    return false;
  }
  return true;
}
