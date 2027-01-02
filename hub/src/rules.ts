/**
 * When something is worth a mail. Everything here depends only on what it is
 * given, and what was mailed is remembered only once the mail is out. So a mail
 * that couldn't be sent is tried again a minute later, with the state by then.
 */

import { type History, record } from "./cpu.ts";
import { type Check, type Figures, MOST_DISKS, type Report } from "./report.ts";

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
/** Without a report for this long, one is missing. */
export const MISSED = 2 * MINUTE;
/** The page tells how fast a disk fills up, from four values a day for a week. */
const SAMPLE = 6 * HOUR;
const SAMPLES = 7 * 4;
/** Warnings that are over, for each machine. */
const PAST = 10;
/** A machine's clock may be off by this much. */
export const CLOCK = 5 * MINUTE;
/** Reports come once a minute. */
const TOO_SOON = 10 * SECOND;
const MAILS_A_DAY = 10;
const REMIND_AT = 9;
/** A machine that is taken over could make up new checks all the time. */
const MOST_PROBLEMS = 200;

export type Level = "warn" | "fail";
const rank = { warn: 1, fail: 2 };

/** The name of the problem that a machine doesn't report. No check has it. */
export const SILENCE = "";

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
  /** A mail said that no machine answers, and this is the silence of one of them. */
  everywhere?: boolean;
}

interface Streak extends Waited {
  /** These two are only for what doesn't say how long to wait. */
  bad: number;
  failing: number;
}

interface Waited {
  /** Wrong since then, apart from times too short to count as fine. */
  since?: number;
  /** Fine since then, but not for long enough yet. */
  fine?: number;
  /** How many minutes it had to go on. A check that is fine doesn't say. */
  wait?: number;
}

export interface Machine {
  /** The time in the newest report, by the machine's clock. */
  at: number;
  /** When it came, by ours. */
  seen: number;
  /** Seconds since it started, in the newest report. */
  up?: number;
  /** When it last restarted, if the hub saw its uptime drop. */
  restarted?: number;
  version: string;
  checks: Check[];
  /** Reports in a row, for each check. */
  streaks: Map<string, Streak>;
  problems: Map<string, Problem>;
  /** A report came that couldn't be used. */
  unusable?: { at: number; why: string };
  /** Whether the mail about its first report is out. */
  greeted?: boolean;
  mails?: { day: string; count: number };
  figures?: Figures;
  cpuHistory?: History;
  memoryHistory?: History;
  jobsHistory?: History;
  /** How much of each disk was used, by its path. */
  disks?: Map<string, { at: number; used: number }[]>;
  /** What is over and can't come back any more. The newest is the last. */
  past?: Past[];
}

export interface Past {
  check: string;
  level: Level;
  text: string;
  since: number;
  ended: number;
  unchecked?: boolean;
}

/**
 * Maps, because a machine chooses the names of its checks. In an object, one
 * called `__proto__` would reach what all objects share.
 */
export interface Hub {
  machines: Map<string, Machine>;
  looked?: number;
  /** Silence counts from here at the earliest. */
  from?: number;
  /** The day of the last reminder. */
  reminded?: string;
  /** Something isn't mailed yet: the daily limit was reached, or it waits for other machines. */
  held?: boolean;
}

