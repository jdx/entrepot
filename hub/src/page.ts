/**
 * The page. It says that all is fine only if every machine in the settings has
 * reported within the last two minutes, and everything in those reports is fine.
 */

import { usage } from "./cpu.ts";
import { label, nobody } from "./mail.ts";
import { type Check, type Disk, plain } from "./report.ts";
import {
  groups,
  type Hub,
  type Level,
  type Machine,
  MISSED,
  type Past,
  SILENCE,
  SILENT,
} from "./rules.ts";
import { LOGO_SVG, SCRIPT, STYLE } from "./static.ts";

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
/** The hub looks once a minute. */
const NOT_LOOKING = 5 * MINUTE;
/** Fuller than this in so many days is worth a word. */
const SOON = 60 * DAY;

export interface View {
  state: Hub;
  /** The last mail didn't go out. */
  unsent: boolean;
  now: number;
  nonce: string;
  /** All machines in the settings, each with its place or nothing. */
  machines: Map<string, string>;
  timeZone: string;
}

/** Text that is HTML already. Everything else is escaped. */
class Html {
  readonly text: string;
  constructor(text: string) {
    this.text = text;
  }
}

type Part = string | number | Html | Html[];

function html(strings: TemplateStringsArray, ...parts: Part[]): Html {
  const write = (part: Part): string => {
    if (part instanceof Html) return part.text;
    if (Array.isArray(part)) return part.map(write).join("");
    return String(part).replace(/[&<>"']/g, (char) => `&#${char.charCodeAt(0)};`);
  };
  return new Html(strings.reduce((all, text, i) => all + write(parts[i - 1] ?? "") + text));
}

const NOTHING = html``;

/** Something that isn't fine. */
interface Need {
  title: string;
  /** Empty if it is about several machines. */
  machine: string;
  text: string;
  note: string;
}

export function render(view: View): string {
  const { state, now, nonce, machines } = view;
  const words = clock(view);
  const found = needs(view, words);
  const names = [...machines.keys()];
  const known = names.flatMap((name) => state.machines.get(name) ?? []);
  const versions = new Set(known.map(({ version }) => version));
  const trouble = hubTrouble(view, words);

  const rows = names.map((name) => {
    const machine = state.machines.get(name);
    const place = machines.get(name) ?? "";
    return row(name, place, machine, { now, words, versions: versions.size > 1 });
  });
  const main =
    names.length === 0
      ? html`<h1>No machine yet</h1><p>Add one to <code>MACHINES</code> in the hub's settings.</p>`
      : html`${trouble ? box(trouble) : NOTHING}<h1>${headline(found, trouble !== undefined)}</h1>
${found.length > 0 ? html`<section><h2>Needs you</h2><ul>${found.map(need)}</ul></section>` : NOTHING}
${activity(view, words)}
<section><h2>Machines</h2><ul>${rows}</ul></section>
${earlier(view, words)}`;

  return html`<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex">
<noscript><meta http-equiv="refresh" content="60"></noscript>
<title>${title(found, trouble !== undefined)}</title>
<link rel="icon" href="/favicon.svg" type="image/svg+xml">
<style nonce="${nonce}">${new Html(STYLE)}</style>
</head>
<body>
<main data-time="${words.time(now)}">
<div class="top"><div class="brand">${new Html(LOGO_SVG)}<b>entrepot</b></div><span>At ${words.time(now)}</span></div>
${main}
</main>
<script nonce="${nonce}">${new Html(SCRIPT)}</script>
</body>
</html>
`.text;
}

function activity({ machines, state, now }: View, words: Words): Html {
  const rows = [...machines.keys()].map((name) => {
    const machine = state.machines.get(name);
    const { bars, mean, coverage, first } = usage(machine?.cpuHistory, now);
    const late = machine?.figures?.cpu !== undefined && now - machine.seen >= MISSED;
    const cpu = machine?.figures?.cpu;
    const threads = machine?.figures?.threads;
    const current = late ? "Stale" : cpu === undefined ? "—" : `${cpu}%`;
    const chart = mean === undefined ? html`<span class="meta">No samples</span>` :
      html`<svg viewBox="0 0 384 100" preserveAspectRatio="none" role="group" aria-label="${name} CPU by quarter hour">${bars.map(({ start, mean, n }, i) => {
        const time = words.bare(first + start * MINUTE);
        if (mean === undefined) {
          return html`<rect role="img" class="gap" x="${4 * i}" width="4" height="100"><title>${time} · No samples</title></rect>`;
        }
        // Leave a mark for a measured zero, distinct from a gap.
        const height = Math.max(4, mean);
        return html`<rect role="img" x="${4 * i}" y="${100 - height}" width="3.5" height="${height}"><title>${time} · ${mean}% CPU · ${n}/15 min</title></rect>`;
      })}</svg>`;
    return html`<li class="activity"><div><b>${name}</b><span class="meta">${threads ? `${threads} threads` : ""}</span></div>
<strong class="${late ? "careful" : ""}">${current}</strong>
<div>${mean === undefined ? "—" : `${mean}%`}<span class="meta">${mean === undefined ? "" : coverage ? `${coverage}% seen` : "<1% seen"}</span></div>
<div class="plot">${chart}</div></li>`;
  });
  return html`<section><h2>CPU activity · last 24 hours</h2>
<div class="activity meta"><span>Machine</span><span>Now</span><span>24h avg</span>
<div class="axis"><span>24h ago</span><span>12h ago</span><span>Now</span></div></div>
<ul>${rows}</ul>
<p class="meta key">Each bar shows 15 minutes of CPU use (0–100%), newest on the right. Averages skip missing minutes. Gaps mean no data.</p></section>`;
}

function headline(found: Need[], trouble: boolean): string {
  const [first, ...others] = found;
  if (!first) return trouble ? "The machines are fine, but the hub isn't" : "Everything is fine";
  if (others.length === 0) return first.title;
  const one = first.machine !== "" && others.every(({ machine }) => machine === first.machine);
  return `${found.length} things are wrong${one ? ` on ${first.machine}` : ""}`;
}

/** For a tab, where there is little space. */
function title(found: Need[], trouble: boolean): string {
  const count = found.length + (trouble ? 1 : 0);
  return count === 0 ? "entrepot" : `(${count}) entrepot`;
}

interface Trouble {
  title: string;
  text: string;
}

/** Then a mail may be missing. */
function hubTrouble({ state, unsent, now }: View, words: Words): Trouble | undefined {
  if (state.looked === undefined || now - state.looked >= NOT_LOOKING) {
    const since = state.looked === undefined ? "yet" : `since ${words.bare(state.looked)}`;
    return {
      title: "No mails are sent",
      text: `The hub hasn't looked for news ${since}. What is below is still what the machines reported.`,
    };
  }
  if (!unsent) return undefined;
  return { title: "The last mail didn't go out", text: "The hub tries again every minute." };
}

const box = ({ title, text }: Trouble) =>
  html`<div class="doubt" role="status"><b>${title}</b><p>${text}</p></div>`;

function needs(view: View, words: Words): Need[] {
  const { state, now, machines } = view;
  const silent = [...machines.keys()].filter((name) => {
    const machine = state.machines.get(name);
    return machine && now - machine.seen >= SILENT;
  });
  const found: Need[] = [];
  const told = new Set<string>();
  // Only those that have reported, as in the mails.
  const reported = [...machines.keys()].filter((name) => state.machines.has(name));
  for (const { place, machines: group } of groups(reported, machines)) {
    if (!group.every((name) => silent.includes(name)) || group.every((name) => told.has(name))) {
      continue;
    }
    const seen = group.map((name) => state.machines.get(name)?.seen ?? 0);
    const together = Math.max(...seen) - Math.min(...seen) < MISSED;
    const cause = place ? "it is probably the network or the power there" : "maybe Cloudflare has a problem";
    for (const name of group) told.add(name);
    found.push({
      title: nobody(place),
      machine: "",
      text: `${group.join(", ")}. ${together ? `They stopped together, so ${cause}.` : "They stopped at different times."}`,
      note: `Last report ${words.when(Math.max(...seen))}`,
    });
  }

  for (const name of machines.keys()) {
    const machine = state.machines.get(name);
    if (!machine) {
      found.push({
        title: `${name} has never reported`,
        machine: name,
        text: "Nothing is known about it.",
        note: "",
      });
      continue;
    }
    const age = now - machine.seen;
    if (age >= MISSED && !told.has(name)) found.push(quiet(name, machine, age, words));
    found.push(...failing(name, machine, age, words));
  }
  return found;
}

function quiet(name: string, machine: Machine, age: number, words: Words): Need {
  const { unusable, problems } = machine;
  const why = unusable && unusable.at > machine.seen ? ` It reports, but ${unusable.why}.` : "";
  const mailed = problems.get(SILENCE);
  return {
    title: age >= SILENT ? `${name} is silent` : `${name} is late`,
    machine: name,
    text: `Its last report is ${words.long(age)} old.${why}`,
    note: words.mailed(mailed && mailed.ended === undefined && mailed.told ? mailed.toldAt : undefined),
  };
}

/** What the newest report says, and what was wrong until moments ago. */
function failing(name: string, machine: Machine, age: number, words: Words): Need[] {
  const old = age >= MISSED ? "In its last report. " : "";
  const found: Need[] = [];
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
      note: `${old}${open ? `Since ${words.bare(open.since)}. ${words.mailed(open.told && open.toldAt)}` : "New, so there was no mail yet"}`,
    });
  }
  // Can't happen, but it must not be hidden if it does.
  for (const [check, problem] of machine.problems) {
    if (check === SILENCE || checks.has(check) || problem.ended !== undefined) continue;
    found.push({
      title: `${name}, ${label(check)}: no longer checked`,
      machine: name,
      text: `Before: ${problem.text}.`,
      note: `Since ${words.bare(problem.since)}`,
    });
  }
  return found;
}

