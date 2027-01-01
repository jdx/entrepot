import { jobUsage, usage, type History } from "./cpu.ts";
import { MISSED, SILENT, type Hub } from "./rules.ts";

// Hourly means, oldest first. A null is a gap, never an idle hour.
function hours(history: History | undefined, now: number) {
  const { first, bars } = usage(history, now, 60);
  return {
    first,
    values: bars.map(bar => bar.mean ?? null),
    counts: bars.map(bar => bar.n),
  };
}

// Hourly job means and peaks, oldest first.
function jobHours(history: History | undefined, now: number) {
  const { first, bars } = jobUsage(history, now, 60);
  return {
    first,
    values: bars.map(bar => bar.mean ?? null),
    max: bars.map(bar => bar.max ?? null),
    counts: bars.map(bar => bar.n),
  };
}

export function fleet(state: Hub, names: Map<string, string>, now: number, unsent: boolean) {
  const machines = Array.from(names, ([name, place]) => {
    const m = state.machines.get(name);
    if (!m) return { name, place, state: "never" };
    const age = now - m.seen;
    const checks = m.checks.filter(c => c.state !== "ok");
    const rejected = m.unusable && m.unusable.at > m.seen ? m.unusable : undefined;
    const status = age >= SILENT ? "silent" : age >= MISSED ? "late" :
      rejected ? "unusable" :
      checks.some(c => c.state === "fail") ? "fail" : checks.length ? "warn" : "ok";
    return {
      name, place, state: status, seen: m.seen, up: m.up, restarted: m.restarted,
      version: m.version, checks, rejected,
      figures: m.figures,
      cpu: hours(m.cpuHistory, now),
      memory: hours(m.memoryHistory, now),
      jobs: m.jobsHistory ? jobHours(m.jobsHistory, now) : undefined,
      disks: Array.from(m.disks ?? [], ([path, samples]) => ({
        path, samples: samples.filter(sample => sample.at >= now - 7 * 86400000),
      })),
    };
  });
  return { format: 1, now, looked: state.looked, unsent, machines };
}
