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

export const STYLE = `
:root {
  color-scheme: light dark;
  --page: light-dark(#f7f9fa, #121518);
  --ink: light-dark(#182026, #e4e9ec);
  --soft: light-dark(#56636d, #9ba8b1);
  --line: light-dark(#d6dde2, #2d343a);
  --act: light-dark(#0b57a4, #8fc1f5);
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
.top { display: flex; justify-content: space-between; align-items: center; gap: 1rem; padding: .9rem 0; }
.brand { display: flex; align-items: center; gap: .5rem; }
.logo { display: block; width: 1.75rem; height: 1.75rem; flex: none; fill: light-dark(#1b1158, #c3c0ff); }
.logo .lid { fill: light-dark(#ff4c0a, #ff7842); }
.top b { font-size: 1.05rem; line-height: 1; }
.top > span, .meta { color: var(--soft); font-size: .875rem; font-variant-numeric: tabular-nums; }
h1 { font-size: 1.6rem; line-height: 1.25; font-weight: 650; letter-spacing: -.012em; margin: .6rem 0 1.6rem; text-wrap: balance; }
h2 { font-size: 1.1rem; font-weight: 650; padding-bottom: .5rem; border-bottom: 2px solid var(--ink); }
section { margin-bottom: 2.25rem; }
code { font-family: ui-monospace, monospace; font-size: .9em; }
.careful, .need b { color: var(--doubt); }
.need, .past { padding: .7rem 0; border-bottom: 1px solid var(--line); }
.doubt { background: var(--doubt-bg); color: var(--doubt); border-radius: 8px; padding: .9rem 1rem; margin: .25rem 0 1.25rem; }
.doubt b { font-size: 1.05rem; }
.doubt a { color: inherit; }
.machine { border-bottom: 1px solid var(--line); padding: .8rem 0; display: grid; grid-template-columns: 1fr 1fr; gap: .35rem 1.25rem; }
.name { grid-column: 1 / -1; display: flex; justify-content: space-between; gap: 1rem; align-items: baseline; }
.name b { font-weight: 650; }
.name .meta { text-align: right; }
.gone .name b { color: var(--soft); }
.wide, .checks { grid-column: 1 / -1; }
.wide .use + .use { margin-top: .35rem; }
.use .meta { display: flex; justify-content: space-between; gap: .5rem; }
.bar { display: block; width: 100%; height: .5rem; border-radius: 2px; background: var(--line); margin-top: .25rem; fill: var(--act); }
.bar.warn { fill: var(--doubt); }
.activity { display: grid; grid-template-columns: 13rem 5rem 7rem minmax(0, 1fr); gap: 1rem; align-items: center; padding: .55rem 0; border-bottom: 1px solid var(--line); font-variant-numeric: tabular-nums; }
.activity .meta { display: block; }
.axis { display: flex; justify-content: space-between; }
.plot { background: linear-gradient(var(--line), var(--line)) center / 100% 1px no-repeat, light-dark(#eaf0f5, #1c242c); }
.plot svg, .plot span { display: block; width: 100%; height: 2.75rem; fill: var(--act); }
.plot span { text-align: center; line-height: 2.75rem; background: var(--page); }
.plot rect:hover { fill: var(--ink); }
.plot rect.gap { fill: transparent; }
.key { margin-top: .65rem; }
@media (max-width: 48rem) {
  .activity { grid-template-columns: minmax(0, 1fr) 4rem 5rem; gap: .35rem; }
  .plot { grid-column: 1 / -1; }
  .activity .axis { display: none; }
}
.old section { opacity: .55; }
@media (min-width: 60rem) {
  .machine { grid-template-columns: 13rem 1fr 1fr 1.5fr; gap: .35rem 2.5rem; align-items: start; }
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
let got = Date.now(), asked = got, busy = false;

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
}

async function load() {
  if (busy) return;
  busy = true;
  asked = Date.now();
  try {
    const answer = await fetch("/", { cache: "no-store", redirect: "manual", signal: AbortSignal.timeout(20_000) });
    if (!answer.ok) return;
    const page = new DOMParser().parseFromString(await answer.text(), "text/html");
    const main = page.querySelector("main[data-time]");
    if (!main) return;
    document.querySelector("main").replaceWith(main);
    document.title = page.title;
    // From before the request, since the answer is at least as old.
    got = asked;
  } catch {
    // It is tried again, and \`age\` says how old the page is.
  } finally {
    busy = false;
  }
}

function tick() {
  age();
  if (!document.hidden && Date.now() - asked >= 60_000) load();
}
setInterval(tick, 5_000);
for (const event of ["visibilitychange", "pageshow", "online"]) addEventListener(event, tick);
`;