/** Takes in a report, or says why not. */
export function receive(hub: Hub, name: string, report: Report, now: number): string | undefined {
  const known = hub.machines.get(name);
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
    ...(known ?? { streaks: new Map(), problems: new Map() }),
    at: report.at,
    seen: now,
    up: report.up,
    version: report.version,
    checks: report.checks,
  };
  if (known?.up !== undefined && report.up + 60 < known.up) {
    machine.restarted = Math.max(0, now - report.up * SECOND);
  }
  delete machine.unusable;
  if (report.figures) machine.figures = report.figures;
  else delete machine.figures;
  if (report.figures?.cpu !== undefined) {
    machine.cpuHistory = record(machine.cpuHistory, report.figures.cpu, now);
  }
  const memory = report.figures?.memory;
  if (memory && memory.total > 0) {
    const used = 100 * (1 - Math.min(memory.available, memory.total) / memory.total);
    machine.memoryHistory = record(machine.memoryHistory, used, now);
  }
  const jobs = report.figures?.jobs;
  if (jobs) {
    machine.jobsHistory = record(machine.jobsHistory, jobs.running + jobs.queued, now);
  }
  const disks: NonNullable<Machine["disks"]> = new Map();
  for (const { path, free, total } of report.figures?.disks ?? []) {
    const samples = machine.disks?.get(path) ?? [];
    const last = samples.at(-1);
    const news = !last || now - last.at >= SAMPLE;
    const all = news ? [...samples, { at: now, used: Math.max(total - free, 0) }] : samples;
    disks.set(path, all.slice(-SAMPLES));
  }
  // A disk that can't be read for a while keeps its past, but they can't add up.
  for (const [path, samples] of machine.disks ?? []) {
    const recent = now - (samples.at(-1)?.at ?? 0) < SAMPLES * SAMPLE;
    if (recent && !disks.has(path) && disks.size < MOST_DISKS) disks.set(path, samples);
  }
  machine.disks = disks;
  hub.machines.set(name, machine);
  // Before a new problem takes the place of one that is over.
  forget(machine, now);

  const { problems } = machine;
  // Nobody knows how it was meanwhile.
  if (known && now - known.seen > GAP) {
    machine.streaks = new Map();
    for (const problem of problems.values()) {
      if (problem.ended === undefined) delete problem.fine;
    }
  }
  const silence = problems.get(SILENCE);
  if (silence && silence.ended === undefined) isFine(silence, now);
  const streaks: Machine["streaks"] = new Map();
  for (const check of report.checks) {
    // An empty name is the one of silence.
    if (check.name === SILENCE) continue;
    const before = machine.streaks.get(check.name) ?? { bad: 0, failing: 0 };
    const starting = report.up * SECOND < STARTING && !check.certain;
    const count = (state: boolean, reports: number) =>
      !state || starting ? 0 : check.certain ? REPORTS : Math.min(reports + 1, REPORTS);
    const waits = check.wait !== undefined && !check.certain;
    const streak: Streak = {
      bad: count(check.state !== "ok" && !waits, before.bad),
      failing: count(check.state === "fail" && !waits, before.failing),
      ...(!starting && lasting(before, check, now)),
    };
    streaks.set(check.name, streak);
    const problem = problems.get(check.name);
    const since = waits ? (streak.since ?? now) : now;
    const waited = now - since >= (check.wait ?? 0) * MINUTE;
    const wrong = waits
      ? check.state !== "ok" && !starting && (waited || isOpen(problem))
      : streak.bad >= REPORTS;
    if (wrong) {
      const failing = waits ? check.state === "fail" : streak.failing >= REPORTS;
      // What is open for another reason doesn't get worse before the wait is over.
      const early = failing && waits && !waited && problem?.level === "warn";
      const level = failing && !early ? "fail" : "warn";
      const text = early ? problem.text : check.text;
      problems.set(check.name, isWrong(problem, level, text, now, since));
    } else if (problem && problem.ended === undefined) {
      if (check.state === "ok") isFine(problem, now);
      else delete problem.fine;
      // The next time has its own beginning.
      if (problem.ended !== undefined) streaks.set(check.name, { bad: 0, failing: 0 });
    }
  }
  machine.streaks = streaks;
  for (const [check, problem] of problems) {
    if (check !== SILENCE && !streaks.has(check) && problem.ended === undefined) {
      problem.ended = now;
      problem.unchecked = true;
    }
  }
  // The oldest come first.
  const names = [...problems.keys()].filter((check) => check !== SILENCE);
  for (const check of names.slice(0, -MOST_PROBLEMS)) problems.delete(check);
  return undefined;
}

/** A signed report came that can't be used. That explains the silence. */
export function unusable(hub: Hub, name: string, why: string, now: number): void {
  const machine = hub.machines.get(name);
  if (machine) machine.unusable = { at: now, why };
}

/**
 * How long a check has been wrong that says how long to wait. A job that fails each
 * time can look fine while it runs, so a short time doesn't start the count again:
 * up to a third of the wait, or what is enough for any problem to be over.
 */
function lasting(before: Streak, check: Check, now: number): Waited {
  const { since, wait = 0 } = before;
  if (check.state !== "ok" && check.wait !== undefined) return { since: since ?? now, wait: check.wait };
  if (since === undefined) return {};
  // Nobody knows how it is, so that is neither fine nor the beginning.
  if (check.state !== "ok") return { since, wait };
  const fine = before.fine ?? now;
  return now - fine >= Math.max(FINE, (wait * MINUTE) / 3) ? {} : { since, wait, fine };
}

