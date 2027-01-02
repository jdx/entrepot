/** What is the same on every page. */

/** Wing, sides and lid of the parcel. */
const LOGO_MARK =
  '<path d="M0 8h10a4 4 0 0 1 4 4v10H9a4 4 0 0 1-4-4h6a2 2 0 0 0-2-2H6a3 3 0 0 1-3-3h7a2 2 0 0 0-2-2H3a3 3 0 0 1-3-3Z"/>' +
  '<path d="M16 12l7 3.5V25l-7-3.5ZM32 12l-7 3.5V25l7-3.5Z"/>' +
  '<path class="lid" d="M24 6 32 10 24 14 16 10Z"/>';

export const LOGO_SVG = `<svg class="logo" viewBox="0 0 32 32" aria-hidden="true">${LOGO_MARK}</svg>`;

/** Also used in the README as docs/logo.svg. */
export const FAVICON_SVG = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <style>
    path { fill: #1b1158; }
    .lid { fill: #ff4c0a; }
    @media (prefers-color-scheme:dark) {
      path { fill: #c3c0ff; }
      .lid { fill: #ff7842; }
    }
  </style>
  ${LOGO_MARK}
</svg>
`;

/** Favicon variant shown when a machine or the hub needs attention. */
export const FAVICON_WARN_SVG = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <style>
    path { fill: #1b1158; }
    .lid { fill: #ff4c0a; }
    .badge { fill: #d97706; }
    @media (prefers-color-scheme:dark) {
      path { fill: #c3c0ff; }
      .lid { fill: #ff7842; }
      .badge { fill: #f0c168; }
    }
  </style>
  <defs><mask id="w"><rect width="32" height="32" fill="#fff"/><circle cx="26.5" cy="26.5" r="6.2" fill="#000"/></mask></defs>
  <g mask="url(#w)">${LOGO_MARK}</g>
  <circle class="badge" cx="26.5" cy="26.5" r="4.5"/>
</svg>
`;

export const STYLE = `
:root {
  color-scheme: light dark;
  --page: light-dark(#f7f9fa, #121518);
  --ink: light-dark(#182026, #e4e9ec);
  --soft: light-dark(#56636d, #9ba8b1);
  --line: light-dark(#d6dde2, #2d343a);
  --act: light-dark(#0b57a4, #8fc1f5);
  --memory: light-dark(#b0186a, #ff8fc4);
  --doubt: light-dark(#7a4b00, #f0c168);
  --doubt-bg: light-dark(#fff3d6, #30260f);
  font: 16px/1.45 system-ui, sans-serif;
  -webkit-text-size-adjust: 100%;
}
* { box-sizing: border-box; }
body { margin: 0; background: var(--page); color: var(--ink); overflow-wrap: anywhere; }
h1, h2, p, ul { margin: 0; padding: 0; }
ul { list-style: none; }
main { max-width: 72rem; margin: 0 auto; padding: 0 1rem 3rem; }
.top { display: flex; align-items: center; gap: .75rem; padding: .9rem 0; }
.brand { display: flex; align-items: center; gap: .5rem; margin-right: auto; }
.logo { display: block; width: 1.75rem; height: 1.75rem; flex: none; fill: light-dark(#1b1158, #c3c0ff); }
.logo .lid { fill: light-dark(#ff4c0a, #ff7842); }
.top b { font-size: 1.05rem; line-height: 1; }
.top > span, .meta { color: var(--soft); font-size: .875rem; font-variant-numeric: tabular-nums; }
.refresh { color: var(--soft); text-decoration: none; border: 1px solid var(--line); border-radius: 5px; padding: .15rem .5rem; line-height: 1.35; }
.refresh:hover, .refresh:focus-visible { color: var(--ink); border-color: var(--soft); }
.refresh[aria-busy="true"] { opacity: .6; }
h1 { font-size: 1.6rem; line-height: 1.25; font-weight: 650; letter-spacing: -.012em; margin: .6rem 0 .45rem; text-wrap: balance; }
.summary { display: flex; flex-wrap: wrap; gap: .2rem 1.25rem; margin: 0 0 1.6rem; font-size: .9rem; color: var(--soft); font-variant-numeric: tabular-nums; }
.summary strong { color: var(--ink); font-weight: 600; }
.summary strong.careful { color: var(--doubt); }
h2 { font-size: 1.1rem; font-weight: 650; padding-bottom: .5rem; border-bottom: 2px solid var(--ink); }
.section-head { display: flex; justify-content: space-between; align-items: flex-end; gap: 1rem; padding-bottom: .5rem; border-bottom: 2px solid var(--ink); }
.section-head h2 { border-bottom: 0; padding-bottom: 0; }
.tabs { display: inline-flex; border: 1px solid var(--line); border-radius: 6px; overflow: hidden; flex: none; }
.tabs button { appearance: none; border: 0; background: transparent; color: var(--soft); font: inherit; font-size: .8125rem; font-weight: 600; padding: .2rem .65rem; cursor: pointer; }
.tabs button + button { border-left: 1px solid var(--line); }
.tabs button:hover { color: var(--ink); }
.tabs button[aria-selected="true"] { background: var(--ink); color: var(--page); }
section { margin-bottom: 2.25rem; }
code { font-family: ui-monospace, monospace; font-size: .9em; }
.careful, .need b { color: var(--doubt); }
.need a { color: inherit; text-decoration: none; }
.need a:hover, .need a:focus-visible { text-decoration: underline; }
.need, .past { padding: .7rem 0; border-bottom: 1px solid var(--line); }
.doubt { background: var(--doubt-bg); color: var(--doubt); border-radius: 8px; padding: .9rem 1rem; margin: .25rem 0 1.25rem; }
.doubt b { font-size: 1.05rem; }
.doubt a { color: inherit; }
.machine { border-bottom: 1px solid var(--line); padding: .8rem 0; display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); gap: .35rem 1.25rem; scroll-margin-top: 1rem; }
.machine.bad { box-shadow: inset 3px 0 0 var(--doubt); padding-left: .75rem; }
.machine:target { background: light-dark(#eef4fa, #182028); }
.name { grid-column: 1 / -1; display: flex; justify-content: space-between; gap: 1rem; align-items: baseline; }
.name b { font-weight: 650; }
.name .meta { text-align: right; }
.gone .name b { color: var(--soft); }
.wide, .checks { grid-column: 1 / -1; }
details.checks > summary { cursor: pointer; list-style: none; }
details.checks > summary::-webkit-details-marker { display: none; }
details.checks > summary::after { content: " ▸"; opacity: .65; }
details.checks[open] > summary::after { content: " ▾"; }
.check-list { margin-top: .5rem; padding-top: .45rem; border-top: 1px solid var(--line); display: grid; gap: .25rem; font-size: .875rem; }
.check-list li { display: grid; grid-template-columns: minmax(8rem, auto) 3rem minmax(0, 1fr); gap: .25rem .75rem; align-items: baseline; }
.check-list b { font-weight: 600; }
.wide .use + .use { margin-top: .35rem; }
.use { min-width: 0; }
.use .meta { display: flex; flex-wrap: wrap; justify-content: space-between; gap: 0 .5rem; }
.meter-row { display: flex; align-items: center; gap: .5rem; margin-top: .25rem; min-width: 0; }
.bar { display: block; flex: 1 1 0; width: 0; min-width: 0; height: .5rem; border-radius: 2px; background: var(--line); fill: var(--act); }
.bar.warn { fill: var(--doubt); }
.spark { display: block; width: 4rem; height: 1rem; flex: none; border-radius: 2px; background: light-dark(#eaf0f5, #1c242c); }
.spark .area { fill: var(--act); fill-opacity: .16; }
.spark .line { fill: none; stroke: var(--act); stroke-width: 1.5; stroke-linecap: round; stroke-linejoin: round; }
.spark.warn .area { fill: var(--doubt); }
.spark.warn .line { stroke: var(--doubt); }
.activity { display: grid; grid-template-columns: 11rem 11.5rem minmax(0, 1fr) 7.5rem; gap: 1rem; align-items: center; padding: .55rem 0; border-bottom: 1px solid var(--line); font-variant-numeric: tabular-nums; }
.activity .meta { display: block; }
.activity .avg { font-size: .875rem; }
.activity div > div > .meta { display: inline; }
.now > div { display: flex; justify-content: space-between; align-items: baseline; gap: .5rem; white-space: nowrap; }
.now .meta::before { content: ""; display: inline-block; width: .6rem; margin-right: .35rem; vertical-align: middle; }
.now .cpu .meta::before { height: .6rem; background: var(--act); opacity: .6; }
.now .memory .meta::before { height: 2px; background: var(--memory); }
.axis { position: relative; height: 1.4em; }
.axis span { position: absolute; top: 0; }
.axis span:nth-child(1) { left: 0; }
.axis span:nth-child(2) { left: 25%; transform: translateX(-50%); }
.axis span:nth-child(3) { left: 50%; transform: translateX(-50%); }
.axis span:nth-child(4) { left: 75%; transform: translateX(-50%); }
.plot {
  background:
    linear-gradient(var(--line), var(--line)) center / 100% 1px no-repeat,
    linear-gradient(90deg, transparent calc(25% - .5px), var(--line) calc(25% - .5px), var(--line) calc(25% + .5px), transparent calc(25% + .5px)),
    linear-gradient(90deg, transparent calc(50% - .5px), var(--line) calc(50% - .5px), var(--line) calc(50% + .5px), transparent calc(50% + .5px)),
    linear-gradient(90deg, transparent calc(75% - .5px), var(--line) calc(75% - .5px), var(--line) calc(75% + .5px), transparent calc(75% + .5px)),
    light-dark(#eaf0f5, #1c242c);
}
.plot svg, .plot span { display: block; width: 100%; height: 3.5rem; fill: var(--act); }
.plot svg:focus-visible { outline: 2px solid var(--ink); outline-offset: 2px; border-radius: 2px; }
.plot span { text-align: center; line-height: 3.5rem; background: var(--page); }
.plot rect:hover, .plot rect.active { fill: var(--ink); }
.plot rect.gap, .plot rect.step { fill: transparent; }
.plot rect.step:hover, .plot rect.step.active { fill: var(--ink); fill-opacity: .25; }
.plot .cpu { fill-opacity: .6; }
.plot .memory, .plot .halo { fill: none; stroke: var(--memory); stroke-width: 2; vector-effect: non-scaling-stroke; }
.plot .halo { stroke: var(--page); stroke-width: 4; }
.key { margin-top: .65rem; min-height: 1.45em; }
.key.live { color: var(--ink); }
.sr-only { position: fixed; left: 0; top: 0; width: 1px; height: 1px; padding: 0; margin: -1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; border: 0; }
@media (max-width: 48rem) {
  .activity { grid-template-columns: minmax(0, 1fr) 3.5rem 7.5rem; gap: .35rem .75rem; }
  .activity > :nth-child(2) { grid-column: 2 / -1; }
  .activity > :nth-child(3) { grid-column: 1 / 3; }
  .activity.meta { display: none; }
  .check-list li { grid-template-columns: minmax(0, 1fr) auto; }
  .check-list li > span:last-child { grid-column: 1 / -1; }
}
.old section, .old .summary { opacity: .55; }
@media (min-width: 60rem) {
  .machine { grid-template-columns: 13rem minmax(0, 1fr) minmax(0, 1fr) minmax(0, 1.5fr); gap: .35rem 2.5rem; align-items: start; }
  .name { grid-column: auto; display: block; }
  .name .meta { display: block; text-align: left; }
  .wide { grid-column: auto; }
  .gone .wide, .machine > p.wide { grid-column: 2 / -1; }
  .checks { grid-column: 2 / -1; }
}
`;

/**
 * Gets the page again every minute. If that fails, or the page was asleep, it says
 * how old it is, so that nobody takes an old "fine" for the present.
 */
export const SCRIPT = `
"use strict";
const OLD = 150_000;
// The script and styles that this page runs with. A refresh replaces only \`main\`.
const BUILD = document.querySelector("main").dataset.build;
let got = Date.now(), asked = got, busy = false, wanted = false, restoring = false, liveTimer = 0, chartTimer = 0, lastSpokenBar = null, metric = "usage";
const localDay = new Intl.DateTimeFormat("en-US", { year: "numeric", month: "numeric", day: "numeric" });
const localTime = new Intl.DateTimeFormat("en-US", { hour: "numeric", minute: "2-digit" });
const localDate = new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
const localZone = new Intl.DateTimeFormat("en-US", { timeZoneName: "short" });

function announce(text) {
  const live = document.querySelector("[data-live]");
  if (!live) return;
  clearTimeout(chartTimer);
  clearTimeout(liveTimer);
  live.textContent = "";
  if (text) liveTimer = setTimeout(() => { live.textContent = text; }, 0);
}

function announceChart(text) {
  clearTimeout(chartTimer);
  chartTimer = setTimeout(() => {
    if (document.activeElement?.closest?.(".plot svg")) announce(text);
  }, 120);
}

function formatLocal(at, now, fmt) {
  const sameDay = localDay.format(at) === localDay.format(now);
  const bare = (sameDay ? localTime : localDate).format(at);
  if (fmt === "bare") return bare;
  if (fmt === "when") return (sameDay ? "at " : "on ") + bare;
  const zone = localZone.formatToParts(at).find((p) => p.type === "timeZoneName")?.value ?? "";
  return localTime.format(at) + (zone ? " " + zone : "");
}

function localize(root) {
  const now = Number(root?.dataset?.now);
  if (!Number.isFinite(now)) return;
  for (const el of root.querySelectorAll("time[data-ts]")) {
    const at = Number(el.dataset.ts);
    if (Number.isFinite(at)) el.textContent = formatLocal(at, now, el.dataset.fmt);
  }
  for (const svg of root.querySelectorAll(".plot svg[data-first]")) {
    const first = Number(svg.dataset.first);
    if (!Number.isFinite(first)) continue;
    const rects = svg.querySelectorAll("rect");
    for (let i = 0; i < rects.length; i++) {
      const title = rects[i].querySelector("title");
      const tip = title?.textContent ?? "";
      const sep = tip.indexOf(" · ");
      if (title && sep > 0) {
        title.textContent = formatLocal(first + i * 15 * 60_000, now, "bare") + tip.slice(sep);
      }
    }
  }
  root.dataset.time = formatLocal(now, now, "time-zone");
}

function setIcon(href) {
  const icon = document.querySelector('link[rel="icon"]');
  if (icon && href && icon.getAttribute("href") !== href) icon.setAttribute("href", href);
}

function showMetric(next, root = document) {
  const buttons = [...root.querySelectorAll(".tabs button[data-metric]")];
  metric = buttons.some((b) => b.dataset.metric === next) ? next : "usage";
  for (const button of buttons) {
    button.setAttribute("aria-selected", String(button.dataset.metric === metric));
  }
  for (const panel of root.querySelectorAll("[data-panel]")) {
    panel.hidden = panel.dataset.panel !== metric;
  }
}

function showBar(rect, keepFocusIndex = false, speak = false) {
  const panel = rect.closest("[data-panel]");
  const readout = panel?.querySelector("[data-readout]");
  const svg = rect.closest("svg");
  const tip = rect.querySelector("title")?.textContent;
  if (!readout || !svg || !tip) return;
  const rects = [...svg.querySelectorAll("rect")];
  const index = rects.indexOf(rect);
  for (const prev of panel.querySelectorAll(".plot rect.active")) prev.classList.remove("active");
  rect.classList.add("active");
  if (keepFocusIndex) svg.dataset.focusIndex = String(index);
  const message = (svg.dataset.machine ? svg.dataset.machine + " · " : "") + tip;
  readout.textContent = message;
  readout.classList.add("live");
  if (speak) {
    lastSpokenBar = rect;
    announceChart(message);
  }
}

function resetReadout(panel) {
  if (!panel) return;
  const focused = document.activeElement?.closest?.(".plot svg");
  if (focused && panel.contains(focused)) {
    const rects = [...focused.querySelectorAll("rect")];
    const saved = Number(focused.dataset.focusIndex);
    const bar = Number.isInteger(saved) && saved >= 0 && saved < rects.length ? rects[saved] : null;
    if (bar) {
      showBar(bar, true);
      return;
    }
  }
  for (const prev of panel.querySelectorAll(".plot rect.active")) prev.classList.remove("active");
  const readout = panel.querySelector("[data-readout]");
  if (!readout) return;
  readout.textContent = readout.dataset.default ?? "";
  readout.classList.remove("live");
}

function focusIndex(svg) {
  const saved = Number(svg.dataset.focusIndex);
  const count = svg.querySelectorAll("rect").length;
  return Number.isInteger(saved) && saved >= 0 && saved < count ? saved : -1;
}

function captureFocus(main) {
  const active = document.activeElement;
  if (!active || !main.contains(active)) return null;
  if (active.matches(".plot svg")) {
    return {
      kind: "chart",
      panel: active.closest("[data-panel]")?.dataset.panel,
      machine: active.dataset.machine,
      index: focusIndex(active),
    };
  }
  if (active.matches("details.checks > summary")) {
    return { kind: "summary", machine: active.parentElement?.dataset.machine };
  }
  if (active.matches(".tabs button[data-metric]")) {
    return { kind: "tab", metric: active.dataset.metric };
  }
  if (active.matches(".refresh")) return { kind: "refresh" };
  if (active.matches("a[href]")) {
    return { kind: "link", href: active.getAttribute("href"), text: active.textContent };
  }
  return null;
}

function restoreFocus(main, saved) {
  if (!saved) return;
  let target = null;
  if (saved.kind === "chart") {
    const panel = [...main.querySelectorAll("[data-panel]")].find((el) => el.dataset.panel === saved.panel);
    target = [...(panel?.querySelectorAll(".plot svg") ?? [])].find((el) => el.dataset.machine === saved.machine) ?? null;
  } else if (saved.kind === "summary") {
    const details = [...main.querySelectorAll("details.checks")].find((el) => el.dataset.machine === saved.machine);
    target = details?.querySelector(":scope > summary") ?? null;
  } else if (saved.kind === "tab") {
    target = [...main.querySelectorAll(".tabs button[data-metric]")].find((el) => el.dataset.metric === saved.metric) ?? null;
  } else if (saved.kind === "refresh") {
    target = main.querySelector(".refresh");
  } else if (saved.kind === "link") {
    const links = [...main.querySelectorAll("a[href]")].filter((el) => el.getAttribute("href") === saved.href);
    target = links.find((el) => el.textContent === saved.text) ?? links[0] ?? null;
  }
  if (!target) return;
  if (saved.kind === "chart" && saved.index >= 0) {
    target.dataset.focusIndex = String(saved.index);
  }
  restoring = true;
  try {
    target.focus({ preventScroll: true });
    if (saved.kind === "chart" && saved.index >= 0) {
      const bar = target.querySelectorAll("rect")[saved.index];
      if (bar) showBar(bar, true);
    }
  } finally {
    restoring = false;
  }
}

function refreshFailed() {
  announce("Refresh failed");
  const button = document.querySelector(".refresh");
  if (!button) return;
  button.textContent = "Refresh failed";
  button.classList.add("careful");
  setTimeout(() => {
    if (button.isConnected && button.textContent === "Refresh failed") {
      button.textContent = "Refresh";
      button.classList.remove("careful");
    }
  }, 4_000);
}

function age() {
  const main = document.querySelector("main");
  if (Date.now() - got < OLD || main.classList.contains("old")) return;
  main.classList.add("old");
  const { time } = main.dataset;
  const box = document.createElement("div");
  box.className = "doubt";
  box.setAttribute("role", "status");
  const title = document.createElement("b");
  title.textContent = "This is from " + time + ", not from now";
  const text = document.createElement("p");
  const link = document.createElement("a");
  link.href = "/";
  link.textContent = "Load it again";
  text.append("The page can't get anything newer, but keeps trying. Maybe you are offline or have to sign in again. ", link, ".");
  box.append(title, text);
  main.querySelector(".top span").textContent = "From " + time;
  const head = main.querySelector("h1");
  head.textContent = "At " + time + ": " + head.textContent;
  head.before(box);
  document.title = "(?) entrepot";
  setIcon("/favicon.svg?state=warn");
}

async function load(manual = false) {
  if (manual) wanted = true;
  if (busy) return;
  busy = true;
  asked = Date.now();
  const button = document.querySelector(".refresh");
  if (button) button.setAttribute("aria-busy", "true");
  try {
    const answer = await fetch("/", { cache: "no-store", redirect: "manual", signal: AbortSignal.timeout(20_000) });
    if (wanted && answer.type === "opaqueredirect") {
      location.assign("/");
      return;
    }
    if (!answer.ok) {
      if (wanted) refreshFailed();
      return;
    }
    const page = new DOMParser().parseFromString(await answer.text(), "text/html");
    const main = page.querySelector("main[data-time]");
    if (!main) {
      if (wanted) refreshFailed();
      return;
    }
    // After a deploy, the new content needs its own script and styles.
    if (main.dataset.build !== BUILD) {
      location.reload();
      return;
    }
    const current = document.querySelector("main");
    const focus = captureFocus(current);
    const open = new Set(
      [...current.querySelectorAll("details.checks[open]")].map((el) => el.dataset.machine),
    );
    for (const el of main.querySelectorAll("details.checks")) {
      if (open.has(el.dataset.machine)) el.open = true;
    }
    showMetric(metric, main);
    localize(main);
    current.replaceWith(main);
    restoreFocus(main, focus);
    document.title = page.title;
    setIcon(page.querySelector('link[rel="icon"]')?.getAttribute("href"));
    // From before the request, since the answer is at least as old.
    got = asked;
  } catch {
    // It is tried again, and \`age\` says how old the page is.
    if (wanted) refreshFailed();
  } finally {
    busy = false;
    wanted = false;
    document.querySelector(".refresh")?.removeAttribute("aria-busy");
  }
}

function element(target) {
  return target instanceof Element ? target : target?.parentElement ?? null;
}

document.addEventListener("click", (event) => {
  const target = element(event.target);
  const tab = target?.closest(".tabs button[data-metric]");
  if (tab) {
    showMetric(tab.dataset.metric);
    return;
  }
  if (target?.closest(".refresh")) {
    event.preventDefault();
    load(true);
    return;
  }
  const rect = target?.closest(".plot rect");
  if (rect) {
    const focused = rect.closest("svg") === document.activeElement;
    showBar(rect, focused, focused && rect !== lastSpokenBar);
  }
});

document.addEventListener("pointerdown", (event) => {
  const rect = element(event.target)?.closest(".plot rect");
  const svg = rect?.closest("svg");
  if (rect && svg) {
    svg.dataset.focusIndex = String([...svg.querySelectorAll("rect")].indexOf(rect));
  }
});

document.addEventListener("pointerover", (event) => {
  const rect = element(event.target)?.closest(".plot rect");
  if (rect) showBar(rect);
});

document.addEventListener("pointerout", (event) => {
  const plot = element(event.target)?.closest(".plot");
  if (plot && !plot.contains(event.relatedTarget)) resetReadout(plot.closest("[data-panel]"));
});

document.addEventListener("focusin", (event) => {
  const svg = element(event.target)?.closest(".plot svg");
  if (!svg) return;
  const rects = [...svg.querySelectorAll("rect")];
  const saved = focusIndex(svg);
  const initial = (saved >= 0 ? rects[saved] : null) ?? rects.findLast((r) => !r.classList.contains("gap")) ?? rects.at(-1);
  if (initial) showBar(initial, true, !restoring);
});

document.addEventListener("focusout", (event) => {
  const svg = element(event.target)?.closest(".plot svg");
  if (svg && !svg.contains(event.relatedTarget)) {
    clearTimeout(chartTimer);
    lastSpokenBar = null;
    delete svg.dataset.focusIndex;
    resetReadout(svg.closest("[data-panel]"));
  }
});

document.addEventListener("keydown", (event) => {
  const target = element(event.target);
  const svg = target?.closest(".plot svg");
  if (
    svg &&
    !event.metaKey &&
    !event.ctrlKey &&
    !event.altKey &&
    !event.shiftKey &&
    ["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)
  ) {
    const rects = [...svg.querySelectorAll("rect")];
    if (rects.length === 0) return;
    event.preventDefault();
    const current = focusIndex(svg);
    const index =
      event.key === "Home"
        ? 0
        : event.key === "End"
          ? rects.length - 1
          : event.key === "ArrowLeft"
            ? current < 0 ? rects.length - 1 : Math.max(0, current - 1)
            : current < 0 ? 0 : Math.min(rects.length - 1, current + 1);
    showBar(rects[index], true, true);
    return;
  }
  if (event.repeat || event.key !== "r" || event.metaKey || event.ctrlKey || event.altKey) return;
  if (target?.closest("input, textarea, select, [contenteditable]")) return;
  load(true);
});

function tick() {
  age();
  if (!document.hidden && Date.now() - asked >= 60_000) load();
}
localize(document.querySelector("main"));
setInterval(tick, 5_000);
for (const event of ["visibilitychange", "pageshow", "online"]) addEventListener(event, tick);
`;

/** Changes with the script or the styles, so that an open page knows that it needs new ones. */
export const BUILD = [...(STYLE + SCRIPT)]
  .reduce((hash, char) => Math.imul(hash ^ (char.codePointAt(0) ?? 0), 0x01000193) >>> 0, 0x811c9dc5)
  .toString(16);
