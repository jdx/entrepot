/**
 * The page. It says that all is fine only if every machine in the settings has
 * reported within the last two minutes, and everything in those reports is fine.
 */

import { jobUsage, usage } from "./cpu.ts";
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
import { BUILD, LOGO_SVG, SCRIPT, STYLE } from "./static.ts";

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
/** The hub looks once a minute. */
const NOT_LOOKING = 5 * MINUTE;
/** Fuller than this in so many days is worth a word. */
const SOON = 60 * DAY;
/** Disk changes smaller than this over the last week still read as steady. */
const NOTICEABLE_DISK_DELTA = 100 * 2 ** 20;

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
  note: Html;
}

export function render(view: View): string {
  const { state, now, nonce, machines } = view;
  const words = clock(view);
  const found = needs(view, words);
  const names = [...machines.keys()];
  const anchors = new Map(names.map((name, i) => [name, `m-${i}`]));
  const known = names.flatMap((name) => state.machines.get(name) ?? []);
  const versions = new Set(known.map(({ version }) => version));
  const trouble = hubTrouble(view, words);
  const alert = found.length > 0 || trouble !== undefined;

  const unhealthy = (name: string) => {
    const machine = state.machines.get(name);
    if (!machine || now - machine.seen >= MISSED) return true;
    if (machine.checks.some(({ state }) => state !== "ok")) return true;
    for (const [check, problem] of machine.problems) {
      if (check !== SILENCE && problem.ended === undefined) return true;
    }
    return false;
  };
  const ordered = [
    ...names.filter(unhealthy),
    ...names.filter((name) => !unhealthy(name)),
  ];
  const rows = ordered.map((name) => {
    const machine = state.machines.get(name);
    const place = machines.get(name) ?? "";
    const id = anchors.get(name) ?? "";
    return row(name, place, id, machine, { now, words, versions: versions.size > 1, isBad: unhealthy(name) });
  });
  const main =
    names.length === 0
      ? html`<h1>No machine yet</h1><p>Add one to <code>MACHINES</code> in the hub's settings.</p>`
      : html`${trouble ? box(trouble) : NOTHING}<h1>${headline(found, trouble !== undefined)}</h1>
${summary(view, names, unhealthy)}
${found.length > 0 ? html`<section><h2>Needs you</h2><ul>${found.map((item) => need(item, anchors))}</ul></section>` : NOTHING}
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
<link rel="icon" href="/favicon.svg${alert ? "?state=warn" : ""}" type="image/svg+xml">
<style nonce="${nonce}">${new Html(STYLE)}</style>
</head>
<body>
<main data-time="${words.timeZone(now)}" data-now="${now}" data-build="${BUILD}">
<div class="top"><div class="brand">${new Html(LOGO_SVG)}<b>entrepot</b></div><span>At ${words.timeZoneEl(now)}</span><a class="refresh meta" href="/" title="Refresh now (r)">Refresh</a></div>
${main}
</main>
<p class="sr-only" role="status" aria-live="polite" aria-atomic="true" data-live></p>
<script nonce="${nonce}">${new Html(SCRIPT)}</script>
</body>
</html>
`.text;
}

