import assert from "node:assert/strict";
import { test } from "node:test";
import { diskDelta, diskSparkline, growth, render } from "../src/page.ts";
import type { Check, Figures, State } from "../src/report.ts";
import { type Hub, look, receive } from "../src/rules.ts";
import { BUILD, SCRIPT } from "../src/static.ts";

const MINUTE = 60_000;
const DAY = 24 * 60 * MINUTE;
const NOON = Date.UTC(2026, 0, 7, 12);
const GIB = 2 ** 30;

const check = (name: string, state: State, text = "text"): Check => ({
  name,
  state,
  text,
  certain: false,
});
const fine = check("disk /", "ok");
const fail = check("disk /", "fail", "95% full");
const figures: Figures = {
  system: "linux",
  threads: 16,
  cpu: 12,
  memory: { available: 8 * GIB, total: 32 * GIB },
  disks: [{ path: "/", free: 100 * GIB, total: 400 * GIB, percent: 75 }],
};

class World {
  hub: Hub = { machines: new Map() };
  now = NOON;
  machines = new Map([
    ["oak", "home"],
    ["elm", "home"],
    ["ash", "north"],
  ]);
  unsent = false;

  minutes(count: number, checks: Record<string, Check[]>): this {
    for (let i = 0; i < count; i++) {
      this.now += MINUTE;
      for (const [name, list] of Object.entries(checks)) {
        const report = { at: this.now, up: 1e6, version: "1", checks: list, figures };
        assert.equal(receive(this.hub, name, report, this.now), undefined);
      }
      look(this.hub, this.machines, this.now, "UTC")?.sent(this.hub);
    }
    return this;
  }

  get page(): string {
    const { hub: state, now, machines, unsent } = this;
    return render({ state, now, machines, unsent, nonce: "nonce", timeZone: "UTC" });
  }

  get headline(): string {
    return /<h1>(.*?)<\/h1>/.exec(this.page)?.[1] ?? "";
  }
}

const all = { oak: [fine], elm: [fine], ash: [fine] };
const good = () => new World().minutes(10, all);

test("it is fine only if every machine reported lately", () => {
  assert.equal(good().headline, "Everything is fine");
  const world = good();
  world.now += 2 * MINUTE;
  assert.notEqual(world.headline, "Everything is fine");

  const late = good().minutes(2, { oak: [fine], elm: [fine] });
  assert.equal(late.headline, "ash is late");
  assert.match(late.page, /No mail yet/);
  late.minutes(3, { oak: [fine], elm: [fine] });
  assert.equal(late.headline, "ash is silent");
  assert.match(late.page, /Mailed <time [^>]*>at 12:15/);
  assert.match(late.page, /It was fine then/);

  const never = good();
  never.machines.set("yew", "");
  assert.equal(never.headline, "yew has never reported");
  assert.match(never.page, /<p class="careful">Never reported/);
});

test("a hub that knows nothing doesn't say that all is fine", () => {
  const world = new World();
  assert.equal(world.headline, "3 things are wrong");
  world.machines.clear();
  assert.equal(world.headline, "No machine yet");
});

test("a failure that has to last shows at once, and not later if it didn't", () => {
  const pull = (state: State) => ({
    ...all,
    oak: [{ ...check("failed services", state, "failed: pull.service"), wait: 45 }],
  });
  const world = good().minutes(30, pull("fail"));
  assert.equal(world.headline, "oak, failed services: failing");
  assert.match(world.page, /No mail yet, only if it goes on for 45 minutes/);
  world.minutes(90, pull("ok"));
  assert.equal(world.headline, "Everything is fine");
  assert.doesNotMatch(world.page, /<h2>Earlier/);
});

test("a failure shows at once, before its mail", () => {
  const world = good().minutes(1, { ...all, oak: [fail] });
  assert.equal(world.headline, "oak, disk /: failing");
  assert.match(world.page, /New, so there was no mail yet/);
  world.minutes(1, { ...all, oak: [fail] });
  assert.match(world.page, /Since <time [^>]*>12:12 PM<\/time>\. Mailed <time [^>]*>at 12:12 PM<\/time>/);
  world.minutes(1, all);
  assert.equal(world.headline, "oak, disk /: fine again");
  world.minutes(10, all);
  assert.equal(world.headline, "Everything is fine");
  assert.match(world.page, /<h2>Earlier<\/h2>.*oak, disk \/: 95% full/s);
});