const level = (state: Check["state"] | Level) => (state === "fail" ? "failing" : "needs a look");

const need = ({ title, text, note }: Need) =>
  html`<li class="need"><b>${title}</b><p>${text}</p>${note ? html`<p class="meta">${note}</p>` : NOTHING}</li>`;

interface Context {
  now: number;
  words: Words;
  /** Whether the machines have different ones. */
  versions: boolean;
}

function row(name: string, place: string, machine: Machine | undefined, context: Context): Html {
  const { now, words } = context;
  if (!machine) {
    return html`<li class="machine gone"><div class="name"><b>${name}</b><span class="meta">${place}</span></div>
<div class="wide"><p class="careful">Never reported</p></div></li>`;
  }
  const { figures } = machine;
  const systems: Record<string, string> = { linux: "Linux", macos: "macOS", windows: "Windows" };
  const kind = [
    figures && (systems[figures.system] ?? figures.system),
    figures && `${figures.threads} threads`,
    place,
    context.versions && `entrepot ${machine.version}`,
  ];
  const head = html`<div class="name"><b>${name}</b><span class="meta">${kind.filter(Boolean).join(", ")}</span></div>`;

  const age = now - machine.seen;
  const bad = machine.checks.filter(({ state }) => state !== "ok");
  const list = (checks: Check[]) => checks.map((check) => label(check.name) || "(no name)").join(", ");
  if (age >= SILENT) {
    const then = bad.length === 0 ? "It was fine then" : `Not fine then: ${list(bad)}`;
    return html`<li class="machine gone">${head}<div class="wide"><p class="careful">Silent</p>
<p class="meta">Last report ${words.when(machine.seen)}, ${words.long(age)} ago. ${then}.</p></div></li>`;
  }
  const good = list(machine.checks.filter(({ state }) => state === "ok"));
  const reported = html`<span${age >= MISSED ? html` class="careful"` : NOTHING}>Reported ${words.short(age)} ago.</span>`;
  const checks = html`<p class="meta checks">${bad.length > 0 ? html`<span class="careful">Not fine: ${list(bad)}.</span> ` : NOTHING}${good ? `Fine: ${good}. ` : ""}${reported}</p>`;
  return html`<li class="machine">${head}${figures ? meters(machine, now) : html`<p class="meta wide">This version of entrepot sends no numbers.</p>`}${checks}</li>`;
}