function summary({ state, now }: View, names: string[], unhealthy: (name: string) => boolean): Html {
  const fineCount = names.filter((name) => !unhealthy(name)).length;
  let cpuWeighted = 0;
  let cpuThreads = 0;
  let memUsed = 0;
  let memTotal = 0;
  let jobsRunning = 0;
  let jobsQueued = 0;
  let jobsSlots = 0;
  let hasJobs = false;
  let allHaveSlots = true;
  for (const name of names) {
    const machine = state.machines.get(name);
    if (!machine || now - machine.seen >= MISSED || !machine.figures) continue;
    const { cpu, threads, memory, jobs } = machine.figures;
    if (cpu !== undefined && threads > 0) {
      cpuWeighted += cpu * threads;
      cpuThreads += threads;
    }
    if (memory && memory.total > 0) {
      memTotal += memory.total;
      memUsed += Math.max(0, memory.total - memory.available);
    }
    if (jobs) {
      hasJobs = true;
      jobsRunning += jobs.running;
      jobsQueued += jobs.queued;
      if (jobs.slots !== undefined) jobsSlots += jobs.slots;
      else allHaveSlots = false;
    }
  }
  const parts: Html[] = [
    html`<span><strong${fineCount < names.length ? html` class="careful"` : NOTHING}>${fineCount} of ${names.length}</strong> fine</span>`,
  ];
  if (cpuThreads > 0) {
    parts.push(html`<span><strong>${Math.round(cpuWeighted / cpuThreads)}%</strong> CPU across ${cpuThreads} threads</span>`);
  }
  if (memTotal > 0) {
    parts.push(html`<span><strong>${size(memUsed)}</strong> of ${size(memTotal)} RAM</span>`);
  }
  if (hasJobs) {
    const count = allHaveSlots && jobsSlots > 0 ? `${jobsRunning}/${jobsSlots}` : `${jobsRunning}`;
    const word = !allHaveSlots && jobsRunning === 1 ? "job" : "jobs";
    const queued =
      jobsQueued > 0 ? html` (<strong class="careful">${jobsQueued} queued</strong>)` : NOTHING;
    parts.push(html`<span><strong>${count}</strong> ${word}${queued}</span>`);
  }
  return html`<div class="summary" aria-label="Fleet summary">${parts}</div>`;
}

function activity(view: View, words: Words): Html {
  const hasJobs = [...view.machines.keys()].some((name) => {
    const machine = view.state.machines.get(name);
    return machine?.figures?.jobs !== undefined || jobUsage(machine?.jobsHistory, view.now).mean !== undefined;
  });
  const tabs = hasJobs
    ? html`
<div class="tabs" role="tablist" aria-label="Activity metric">
<button type="button" id="tab-usage" role="tab" aria-selected="true" aria-controls="panel-usage" data-metric="usage">CPU and memory</button>
<button type="button" id="tab-jobs" role="tab" aria-selected="false" aria-controls="panel-jobs" data-metric="jobs">Jobs</button>
</div>`
    : NOTHING;
  return html`<section>
<div class="section-head"><h2>Activity · last 24 hours</h2>${tabs}</div>
${usagePanel(view, words, hasJobs)}${hasJobs ? html`\n${jobsPanel(view, words, true)}` : NOTHING}
</section>`;
}

/** The current values are next to the newest end of the chart. */
const ACTIVITY_HEAD = html`<div class="activity meta"><span>Machine</span><span>24h avg</span>
<div class="axis"><span>24h ago</span><span>18h</span><span>12h</span><span>6h</span></div><span>Now</span></div>`;