function isWrong(
  problem: Problem | undefined,
  level: Level,
  text: string,
  now: number,
  /** When it began, if that is known to be earlier. */
  since = now,
): Problem {
  if (!problem) return { level, text, since };
  if (problem.ended !== undefined) {
    if (now - problem.ended >= RETURNS && !untold(problem)) return { level, text, since };
    problem.since = since;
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
  return problem.due === true || (problem.told !== undefined && !problem.toldOver);
}

/** Several machines that went silent together. */
export interface Outage {
  /** Empty if it is every machine there is. */
  place: string;
  machines: string[];
  /** The newest report of any of them. */
  since: number;
}

export interface News {
  outages: Outage[];
  fresh: Item[];
  over: Item[];
  /** What was mailed before and is still open. */
  reminder: Item[];
  /** Machines that report for the first time. */
  first: { machine: string; checks: Check[] }[];
  /** Machines that no more mails are sent about today. */
  enough: string[];
  /** Machines that are silent while others at their place report again. */
  still: string[];
}

export interface Item {
  machine: string;
  /** Empty if the machine is silent. */
  check: string;
  problem: Problem;
}

/**
 * Machines that can go silent for one reason: those at a place, and all of them.
 * The largest group comes first. One machine alone is no group.
 */
export function groups(
  names: Iterable<string>,
  places: Map<string, string>,
): { place: string; machines: string[] }[] {
  const all = [...names];
  const byPlace = new Map<string, string[]>();
  for (const name of all) {
    const place = places.get(name);
    if (place) byPlace.set(place, [...(byPlace.get(place) ?? []), name]);
  }
  const found = [...byPlace].map(([place, machines]) => ({ place, machines }));
  if (!found.some(({ machines }) => machines.length === all.length)) {
    found.unshift({ place: "", machines: all });
  }
  return found.filter(({ machines }) => machines.length > 1);
}

/**
 * Looks at everything, once a minute. Returns what to mail, if there is
 * anything, and what to do when it is out. That gets the hub as it is by then,
 * since reports may have come meanwhile.
 */
export function look(
  hub: Hub,
  /** The names of all machines, each with its place or nothing. */
  places: Map<string, string>,
  now: number,
  timeZone: string,
): { news: News; sent: (hub: Hub) => void } | undefined {
  for (const name of [...hub.machines.keys()]) {
    if (!places.has(name)) hub.machines.delete(name);
  }
  if (hub.looked === undefined || now - hub.looked > DOWN) hub.from = now;
  hub.looked = now;

  const { day, hour, monday } = local(now, timeZone);
  const reminding = hour >= REMIND_AT && hub.reminded !== day;
  const news: News = {
    outages: [],
    fresh: [],
    over: [],
    reminder: [],
    first: [],
    enough: [],
    still: [],
  };
  const about = new Set<string>();
  hub.held = false;

  const age = (machine: Machine) => now - Math.max(machine.seen, hub.from ?? 0);
  for (const machine of hub.machines.values()) {
    forget(machine, now);
    if (age(machine) >= SILENT) {
      const recent = machine.unusable && now - machine.unusable.at < SILENT;
      const why = recent ? `it reports, but ${machine.unusable?.why}` : "it doesn't report";
      const silence = isWrong(machine.problems.get(SILENCE), "fail", why, now);
      silence.since = Math.min(silence.since, machine.seen);
      machine.problems.set(SILENCE, silence);
    }
  }
  const shared = groups(hub.machines.keys(), places);
  const waiting = undecided(hub, shared, age, now);

  for (const [name, machine] of hub.machines) {

    if (machine.mails?.day !== day) machine.mails = { day, count: 0 };
    const enough = machine.mails.count >= MAILS_A_DAY;
    const add = <T>(list: T[], item: T) => {
      if (enough) {
        hub.held = true;
        return;
      }
      list.push(item);
      about.add(name);
    };
    if (!machine.greeted) add(news.first, { machine: name, checks: machine.checks });
    for (const [check, problem] of machine.problems) {
      const item = { machine: name, check, problem };
      const wait = check === SILENCE && waiting.has(name);
      if (problem.ended !== undefined) {
        if (!untold(problem)) continue;
        if (wait) hub.held = true;
        else add(news.over, item);
      } else if (isNews(problem, now)) {
        problem.due = true;
        if (wait) hub.held = true;
        else add(news.fresh, item);
      } else if (
        reminding &&
        !enough &&
        (problem.level === "fail" || monday) &&
        now - (problem.toldAt ?? 0) > 6 * HOUR
      ) {
        add(news.reminder, item);
      }
    }
    if (about.has(name) && machine.mails.count + 1 === MAILS_A_DAY) news.enough.push(name);
  }

  // As the mail says it. A problem can get worse before the mail is out, or be
  // over and come back. Then what is due is about the next time.
  const mailed = ({ machine, check, problem: { level, since } }: Item) => ({
    machine,
    check,
    level,
    since,
  });
  const open = [...news.fresh, ...news.reminder].map(mailed);
  const over = news.over.map(mailed);
  for (const { place, machines } of shared) {
    // One that has just started to report again is still called silent for a while.
    const silent = machines.filter((name) => {
      const machine = hub.machines.get(name);
      return machine && isOpen(machine.problems.get(SILENCE)) && now - machine.seen >= SILENT;
    });
    if (silent.length < machines.length) {
      const back = news.over.filter(({ machine, check }) => check === SILENCE && machines.includes(machine));
      // Others elsewhere have nothing to do with it, unless a mail named them all.
      const still = silent.filter(
        (name) => place || hub.machines.get(name)?.problems.get(SILENCE)?.everywhere,
      );
      if (back.some(({ problem }) => place || problem.everywhere)) news.still.push(...still);
      continue;
    }
    const together = news.fresh.filter(
      ({ machine, check }) => check === SILENCE && machines.includes(machine),
    );
    if (together.length < 2) continue;
    const since = Math.max(...together.map(({ problem }) => problem.since));
    news.outages.push({ place, machines, since });
    news.fresh = news.fresh.filter((item) => !together.includes(item));
  }
  const sent = (hub: Hub) => {
    if (reminding) hub.reminded = day;
    for (const { machine } of news.first) {
      const known = hub.machines.get(machine);
      if (known) known.greeted = true;
    }
    for (const { machine, check, level, since } of open) {
      const problem = hub.machines.get(machine)?.problems.get(check);
      if (!problem) continue;
      problem.told = worse(level, problem.told);
      problem.toldAt = now;
      delete problem.toldOver;
      if (problem.since === since) delete problem.due;
    }
    for (const { machine, check, level, since } of over) {
      const problem = hub.machines.get(machine)?.problems.get(check);
      if (!problem) continue;
      problem.told ??= level;
      problem.toldAt = now;
      problem.toldOver = true;
      if (problem.since === since) delete problem.due;
    }
    for (const { place, machines } of news.outages) {
      if (place) continue;
      for (const name of machines) {
        const silence = hub.machines.get(name)?.problems.get(SILENCE);
        if (silence) silence.everywhere = true;
      }
    }
    for (const name of about) {
      const mails = hub.machines.get(name)?.mails;
      if (mails?.day === day) mails.count += 1;
    }
  };
  if (about.size === 0) {
    sent(hub);
    return undefined;
  }
  return { news, sent };
}

/**
 * Machines whose silence, or whose return, waits for the others in their group, so
 * that one mail can name them all. They reported at different moments of a minute.
 */
function undecided(
  hub: Hub,
  shared: { machines: string[] }[],
  age: (machine: Machine) => number,
  now: number,
): Set<string> {
  const waiting = new Set<string>();
  for (const { machines } of shared) {
    const states = machines.flatMap((name) => {
      const machine = hub.machines.get(name);
      return machine ? [{ name, machine, silence: machine.problems.get(SILENCE) }] : [];
    });
    const others = states.filter(({ silence }) => !isOpen(silence));
    // None of them has reported lately, so they are probably silent soon.
    const going = others.length > 0 && others.every(({ machine }) => age(machine) >= MISSED);
    const returning = states.some(({ silence }) => isOpen(silence) && silence?.fine !== undefined);
    // The hub was down itself, so it doesn't know yet whether these are back as well.
    const unknown = states.some(
      ({ machine, silence }) => isOpen(silence) && silence?.fine === undefined && age(machine) < SILENT,
    );
    for (const { name, silence } of states) {
      if (!silence) continue;
      if (silence.ended !== undefined && unknown) waiting.add(name);
      if (isOpen(silence) && going) waiting.add(name);
      // Not for one that comes and goes.
      if (silence.ended !== undefined && returning && now - silence.ended < 2 * FINE) waiting.add(name);
    }
  }
  return waiting;
}

function isOpen(problem: Problem | undefined): boolean {
  return problem !== undefined && problem.ended === undefined;
}

/** Whether an open problem needs a mail of its own. */
function isNews(problem: Problem, now: number): boolean {
  if (!problem.told || problem.due) return true;
  if (rank[problem.level] > rank[problem.told]) return true;
  return problem.toldOver === true && now - problem.since >= RETURNS;
}

function worse(a: Level, b: Level | undefined): Level {
  return b && rank[b] > rank[a] ? b : a;
}

/** Problems that are over, and too long ago to come back. */
function forget(machine: Machine, now: number): void {
  for (const [check, problem] of machine.problems) {
    if (problem.ended !== undefined && now - problem.ended >= RETURNS && !untold(problem)) {
      machine.problems.delete(check);
      const { level, text, since, ended, unchecked } = problem;
      const past: Past = { check, level, text, since, ended };
      if (unchecked) past.unchecked = true;
      // Several can be due at once, and not in the order in which they ended.
      machine.past = [...(machine.past ?? []), past].sort((a, b) => a.ended - b.ended).slice(-PAST);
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