function meters({ figures, checks, disks, seen }: Machine, now: number): Html {
  if (!figures) return NOTHING;
  const warns = (name: string) => checks.some((check) => check.name === name && check.state !== "ok");
  const { memory } = figures;
  const stale = figures.cpu !== undefined && now - seen >= MISSED;
  const cpu = stale ? undefined : figures.cpu;
  const used = memory && memory.total > 0 ? 100 - (memory.available / memory.total) * 100 : undefined;
  return html`${meter("CPU", cpu, stale ? "stale" : cpu === undefined ? "not known" : `${cpu}%`, false)}
${meter("Memory", used, used === undefined ? "not known" : `${Math.round(used)}% of ${size(memory?.total ?? 0)}`, warns("memory"))}
<div class="wide">${figures.disks.map((disk) => {
    const filling = growth(disk, disks?.get(disk.path) ?? [], now);
    const words = `${disk.percent}%, ${size(disk.free)} free${filling}`;
    return meter(`Disk ${plain(disk.path, 60)}`, disk.percent, words, warns(`disk ${disk.path}`));
  })}</div>`;
}

const meter = (name: string, percent: number | undefined, words: string, careful: boolean) =>
  html`<div class="use"><div class="meta"><span>${name}</span><span${careful ? html` class="careful"` : NOTHING}>${words}</span></div>
<svg class="bar${careful ? " warn" : ""}" viewBox="0 0 100 1" preserveAspectRatio="none" aria-hidden="true"><rect width="${Math.round(percent ?? 0)}" height="1"/></svg></div>`;