function jobsPanel({ machines, state, now }: View, words: Words, hidden: boolean): Html {
  const rows = [...machines.keys()].map((name) => {
    const machine = state.machines.get(name);
    const { bars, mean, peak, coverage, first } = jobUsage(machine?.jobsHistory, now);
    const jobs = machine?.figures?.jobs;
    const late = machine !== undefined && now - machine.seen >= MISSED;
    const isStale = late && jobs !== undefined;
    const current = isStale
      ? "Stale"
      : jobs === undefined
        ? "—"
        : jobs.slots
          ? `${jobs.running}/${jobs.slots}`
          : String(jobs.running);
    const detail = [
      jobs?.slots && `${jobs.slots} slots`,
      !late && jobs && jobs.queued > 0 && `${jobs.queued} queued`,
    ]
      .filter(Boolean)
      .join(" · ");
    const scale = Math.max(jobs?.slots ?? 0, peak ?? 0, 1);
    const chart =
      mean === undefined
        ? html`<span class="meta">No samples</span>`
        : html`<svg viewBox="0 0 384 100" preserveAspectRatio="none" role="group" tabindex="0" aria-label="${name} Jobs by quarter hour" data-machine="${name}" data-first="${first}">${bars.map(({ start, mean: barMean, max: barMax, n }, i) => {
            const time = words.bare(first + start * MINUTE);
            if (barMean === undefined) {
              return html`<rect role="img" class="gap" x="${4 * i}" width="4" height="100"><title>${time} · No samples</title></rect>`;
            }
            // Leave a mark for an idle worker, distinct from a gap.
            const height = Math.max(4, Math.min(100, Math.round((barMean / scale) * 100)));
            const label =
              barMax !== undefined && barMax !== barMean
                ? `${barMean} avg (max ${barMax}) jobs`
                : `${barMean} ${barMean === 1 ? "job" : "jobs"}`;
            return html`<rect role="img" x="${4 * i}" y="${100 - height}" width="3.5" height="${height}"><title>${time} · ${label} · ${n}/15 min</title></rect>`;
          })}</svg>`;
    const seen = coverage ? `${coverage}% seen` : "<1% seen";
    const sub = mean === undefined ? "" : `${seen}${peak !== undefined ? ` · peak ${peak}` : ""}`;
    return html`<li class="activity"><div><b>${name}</b><span class="meta">${detail}</span></div>
<div>${mean === undefined ? "—" : String(mean)}<span class="meta">${sub}</span></div>
<div class="plot">${chart}</div>
<div class="now"><strong${isStale ? html` class="careful"` : NOTHING}>${current}</strong></div></li>`;
  });
  const key =
    "Each bar shows 15 minutes of active + queued worker jobs, scaled to each machine's slots or 24h peak, newest on the right. Averages skip missing minutes. Gaps mean no data.";
  return html`<div id="panel-jobs" role="tabpanel" aria-labelledby="tab-jobs" data-panel="jobs"${hidden ? html` hidden` : NOTHING}>
${ACTIVITY_HEAD}
<ul>${rows}</ul>
<p class="meta key" data-default="${key}" data-readout>${key}</p>
</div>`;
}

function usagePanel({ machines, state, now }: View, words: Words, tabbed: boolean): Html {
  const rows = [...machines.keys()].map((name) => {
    const machine = state.machines.get(name);
    const cpu = usage(machine?.cpuHistory, now);
    const memory = usage(machine?.memoryHistory, now);
    const figures = machine?.figures;
    const total = figures?.memory?.total ?? 0;
    const detail = [figures?.threads && `${figures.threads} threads`, total > 0 && size(total)]
      .filter(Boolean)
      .join(" · ");
    const empty = cpu.mean === undefined && memory.mean === undefined;
    const average = (kind: string, { mean, peak }: typeof cpu) =>
      html`<div>${kind} ${mean === undefined ? "—" : html`${mean}% <span class="meta">peak ${peak ?? mean}%</span>`}</div>`;
    const averages = empty
      ? html`<div>—</div>`
      : html`<div class="avg">${average("CPU", cpu)}${average("Memory", memory)}<span class="meta">${seen(cpu.coverage, memory.coverage)}</span></div>`;
    return html`<li class="activity"><div><b>${name}</b><span class="meta">${detail}</span></div>
${averages}
<div class="plot">${empty ? html`<span class="meta">No samples</span>` : usageChart(name, cpu, memory, words)}</div>
${usageNow(machine, now)}</li>`;
  });
  const key =
    "Bars are CPU and the line is memory, both 0–100%, in steps of 15 minutes, newest on the right. Averages skip missing minutes. Gaps mean no data.";
  return html`<div id="panel-usage"${tabbed ? html` role="tabpanel" aria-labelledby="tab-usage"` : NOTHING} data-panel="usage">
${ACTIVITY_HEAD}
<ul>${rows}</ul>
<p class="meta key" data-default="${key}" data-readout>${key}</p>
</div>`;
}

/** How much of the day has samples. CPU and memory can differ, such as after a restart. */
function seen(cpu: number, memory: number): string {
  const percent = (coverage: number) => (coverage ? `${coverage}%` : "<1%");
  return cpu === memory ? `${percent(cpu)} seen` : `${percent(cpu)} / ${percent(memory)} seen`;
}

