/**
 * When something is worth a mail. Everything here depends only on what it is
 * given, and what was mailed is remembered only once the mail is out. So a mail
 * that couldn't be sent is tried again a minute later, with the state by then.
 */

import type { Check, Report } from "./report.ts";

const SECOND = 1000;
const MINUTE = 60 * SECOND;
const HOUR = 60 * MINUTE;

/** Without a report for this long, a machine is silent. */
export const SILENT = 5 * MINUTE;
/** So many reports in a row have to say that something is wrong. */
const REPORTS = 2;
/** Services are still starting for this long after a machine did. */
const STARTING = 5 * MINUTE;
/** Fine for this long is over. */
const FINE = 5 * MINUTE;
/** What comes back within this time comes and goes, which is no news. */
const RETURNS = HOUR;
/** Reports with more time between them aren't in a row. */
const GAP = 3 * MINUTE;
/** Without a look for this long, the hub itself was down. */
const DOWN = 3 * MINUTE;
/** A machine's clock may be off by this much. */
export const CLOCK = 5 * MINUTE;
/** Reports come once a minute. */
const TOO_SOON = 10 * SECOND;
const MAILS_A_DAY = 10;
const REMIND_AT = 9;
/** A machine that is taken over could make up new checks all the time. */
const MOST_PROBLEMS = 200;

type Level = "warn" | "fail";
const rank = { warn: 1, fail: 2 };

/** The name of the problem that a machine doesn't report. No check has it. */
const SILENCE = "";

export interface Problem {
  level: Level;
  text: string;
  since: number;
  /** Fine since then, but not for long enough yet. */
  fine?: number;
  ended?: number;
  /** It isn't fixed, the machine only stopped checking it. */
  unchecked?: boolean;
  /** There should have been a mail, and it may not have gone out. */
  due?: boolean;
  /** The worst that a mail said. */
  told?: Level;
  /** The last mail about it. */
  toldAt?: number;
  /** A mail said that it is over, though it may be back. */
  toldOver?: boolean;
  /** When it ended before it came back. */
  before?: number;
}

export interface Machine {
  /** The time in the newest report, by the machine's clock. */
  at: number;
  /** When it came, by ours. */
  seen: number;
  version: string;
  checks: Check[];
  /** Reports in a row, for each check. */
  streaks: Record<string, { bad: number; failing: number }>;
  problems: Record<string, Problem>;
  /** A report came that couldn't be used. */
  unusable?: { at: number; why: string };
  /** Whether the mail about its first report is out. */
  greeted?: boolean;
  mails?: { day: string; count: number };
}

export interface Hub {
  machines: Record<string, Machine>;
  looked?: number;
  /** Silence counts from here at the earliest. */
  from?: number;
  /** The day of the last reminder. */
  reminded?: string;
}

/** Takes in a report, or says why not. */
export function receive(hub: Hub, name: string, report: Report, now: number): string | undefined {
  const known = hub.machines[name];
  if (Math.abs(report.at - now) > CLOCK) {
    const minutes = Math.round(Math.abs(report.at - now) / MINUTE);
    const way = report.at < now ? "behind" : "ahead";
    const why = `its clock is ${minutes} minutes ${way}`;
    unusable(hub, name, why, now);
    return why;
  }
  if (known && report.at <= known.at) return "a newer report is here already";
  if (known && now - known.seen < TOO_SOON) return "the last report was only seconds ago";

  const machine: Machine = {
    ...(known ?? { streaks: {}, problems: {} }),
    at: report.at,
    seen: now,
    version: report.version,
    checks: report.checks,
  };
  delete machine.unusable;
  hub.machines[name] = machine;

  const { problems } = machine;
  // Nobody knows whether it was fine meanwhile.
  if (known && now - known.seen > GAP) {
    for (const problem of Object.values(problems)) {
      if (problem.ended === undefined) delete problem.fine;
    }
  }
  const silence = problems[SILENCE];
  if (silence && silence.ended === undefined) isFine(silence, now);
  const streaks: Machine["streaks"] = {};
  for (const check of report.checks) {
    // An empty name is the one of silence.
    if (check.name === SILENCE) continue;
    const before = machine.streaks[check.name] ?? { bad: 0, failing: 0 };
    const starting = report.up * SECOND < STARTING && !check.certain;
    const count = (state: boolean, reports: number) =>
      !state || starting ? 0 : check.certain ? REPORTS : Math.min(reports + 1, REPORTS);
    const streak = {
      bad: count(check.state !== "ok", before.bad),
      failing: count(check.state === "fail", before.failing),
    };
    streaks[check.name] = streak;
    const problem = problems[check.name];
    if (streak.bad >= REPORTS) {
      const level = streak.failing >= REPORTS ? "fail" : "warn";
      problems[check.name] = isWrong(problem, level, check.text, now);
    } else if (problem && problem.ended === undefined) {
      if (check.state === "ok") isFine(problem, now);
      else delete problem.fine;
    }
  }
  machine.streaks = streaks;
  for (const [check, problem] of Object.entries(problems)) {
    if (check !== SILENCE && !streaks[check] && problem.ended === undefined) {
      problem.ended = now;
      problem.unchecked = true;
    }
  }
  // The oldest come first.
  const names = Object.keys(problems).filter((check) => check !== SILENCE);
  for (const check of names.slice(0, -MOST_PROBLEMS)) delete problems[check];
  return undefined;
}

/** A signed report came that can't be used. That explains the silence. */
export function unusable(hub: Hub, name: string, why: string, now: number): void {
  const machine = hub.machines[name];
  if (machine) machine.unusable = { at: now, why };
}