/** How long until a disk is full, going by the last days. */
export function growth(disk: Disk, samples: { at: number; used: number }[], now: number): string {
  const [first] = samples;
  if (!first || now - first.at < DAY) return "";
  const speed = (disk.total - disk.free - first.used) / (now - first.at);
  const left = disk.free / speed;
  if (speed <= 0 || left > SOON) return ", steady";
  return `, full in ${left < 2 * DAY ? `${Math.round(left / HOUR)} hours` : `${Math.round(left / DAY)} days`}`;
}

function size(bytes: number): string {
  const units = ["MiB", "GiB", "TiB"];
  let value = bytes / 2 ** 20;
  let unit = 0;
  while (value >= 1000 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(value < 10 ? 1 : 0)} ${units[unit]}`;
}

function earlier({ state, machines }: View, words: Words): Html {
  const all = [...machines.keys()].flatMap((name) => {
    const { past = [], problems = new Map() } = state.machines.get(name) ?? {};
    const ended = [...problems].flatMap(([check, problem]) =>
      problem.ended === undefined ? [] : [{ ...problem, ended: problem.ended, check }],
    );
    return [...past, ...ended].map((item: Past) => ({ name, ...item }));
  });
  const newest = all.sort((a, b) => b.ended - a.ended).slice(0, 10);
  if (newest.length === 0) return NOTHING;
  return html`<section><h2>Earlier</h2><ul>${newest.map(({ name, check, text, since, ended, unchecked }) => {
    const what = check === SILENCE ? `${name} was silent` : `${name}, ${label(check)}: ${text}`;
    const how = unchecked ? ", then no longer checked" : "";
    return html`<li class="past">${what}<p class="meta">${words.bare(since)}, for ${words.long(ended - since)}${how}</p></li>`;
  })}</ul></section>`;
}

type Words = ReturnType<typeof clock>;

function clock({ now, timeZone }: View) {
  const format = (options: Intl.DateTimeFormatOptions) =>
    new Intl.DateTimeFormat("en-US", { timeZone, ...options });
  const day = format({ year: "numeric", month: "numeric", day: "numeric" });
  const time = format({ hour: "numeric", minute: "2-digit" });
  const date = format({ month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
  const today = (at: number) => day.format(at) === day.format(now);
  const bare = (at: number) => (today(at) ? time : date).format(at);
  const when = (at: number) => `${today(at) ? "at" : "on"} ${bare(at)}`;
  const count = (value: number, unit: string) => `${value} ${unit}${value === 1 ? "" : "s"}`;
  const long = (span: number) => {
    if (span < 2 * HOUR) return count(Math.max(Math.round(span / MINUTE), 1), "minute");
    if (span < 2 * DAY) return count(Math.round(span / HOUR), "hour");
    return count(Math.round(span / DAY), "day");
  };
  return {
    time: (at: number) => time.format(at),
    when,
    bare,
    long,
    short: (span: number) => (span < MINUTE ? `${Math.max(Math.round(span / 1000), 0)} s` : long(span)),
    mailed: (at: number | undefined | "") => (at ? `Mailed ${when(at)}` : "No mail yet"),
  };
}