/** CPU as bars with memory as a line over them. One `rect` per step takes the pointer. */
function usageChart(name: string, cpu: ReturnType<typeof usage>, memory: ReturnType<typeof usage>, words: Words): Html {
  let bars = "";
  let line = "";
  let joined = false;
  const steps = cpu.bars.map(({ start, mean, n }, i) => {
    const { mean: used, n: usedCount = 0 } = memory.bars[i] ?? {};
    const x = 4 * i;
    if (mean !== undefined) {
      // Leave a mark for a measured zero, distinct from a gap.
      const height = Math.max(4, Math.min(100, mean));
      bars += `M${x} 100v-${height}h3.5v${height}z`;
    }
    if (used !== undefined) {
      // Keep the whole stroke inside at 0% and 100%.
      const y = Math.max(2, Math.min(98, 100 - used));
      line += `${joined ? `V${y}` : `M${x} ${y}`}H${x + 4}`;
    }
    joined = used !== undefined;
    const time = words.bare(cpu.first + start * MINUTE);
    const none = mean === undefined && used === undefined;
    const counts = n === usedCount ? `${n}/15 min` : `${n}/15 min CPU, ${usedCount}/15 min memory`;
    const value = (percent: number | undefined) => (percent === undefined ? "no samples" : `${percent}%`);
    const tip = none ? "No samples" : `CPU ${value(mean)} · Memory ${value(used)} · ${counts}`;
    return html`<rect role="img" class="step${none ? " gap" : ""}" x="${x}" width="4" height="100"><title>${time} · ${tip}</title></rect>`;
  });
  return html`<svg viewBox="0 0 384 100" preserveAspectRatio="none" role="group" tabindex="0" aria-label="${name} CPU and memory by quarter hour" data-machine="${name}" data-first="${cpu.first}"><path class="cpu" d="${bars}"/><path class="halo" d="${line}"/><path class="memory" d="${line}"/>${steps}</svg>`;
}

/** What the last report says, or that it is too old to call it the present. */
function usageNow(machine: Machine | undefined, now: number): Html {
  const figures = machine?.figures;
  if (!machine || !figures) return html`<div class="now">—</div>`;
  if (now - machine.seen >= MISSED) return html`<div class="now"><strong class="careful">Stale</strong></div>`;
  const { cpu, load, threads, memory } = figures;
  const used =
    memory && memory.total > 0
      ? `${Math.round(100 * (1 - Math.min(memory.available, memory.total) / memory.total))}%`
      : "—";
  const overloaded = load !== undefined && threads > 0 && load[0] > threads;
  return html`<div class="now"><div class="cpu"><span class="meta">CPU</span><strong>${cpu === undefined ? "—" : `${cpu}%`}</strong></div>
<div class="memory"><span class="meta">Memory</span><strong>${used}</strong></div>${
    load
      ? html`
<div title="Average over the last minute"><span class="meta">Load</span><strong${overloaded ? html` class="careful"` : NOTHING}>${load[0].toFixed(2)}</strong></div>`
      : NOTHING
  }</div>`;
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
  text: Part;
}

/** Then a mail may be missing. */
function hubTrouble({ state, unsent, now }: View, words: Words): Trouble | undefined {
  if (state.looked === undefined || now - state.looked >= NOT_LOOKING) {
    const since = state.looked === undefined ? "yet" : html`since ${words.bareEl(state.looked)}`;
    return {
      title: "No mails are sent",
      text: html`The hub hasn't looked for news ${since}. What is below is still what the machines reported.`,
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
      note: html`Last report ${words.whenEl(Math.max(...seen))}`,
    });
  }

  for (const name of machines.keys()) {
    const machine = state.machines.get(name);
    if (!machine) {
      found.push({
        title: `${name} has never reported`,
        machine: name,
        text: "Nothing is known about it.",
        note: NOTHING,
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
    note: words.mailedEl(mailed && mailed.ended === undefined && mailed.told ? mailed.toldAt : undefined),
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
      note: open
        ? html`${old}Since ${words.bareEl(open.since)}. ${words.mailedEl(open.told && open.toldAt)}`
        : check.wait
          ? html`${old}No mail yet, only if it goes on for ${words.long(check.wait * MINUTE)}`
          : html`${old}New, so there was no mail yet`,
    });
  }
  // Can't happen, but it must not be hidden if it does.
  for (const [check, problem] of machine.problems) {
    if (check === SILENCE || checks.has(check) || problem.ended !== undefined) continue;
    found.push({
      title: `${name}, ${label(check)}: no longer checked`,
      machine: name,
      text: `Before: ${problem.text}.`,
      note: html`Since ${words.bareEl(problem.since)}`,
    });
  }
  return found;
}