test("a home that is offline is one thing", () => {
  const world = good().minutes(10, { ash: [fine] });
  assert.equal(world.headline, "No machine answers (home)");
  assert.match(world.page, /They stopped together, so it is probably the network/);
  assert.equal(world.page.match(/<p class="careful">Silent/g)?.length, 2);
  world.minutes(10, {});
  assert.equal(world.headline, "No machine answers");
  assert.match(world.page, /at different times/);
});

test("what a silent machine reported last doesn't look like the present", () => {
  const world = good().minutes(3, { ...all, oak: [fail] }).minutes(10, { elm: [fine], ash: [fine] });
  assert.equal(world.headline, "2 things are wrong on oak");
  assert.match(world.page, /In its last report\. Since/);
  assert.match(world.page, /Not fine then: disk \//);
});

test("a hub that sends no mails says so", () => {
  const world = good();
  world.unsent = true;
  assert.equal(world.headline, "The machines are fine, but the hub isn&#39;t");
  assert.match(world.page, /The last mail didn&#39;t go out/);
  world.unsent = false;
  world.hub.looked = world.now - 5 * MINUTE;
  assert.match(world.page, /No mails are sent/);
});

test("nothing in a report becomes a part of the page", () => {
  const evil = `<script>alert("1")</script>'`;
  const world = new World();
  const bad = [check(evil, "fail", evil)];
  const report = {
    at: world.now,
    up: 1e6,
    version: evil,
    checks: bad,
    figures: { ...figures, system: evil, disks: [{ path: evil, free: 1, total: 2, percent: 50 }] },
  };
  assert.equal(receive(world.hub, "oak", report, world.now), undefined);
  // Versions are only shown if they differ.
  assert.equal(receive(world.hub, "elm", { ...report, version: "1", checks: [fine], figures }, world.now), undefined);
  const hostile = world.page;
  assert.equal(hostile.match(/<script/g)?.length, 1);
  // Its version, its system, its disk, and its check with the text.
  assert.ok((hostile.match(/alert\(&#34;1&#34;\)/g)?.length ?? 0) >= 5);
  world.minutes(2, { oak: bad }).minutes(10, all);
  assert.match(world.page, /alert\(&#34;1&#34;\)/);
  world.minutes(2, { oak: bad });
  assert.equal(world.page.match(/<script/g)?.length, 1);
});

test("a machine whose entrepot sends no numbers has a row", () => {
  const world = good();
  world.now += MINUTE;
  for (const name of world.machines.keys()) {
    receive(world.hub, name, { at: world.now, up: 1e6, version: "0.2.0", checks: [fine] }, world.now);
  }
  assert.match(world.page, /This version of entrepot sends no numbers/);
  assert.equal(world.headline, "Everything is fine");
});

test("how long until a disk is full", () => {
  const disk = (free: number) => ({ path: "/", free, total: 100, percent: 100 - free });
  const before = [{ at: NOON - 2 * DAY, used: 60 }];
  assert.equal(growth(disk(20), before, NOON), ", full in 2 days");
  assert.equal(growth(disk(10), before, NOON), ", full in 16 hours");
  assert.equal(growth(disk(40), before, NOON), ", steady");
  assert.equal(growth(disk(60), before, NOON), ", steady");
  assert.equal(growth(disk(20), [{ at: NOON - DAY / 2, used: 60 }], NOON), "");
  assert.equal(growth(disk(20), [], NOON), "");
});

test("CPU history keeps idle minutes and skips missing ones, even after silence", () => {
  const world = new World();
  world.machines = new Map([["oak", ""]]);
  function report(cpu?: number) {
    const at = world.now;
    return receive(world.hub, "oak", {
      at, up: 1e6, version: "1", checks: [fine], figures: { ...figures, cpu },
    }, at);
  }
  assert.equal(report(0), undefined);
  assert.ok(report(99));
  world.now += MINUTE;
  report(20);
  world.now += 30 * MINUTE;
  report(100);
  const cpuOf = () => /<div id="panel-usage"[^>]*>.*?<\/section>/s.exec(world.page)?.[0] ?? "";
  const cpuPanel = cpuOf();
  assert.match(cpuPanel, /role="group" tabindex="0" aria-label="oak CPU and memory by quarter hour"/);
  assert.equal(cpuPanel.match(/role="img"/g)?.length, 96);
  assert.equal(cpuPanel.match(/· No samples/g)?.length, 94);
  assert.match(cpuPanel, /CPU 10% · Memory 75% · 2\/15 min/);
  assert.match(cpuPanel, /CPU 100% · Memory 75% · 1\/15 min/);
  assert.match(cpuPanel, /CPU 40% <span class="meta">peak 100%<.*&#60;1% seen/);
  assert.equal(cpuPanel.match(/CPU \d+% ·/g)?.length, 2);
  world.now += 2 * MINUTE;
  assert.match(cpuOf(), />Stale</);
  assert.doesNotMatch(cpuOf(), /<strong>100%</);
  world.now += 3 * MINUTE;
  assert.match(cpuOf(), /CPU 100% ·/);
  report();
  // Memory goes on where CPU is missing, and the page says which one is.
  assert.match(cpuOf(), /<span class="meta">CPU<\/span><strong>—<\/strong>/);
  assert.match(cpuOf(), /CPU 100% · Memory 75% · 1\/15 min CPU, 2\/15 min memory/);
  world.now += 2 * MINUTE;
  assert.match(world.page, /<span>CPU<\/span><span>not known<\/span>/);
  assert.match(cpuOf(), />Stale</);
  assert.match(cpuOf(), /CPU 100% ·/);
  world.now += DAY;
  assert.match(cpuOf(), /No samples/);
  report(0);
  assert.match(cpuOf(), /CPU 0% · Memory 75% · 1\/15 min/);
  assert.equal(cpuOf().match(/CPU \d+% ·/g)?.length, 1);
});

test("the page shows fleet summary, memory history, uptime, reboots, disk delta, check details, and triage order", () => {
  const world = good();
  // Healthy page: fleet summary, normal favicon, uptime, memory panel, and expandable check details.
  const healthy = world.page;
  assert.match(healthy, /<link rel="icon" href="\/favicon\.svg" type="image\/svg\+xml">/);
  assert.match(healthy, /<strong>3 of 3<\/strong> fine/);
  assert.match(healthy, /<strong>12%<\/strong> CPU across 48 threads/);
  assert.match(healthy, /<strong>72 GiB<\/strong> of 96 GiB RAM/);
  assert.match(healthy, /up 12 days/);
  // One chart has both, without tabs, and the current values come after it.
  assert.doesNotMatch(healthy, /role="tab/);
  assert.match(healthy, /<div id="panel-usage" data-panel="usage">/);
  assert.match(healthy, /CPU 12% · Memory 75% ·/);
  assert.match(
    healthy,
    /<path class="cpu" d="M[^"]+"\/>.*?<path class="memory" d="M[^"]+"\/>.*?<\/svg><\/div>\n<div class="now"><div class="cpu"><span class="meta">CPU<\/span><strong>12%<\/strong><\/div>\n<div class="memory"><span class="meta">Memory<\/span><strong>75%</,
  );
  assert.doesNotMatch(healthy, />Load</);
  assert.match(healthy, /<details class="checks" data-machine="oak">/);
  assert.match(healthy, /<p class="sr-only" role="status" aria-live="polite" aria-atomic="true" data-live><\/p>/);
  assert.match(healthy, /<ul class="check-list"><li><b>disk \/<\/b><span class="meta">ok<\/span><span class="meta">text<\/span><\/li><\/ul>/);

  // Reboot detection: uptime drops on elm -> highlights recent restart.
  world.now += MINUTE;
  assert.equal(
    receive(world.hub, "elm", { at: world.now, up: 300, version: "1", checks: [fine], figures }, world.now),
    undefined,
  );
  assert.match(world.page, /restarted 5 minutes ago/);

  // Degraded page: warning favicon, problem-first ordering in Machines, and Needs-you link to machine anchor.
  world.minutes(1, { ...all, ash: [fail] });
  const degraded = world.page;
  assert.match(degraded, /<link rel="icon" href="\/favicon\.svg\?state=warn" type="image\/svg\+xml">/);
  assert.match(degraded, /<strong class="careful">2 of 3<\/strong> fine/);
  assert.match(degraded, /<li class="need"><b><a href="#m-2">ash, disk \/: failing<\/a><\/b>/);
  const machinesSection = /<h2>Machines<\/h2><ul>(.*?)<\/ul><\/section>/s.exec(degraded)?.[1] ?? "";
  assert.ok(machinesSection.indexOf('id="m-2"') >= 0);
  assert.ok(machinesSection.indexOf('id="m-0"') >= 0);
  assert.ok(machinesSection.indexOf('id="m-2"') < machinesSection.indexOf('id="m-0"'));
  assert.match(machinesSection, /<li id="m-2" class="machine bad">/);

  // Check recovery keeps warning accent and summary count aligned until the 5m recovery clears.
  world.minutes(1, { ...all, ash: [fail] });
  world.minutes(1, all);
  const recovering = world.page;
  assert.equal(world.headline, "ash, disk /: fine again");
  assert.match(recovering, /<strong class="careful">2 of 3<\/strong> fine/);
  assert.match(recovering, /<li id="m-2" class="machine bad">/);

  // Silence recovery does not disagree with the "Everything is fine" headline.
  const silent = good().minutes(6, { oak: [fine], elm: [fine] });
  assert.equal(silent.headline, "ash is silent");
  silent.minutes(1, all);
  assert.equal(silent.headline, "Everything is fine");
  assert.match(silent.page, /<strong>3 of 3<\/strong> fine/);
  assert.doesNotMatch(silent.page, /class="machine bad"/);

  // Load average, worker jobs, and timezone label.
  const busy = good();
  busy.now += MINUTE;
  assert.equal(
    receive(
      busy.hub,
      "oak",
      {
        at: busy.now,
        up: 1e6,
        version: "1",
        checks: [fine],
        figures: { ...figures, load: [18.5, 12.25], jobs: { running: 2, queued: 1, slots: 4 } },
      },
      busy.now,
    ),
    undefined,
  );
  const busyPage = busy.page;
  assert.doesNotMatch(good().page, /id="tab-jobs"/);
  assert.match(busyPage, /At <time data-ts="\d+" data-fmt="time-zone">12:11 PM UTC<\/time>/);
  assert.match(busyPage, /<strong>2\/4<\/strong> jobs \(<strong class="careful">1 queued<\/strong>\)/);
  assert.match(busyPage, /2\/4 jobs, 1 queued/);
  assert.match(busyPage, /<span class="careful">12% · load 18\.50, 12\.25<\/span>/);
  assert.match(busyPage, /<span class="meta">Load<\/span><strong class="careful">18\.50<\/strong>/);
  assert.match(busyPage, /id="tab-usage" role="tab" aria-selected="true" aria-controls="panel-usage"/);
  assert.match(busyPage, /id="panel-usage" role="tabpanel" aria-labelledby="tab-usage"/);
  assert.match(busyPage, /id="tab-jobs" role="tab" aria-selected="false" aria-controls="panel-jobs" data-metric="jobs"/);
  assert.match(busyPage, /id="panel-jobs" role="tabpanel" aria-labelledby="tab-jobs" data-panel="jobs" hidden/);
  assert.match(busyPage, /aria-label="oak Jobs by quarter hour"/);
  assert.match(busyPage, /4 slots · 1 queued/);
  assert.match(busyPage, /3 jobs · 1\/15 min/);
  // Fractional average + max shown when jobs vary inside a 15-minute bar.
  busy.now += MINUTE;
  assert.equal(
    receive(
      busy.hub,
      "oak",
      {
        at: busy.now,
        up: 1e6,
        version: "1",
        checks: [fine],
        figures: { ...figures, jobs: { running: 0, queued: 0, slots: 4 } },
      },
      busy.now,
    ),
    undefined,
  );
  assert.match(busy.page, /1\.5 avg \(max 3\) jobs · 2\/15 min/);
  assert.match(busy.page, /peak 3/);
  // Late report marks current jobs as Stale in the Jobs panel.
  busy.now += 2 * MINUTE;
  const jobsPanelHtml = /<div id="panel-jobs"[^>]*>.*?<\/div>\n<\/section>/s.exec(busy.page)?.[0] ?? "";
  assert.match(jobsPanelHtml, />Stale</);

  // Stale load is hidden even when CPU is undefined.
  const noCpuLoad = new World();
  noCpuLoad.machines = new Map([["oak", ""]]);
  assert.equal(
    receive(
      noCpuLoad.hub,
      "oak",
      {
        at: noCpuLoad.now,
        up: 1e6,
        version: "1",
        checks: [fine],
        figures: { ...figures, cpu: undefined, load: [18.5, 12.25] },
      },
      noCpuLoad.now,
    ),
    undefined,
  );
  assert.match(noCpuLoad.page, /<span class="careful">not known · load 18\.50, 12\.25<\/span>/);
  noCpuLoad.now += 2 * MINUTE;
  assert.match(noCpuLoad.page, /<span>CPU<\/span><span>not known<\/span>/);
  assert.doesNotMatch(noCpuLoad.page, /load 18\.50/);
});

test("disk delta surfaces slow growth over days", () => {
  const disk = (free: number) => ({ path: "/", free, total: 1000 * GIB, percent: Math.round((1000 - free / GIB) / 10) });
  assert.equal(diskDelta(disk(880 * GIB), [{ at: NOON - 7 * DAY, used: 100 * GIB }], NOON), ", +20 GiB / 7d");
  assert.equal(diskDelta(disk(920 * GIB), [{ at: NOON - 3 * DAY, used: 100 * GIB }], NOON), ", −20 GiB / 3d");
  assert.equal(diskDelta(disk(900 * GIB), [{ at: NOON - 7 * DAY, used: 100 * GIB }], NOON), "");
  assert.equal(diskDelta(disk(880 * GIB), [{ at: NOON - DAY / 2, used: 100 * GIB }], NOON), "");
});

test("disk sparkline renders 7-day shape once at least two samples exist", () => {
  const disk = { path: "/", free: 700 * GIB, total: 1000 * GIB, percent: 30 };
  // Fewer than two recent samples -> no sparkline.
  assert.equal(diskSparkline(disk, [], NOON).text, "");
  assert.equal(diskSparkline(disk, [{ at: NOON - DAY, used: 280 * GIB }], NOON).text, "");
  assert.equal(
    diskSparkline(disk, [{ at: NOON - 8 * DAY, used: 200 * GIB }, { at: NOON - DAY, used: 280 * GIB }], NOON).text,
    "",
  );
  // Zero total disk -> no sparkline.
  assert.equal(
    diskSparkline({ path: "/", free: 0, total: 0, percent: 0 }, [{ at: NOON - 2 * DAY, used: 1 }, { at: NOON, used: 2 }], NOON).text,
    "",
  );
  // Spike and recovery includes range in title and warn class when careful.
  const spike = diskSparkline(
    disk,
    [
      { at: NOON - 7 * DAY, used: 280 * GIB },
      { at: NOON - 3 * DAY, used: 650 * GIB },
      { at: NOON - DAY, used: 300 * GIB },
    ],
    NOON,
    true,
  ).text;
  assert.match(spike, /<svg class="spark warn" viewBox="0 0 64 16" role="img"/);
  assert.match(spike, /7-day used space: 280 GiB to 300 GiB \(range 280 GiB–650 GiB\)/);
  assert.match(spike, /<polygon class="area" points="0\.0,16 /);
  assert.match(spike, /<polyline class="line" points="0\.0,/);
  // Appends live reading when newer than last 6h sample.
  const live = diskSparkline(
    { path: "/", free: 600 * GIB, total: 1000 * GIB, percent: 40 },
    [
      { at: NOON - 2 * DAY, used: 200 * GIB },
      { at: NOON - 6 * 60 * MINUTE, used: 250 * GIB },
    ],
    NOON,
  ).text;
  assert.match(live, /7-day used space: 200 GiB to 400 GiB/);
  assert.match(live, /64\.0,2\.0"/);

  // Rendered page includes sparkline once a machine has multiple 6h disk samples.
  const world = new World();
  world.machines = new Map([["oak", ""]]);
  world.minutes(1, { oak: [fine] });
  assert.doesNotMatch(world.page, /class="spark/);
  world.now += 6 * 60 * MINUTE;
  world.minutes(1, { oak: [fine] });
  assert.match(world.page, /class="spark" viewBox="0 0 64 16"/);
});

test("the page includes the logo and favicon without breaking the timestamp hook", () => {
  const html = good().page;
  assert.match(html, /<link rel="icon" href="\/favicon\.svg" type="image\/svg\+xml">/);
  assert.match(html, /<div class="top"><div class="brand"><svg class="logo" viewBox="0 0 32 32" aria-hidden="true">.*<\/svg><b>entrepot<\/b><\/div><span>At /);
  const brand = /<div class="brand">(.*?)<\/div>/s.exec(html)?.[1] ?? "";
  assert.doesNotMatch(brand, /<span/);
  // Keep meter SVG bars from inflating grid tracks to 100x their height (800px).
  assert.match(html, /\.bar\s*\{[^}]*flex:\s*1 1 0;\s*width:\s*0;/);
});

test("an open page can tell that it needs a new script and new styles", () => {
  assert.match(BUILD, /^[0-9a-f]+$/);
  assert.match(good().page, new RegExp(`<main [^>]*data-build="${BUILD}">`));
  assert.match(SCRIPT, /main\.dataset\.build !== BUILD\) \{\s+location\.reload\(\)/);
});

test("CPU history stays bounded and drops the oldest minute", () => {
  const world = new World().minutes(1441, { oak: [fine] });
  const history = world.hub.machines.get("oak")?.cpuHistory;
  assert.equal(history?.samples.byteLength, 1440);
  assert.equal(world.page.match(/CPU 12% · Memory 75% · 15\/15 min/g)?.length, 96);
  assert.match(world.page, /100% seen/);
  world.now += MINUTE;
  assert.match(world.page, /99% seen/);
});