function isWrong(problem: Problem | undefined, level: Level, text: string, now: number): Problem {
  if (!problem) return { level, text, since: now };
  if (problem.ended !== undefined) {
    if (now - problem.ended >= RETURNS && !untold(problem)) return { level, text, since: now };
    problem.before = problem.ended;
    problem.since = now;
    delete problem.ended;
    delete problem.unchecked;
  }
  problem.level = level;
  problem.text = text;
  delete problem.fine;
  return problem;
}

function isFine(problem: Problem, now: number): void {
  problem.fine ??= now;
  if (now - problem.fine >= FINE) problem.ended = problem.fine;
}

/** Whether the last mail about it, or one that is missing, leaves it open. */
function untold(problem: Problem): boolean {
  return problem.told ? !problem.toldOver : problem.due === true;
}

export interface News {
  fresh: Item[];
  over: Item[];
  /** What was mailed before and is still open. */
  reminder: Item[];
  /** Machines that report for the first time. */
  first: { machine: string; checks: Check[] }[];
  /** Machines that no more mails are sent about today. */
  enough: string[];
}

export interface Item {
  machine: string;
  /** Empty if the machine is silent. */
  check: string;
  problem: Problem;
}

/**
 * Looks at everything, once a minute. Returns what to mail and what to do when
 * it is out, if there is anything.
 */
export function look(
  hub: Hub,
  names: string[],
  now: number,
  timeZone: string,
): { news: News; sent: () => void } | undefined {
  for (const name of Object.keys(hub.machines)) {
    if (!names.includes(name)) delete hub.machines[name];
  }
  if (hub.looked === undefined || now - hub.looked > DOWN) hub.from = now;
  hub.looked = now;

  const { day, hour, monday } = local(now, timeZone);
  const reminding = hour >= REMIND_AT && hub.reminded !== day;
  const news: News = { fresh: [], over: [], reminder: [], first: [], enough: [] };
  const about = new Set<Machine>();

  for (const [name, machine] of Object.entries(hub.machines)) {
    if (now - Math.max(machine.seen, hub.from ?? 0) >= SILENT) {
      const recent = machine.unusable && now - machine.unusable.at < SILENT;
      const why = recent ? `it reports, but ${machine.unusable?.why}` : "it doesn't report";
      machine.problems[SILENCE] = isWrong(machine.problems[SILENCE], "fail", why, now);
      machine.problems[SILENCE].since = Math.min(machine.problems[SILENCE].since, machine.seen);
    }
    forget(machine, now);

    if (machine.mails?.day !== day) machine.mails = { day, count: 0 };
    const enough = machine.mails.count >= MAILS_A_DAY;
    const before = news.fresh.length + news.over.length;
    if (!machine.greeted) news.first.push({ machine: name, checks: machine.checks });
    for (const [check, problem] of Object.entries(machine.problems)) {
      const item = { machine: name, check, problem };
      if (problem.ended !== undefined) {
        if (untold(problem) && !enough) news.over.push(item);
      } else if (isNews(problem, now)) {
        problem.due = true;
        if (!enough) news.fresh.push(item);
      } else if (
        reminding &&
        (problem.level === "fail" || monday) &&
        now - (problem.toldAt ?? 0) > 6 * HOUR
      ) {
        news.reminder.push(item);
      }
    }
    if (news.fresh.length + news.over.length > before) {
      about.add(machine);
      if (machine.mails.count + 1 === MAILS_A_DAY) news.enough.push(name);
    }
  }

  const sent = () => {
    if (reminding) hub.reminded = day;
    for (const { machine } of news.first) {
      const known = hub.machines[machine];
      if (known) known.greeted = true;
    }
    for (const { problem } of [...news.fresh, ...news.reminder]) {
      problem.told = worse(problem.level, problem.told);
      problem.toldAt = now;
      delete problem.toldOver;
      delete problem.due;
    }
    for (const { problem } of news.over) {
      problem.told ??= problem.level;
      problem.toldAt = now;
      problem.toldOver = true;
      delete problem.due;
    }
    for (const machine of about) {
      if (machine.mails) machine.mails.count += 1;
    }
  };
  if (news.fresh.length + news.over.length + news.reminder.length + news.first.length === 0) {
    sent();
    return undefined;
  }
  return { news, sent };
}

/** Whether an open problem needs a mail of its own. */
function isNews(problem: Problem, now: number): boolean {
  if (!problem.told) return true;
  if (rank[problem.level] > rank[problem.told]) return true;
  return problem.toldOver === true && now - (problem.before ?? 0) >= RETURNS;
}

function worse(a: Level, b: Level | undefined): Level {
  return b && rank[b] > rank[a] ? b : a;
}

/** Problems that are over, and too long ago to come back. */
function forget(machine: Machine, now: number): void {
  for (const [check, problem] of Object.entries(machine.problems)) {
    if (problem.ended !== undefined && now - problem.ended >= RETURNS && !untold(problem)) {
      delete machine.problems[check];
    }
  }
}

export function local(now: number, timeZone: string): { day: string; hour: number; monday: boolean } {
  const format = new Intl.DateTimeFormat("en-US", {
    timeZone,
    hourCycle: "h23",
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    weekday: "short",
  });
  const parts = Object.fromEntries(format.formatToParts(now).map((part) => [part.type, part.value]));
  return {
    day: `${parts.year}-${parts.month}-${parts.day}`,
    hour: Number(parts.hour),
    monday: parts.weekday === "Mon",
  };
}