const level = (state: Check["state"] | Level) => (state === "fail" ? "failing" : "needs a look");

const need = ({ title, machine, text, note }: Need, anchors: Map<string, string>) => {
  const id = machine ? anchors.get(machine) : undefined;
  const heading = id ? html`<a href="#${id}">${title}</a>` : title;
  return html`<li class="need"><b>${heading}</b><p>${text}</p>${note.text ? html`<p class="meta">${note}</p>` : NOTHING}</li>`;
};

interface Context {
  now: number;
  words: Words;
  /** Whether the machines have different ones. */
  versions: boolean;
  /** Shared health verdict from `unhealthy()`. */
  isBad: boolean;
}

function row(name: string, place: string, id: string, machine: Machine | undefined, context: Context): Html {
  const { now, words } = context;
  if (!machine) {
    return html`<li id="${id}" class="machine gone bad"><div class="name"><b>${name}</b><span class="meta">${place}</span></div>
<div class="wide"><p class="careful">Never reported</p></div></li>`;
  }
  const { figures } = machine;
  const age = now - machine.seen;
  const systems: Record<string, string> = { linux: "Linux", macos: "macOS", windows: "Windows" };
  const uptime =
    age < SILENT && machine.up !== undefined
      ? machine.restarted !== undefined && now - machine.restarted < DAY
        ? `restarted ${words.long(now - machine.restarted)} ago`
        : `up ${words.short(machine.up * 1000)}`
      : undefined;
  const jobs = figures?.jobs;
  const oldest = jobs?.oldest_wait_s === undefined ? "" : `, oldest ${jobs.oldest_wait_s}s`;
  const jobsText =
    age < SILENT && jobs
      ? `${jobs.running}${jobs.slots ? `/${jobs.slots}` : ""} ${jobs.running === 1 && !jobs.slots ? "job" : "jobs"}${jobs.queued > 0 ? `, ${jobs.queued} queued${oldest}` : ""}`
      : undefined;
  const kind = [
    figures && (systems[figures.system] ?? figures.system),
    figures && `${figures.threads} threads`,
    place,
    uptime,
    jobsText,
    context.versions && `entrepot ${machine.version}`,
  ];
  const head = html`<div class="name"><b>${name}</b><span class="meta">${kind.filter(Boolean).join(", ")}</span></div>`;

  const bad = machine.checks.filter(({ state }) => state !== "ok");
  const list = (checks: Check[]) => checks.map((check) => label(check.name) || "(no name)").join(", ");
  if (age >= SILENT) {
    const then = bad.length === 0 ? "It was fine then" : `Not fine then: ${list(bad)}`;
    return html`<li id="${id}" class="machine gone bad">${head}<div class="wide"><p class="careful">Silent</p>
<p class="meta">Last report ${words.whenEl(machine.seen)}, ${words.long(age)} ago. ${then}.</p></div></li>`;
  }
  const good = list(machine.checks.filter(({ state }) => state === "ok"));
  const reported = html`<span${age >= MISSED ? html` class="careful"` : NOTHING}>Reported ${words.short(age)} ago.</span>`;
  const summaryLine = html`${bad.length > 0 ? html`<span class="careful">Not fine: ${list(bad)}.</span> ` : NOTHING}${good ? `Fine: ${good}. ` : ""}${reported}`;
  const checks =
    machine.checks.length > 0
      ? html`<details class="checks" data-machine="${name}"><summary class="meta">${summaryLine}</summary>
<ul class="check-list">${machine.checks.map((check) => html`<li><b>${label(check.name) || "(no name)"}</b><span class="${check.state === "ok" ? "meta" : "careful"}">${check.state}</span><span class="meta">${check.text}</span></li>`)}</ul></details>`
      : html`<p class="meta checks">${summaryLine}</p>`;
  return html`<li id="${id}" class="machine${context.isBad ? " bad" : ""}">${head}${figures ? meters(machine, now) : html`<p class="meta wide">This version of entrepot sends no numbers.</p>`}${checks}</li>`;
}

function meters({ figures, checks, disks, seen }: Machine, now: number): Html {
  if (!figures) return NOTHING;
  const warns = (name: string) => checks.some((check) => check.name === name && check.state !== "ok");
  const { memory } = figures;
  const late = now - seen >= MISSED;
  const stale = figures.cpu !== undefined && late;
  const cpu = stale ? undefined : figures.cpu;
  const load = late ? undefined : figures.load;
  const loadText = load ? ` · load ${load[0].toFixed(2)}, ${load[1].toFixed(2)}` : "";
  const overloaded = load !== undefined && figures.threads > 0 && load[0] > figures.threads;
  const cpuWords = stale ? "stale" : `${cpu === undefined ? "not known" : `${cpu}%`}${loadText}`;
  const used = memory && memory.total > 0 ? 100 - (memory.available / memory.total) * 100 : undefined;
  return html`${meter("CPU", cpu, cpuWords, overloaded)}
${meter("Memory", used, used === undefined ? "not known" : `${Math.round(used)}% of ${size(memory?.total ?? 0)}`, warns("memory"))}
<div class="wide">${figures.disks.map((disk) => {
    const samples = disks?.get(disk.path) ?? [];
    const filling = growth(disk, samples, now);
    const trend = filling === ", steady" ? diskDelta(disk, samples, now) || filling : filling;
    const words = `${disk.percent}%, ${size(disk.free)} free${trend}`;
    const careful = warns(`disk ${disk.path}`);
    return meter(`Disk ${plain(disk.path, 60)}`, disk.percent, words, careful, diskSparkline(disk, samples, now, careful, seen));
  })}</div>`;
}

const meter = (name: string, percent: number | undefined, words: string, careful: boolean, extra: Html = NOTHING) =>
  html`<div class="use"><div class="meta"><span>${name}</span><span${careful ? html` class="careful"` : NOTHING}>${words}</span></div>
<div class="meter-row"><svg class="bar${careful ? " warn" : ""}" viewBox="0 0 100 1" preserveAspectRatio="none" aria-hidden="true"><rect width="${Math.round(percent ?? 0)}" height="1"/></svg>${extra}</div></div>`;

/** 7-day used-space sparkline for a disk once at least two samples exist. */
export function diskSparkline(
  disk: Disk,
  samples: { at: number; used: number }[],
  now: number,
  careful = false,
  seen = now,
): Html {
  if (disk.total <= 0) return NOTHING;
  const start = now - 7 * DAY;
  const recent = samples.filter((s) => s.at >= start && s.at <= now);
  const lastSample = recent.at(-1);
  if (recent.length < 2 || !lastSample) return NOTHING;
  const liveUsed = Math.max(disk.total - disk.free, 0);
  const liveAt = Math.min(seen, now);
  const points = lastSample.at < liveAt ? [...recent, { at: liveAt, used: liveUsed }] : recent;
  const firstPoint = points[0];
  const lastPoint = points.at(-1);
  if (!firstPoint || !lastPoint) return NOTHING;
  const values = points.map((p) => p.used);
  const min = Math.min(...values);
  const max = Math.max(...values);
  const ceiling = Math.max(disk.total, max);
  const span = Math.max(max - min, ceiling * 0.05, 1);
  const mid = (min + max) / 2;
  const lo = Math.max(0, Math.min(ceiling - span, mid - span / 2));
  const hi = lo + span;
  const coords = points.map(({ at, used }): [string, string] => {
    const x = Math.max(0, Math.min(64, ((at - start) / (7 * DAY)) * 64));
    const ratio = Math.max(0, Math.min(1, (used - lo) / (hi - lo)));
    const y = 14 - ratio * 12;
    return [x.toFixed(1), y.toFixed(1)];
  });
  const firstCoord = coords[0];
  const lastCoord = coords.at(-1);
  if (!firstCoord || !lastCoord) return NOTHING;
  const line = coords.map(([x, y]) => `${x},${y}`).join(" ");
  const area = `${firstCoord[0]},16 ${line} ${lastCoord[0]},16`;
  const firstUsed = firstPoint.used;
  const lastUsed = lastPoint.used;
  const range =
    min < Math.min(firstUsed, lastUsed) || max > Math.max(firstUsed, lastUsed)
      ? ` (range ${size(min)}–${size(max)})`
      : "";
  const title = `7-day used space: ${size(firstUsed)} to ${size(lastUsed)}${range}`;
  return html`<svg class="spark${careful ? " warn" : ""}" viewBox="0 0 64 16" role="img" aria-label="${title}"><title>${title}</title><polygon class="area" points="${area}"/><polyline class="line" points="${line}"/></svg>`;
}

/** How long until a disk is full, going by the last days. */
export function growth(disk: Disk, samples: { at: number; used: number }[], now: number): string {
  const [first] = samples;
  if (!first || now - first.at < DAY) return "";
  const speed = (disk.total - disk.free - first.used) / (now - first.at);
  const left = disk.free / speed;
  if (speed <= 0 || left > SOON) return ", steady";
  return `, full in ${left < 2 * DAY ? `${Math.round(left / HOUR)} hours` : `${Math.round(left / DAY)} days`}`;
}

/** Change in used space over the sample window when a disk isn't filling fast. */
export function diskDelta(disk: Disk, samples: { at: number; used: number }[], now: number): string {
  const [first] = samples;
  if (!first || now - first.at < DAY) return "";
  const diff = Math.max(disk.total - disk.free, 0) - first.used;
  if (Math.abs(diff) < NOTICEABLE_DISK_DELTA) return "";
  const days = Math.max(1, Math.round((now - first.at) / DAY));
  return `, ${diff > 0 ? "+" : "−"}${size(Math.abs(diff))} / ${days}d`;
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
    return html`<li class="past">${what}<p class="meta">${words.bareEl(since)}, for ${words.long(ended - since)}${how}</p></li>`;
  })}</ul></section>`;
}

type Words = ReturnType<typeof clock>;

function clock({ now, timeZone }: View) {
  const format = (options: Intl.DateTimeFormatOptions) =>
    new Intl.DateTimeFormat("en-US", { timeZone, ...options });
  const day = format({ year: "numeric", month: "numeric", day: "numeric" });
  const time = format({ hour: "numeric", minute: "2-digit" });
  const date = format({ month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
  const zoneFmt = format({ timeZoneName: "short" });
  const zone = (at: number) =>
    zoneFmt.formatToParts(at).find((part) => part.type === "timeZoneName")?.value ?? timeZone;
  const today = (at: number) => day.format(at) === day.format(now);
  const bare = (at: number) => (today(at) ? time : date).format(at);
  const when = (at: number) => `${today(at) ? "at" : "on"} ${bare(at)}`;
  const timeZoneText = (at: number) => `${time.format(at)} ${zone(at)}`;
  const bareEl = (at: number) => html`<time data-ts="${at}" data-fmt="bare">${bare(at)}</time>`;
  const whenEl = (at: number) => html`<time data-ts="${at}" data-fmt="when">${when(at)}</time>`;
  const timeZoneEl = (at: number) => html`<time data-ts="${at}" data-fmt="time-zone">${timeZoneText(at)}</time>`;
  const count = (value: number, unit: string) => `${value} ${unit}${value === 1 ? "" : "s"}`;
  const long = (span: number) => {
    if (span < 2 * HOUR) return count(Math.max(Math.round(span / MINUTE), 1), "minute");
    if (span < 2 * DAY) return count(Math.round(span / HOUR), "hour");
    return count(Math.round(span / DAY), "day");
  };
  return {
    time: (at: number) => time.format(at),
    timeZone: timeZoneText,
    timeZoneEl,
    when,
    whenEl,
    bare,
    bareEl,
    long,
    short: (span: number) => (span < MINUTE ? `${Math.max(Math.round(span / 1000), 0)} s` : long(span)),
    mailed: (at: number | undefined | "") => (at ? `Mailed ${when(at)}` : "No mail yet"),
    mailedEl: (at: number | undefined | "") => (at ? html`Mailed ${whenEl(at)}` : html`No mail yet`),
  };
}
