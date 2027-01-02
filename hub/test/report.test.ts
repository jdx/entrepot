import assert from "node:assert/strict";
import { test } from "node:test";
import { handle, type Receiver } from "../src/handler.ts";
import { parse, plain } from "../src/report.ts";
// Made by the real program. A test there checks the same file.
import example from "./example.json" with { type: "json" };

const machines = { oak: { key: example.key }, elm: { key: example.key } };
const login = { wanted: "tag", passed: undefined };

async function send(body: string, headers: Record<string, string> = {}) {
  const reports: string[] = [];
  const receiver: Receiver = {
    async report(machine) {
      reports.push(machine);
      return undefined;
    },
    works: async () => true,
    fleet: async () => ({}),
    page: async () => "the page",
  };
  const request = new Request("https://report.example.com/report", {
    method: "POST",
    headers: {
      "Entrepot-Machine": "oak",
      "Entrepot-Signature": example.signature,
      ...headers,
    },
    body,
  });
  const { status } = await handle(request, machines, () => receiver, login);
  return { status, reports };
}

test("a report of the real program is understood", async () => {
  assert.deepEqual(await send(example.body), { status: 200, reports: ["oak"] });
  const report = parse(example.body, "oak");
  assert.ok(typeof report === "object");
  assert.deepEqual(
    report.checks.map(({ name, state }) => [name, state]),
    [
      ["memory", "ok"],
      ["disk /", "warn"],
    ],
  );
  assert.deepEqual(report.checks.map(({ wait }) => wait), [5, undefined]);
});

test("whatever isn't signed by the machine is refused", async () => {
  const refused = { status: 401, reports: [] };
  assert.deepEqual(await send(example.body.replace("warn", "fail")), refused);
  assert.deepEqual(await send(example.body, { "Entrepot-Machine": "ash" }), refused);
  assert.deepEqual(await send(example.body, { "Entrepot-Machine": "constructor" }), refused);
  assert.deepEqual(await send(example.body, { "Entrepot-Signature": "" }), refused);
  assert.deepEqual(await send(example.body, { "Entrepot-Signature": "?" }), refused);
  assert.deepEqual(await send(example.body, { "Entrepot-Signature": "AAAA" }), refused);
  assert.equal((await send("x".repeat(70_000))).status, 413);
});

test("anybody can ask whether it works", async () => {
  const ask = async (path: string, works: boolean, method = "GET") => {
    const receiver: Receiver = {
      report: async () => undefined,
      works: async () => works,
      fleet: async () => ({}),
      page: async () => "the page",
    };
    const request = new Request(`https://report.example.com${path}`, { method });
    return (await handle(request, machines, () => receiver, login)).status;
  };
  assert.equal(await ask("/health", true), 200);
  assert.equal(await ask("/health", false), 503);
  assert.equal(await ask("/health", true, "POST"), 405);
  assert.equal(await ask("/other", true), 404);
});

test("only somebody who signed in gets the page", async () => {
  const receiver: Receiver = {
    report: async () => undefined,
    works: async () => true,
    fleet: async () => ({}),
    page: async (nonce) => `the page ${nonce}`,
  };
  const ask = (wanted?: string, passed?: string, method = "GET") =>
    handle(new Request("https://report.example.com/", { method }), machines, () => receiver, { wanted, passed });
  for (const [wanted, passed] of [
    [undefined, undefined],
    ["", ""],
    [undefined, "tag"],
    ["tag", undefined],
    ["tag", "other"],
  ]) {
    const answer = await ask(wanted, passed);
    assert.equal(answer.status, 403);
    assert.doesNotMatch(await answer.text(), /the page \S{8}/);
  }
  assert.equal((await ask("tag", "tag", "POST")).status, 405);
  const answer = await ask("tag", "tag");
  assert.equal(answer.status, 200);
  assert.equal(answer.headers.get("Cache-Control"), "no-store");
  const nonce = (await answer.text()).replace("the page ", "");
  const csp = answer.headers.get("Content-Security-Policy") ?? "";
  assert.ok(csp.includes(`script-src 'nonce-${nonce}'`));
  assert.ok(csp.includes("img-src 'self'"));
  receiver.page = async () => {
    throw new Error("no");
  };
  assert.equal((await ask("tag", "tag")).status, 500);
});

test("the favicon requires Access login and serves an adaptive SVG safely", async () => {
  const receiver: Receiver = {
    report: async () => undefined,
    works: async () => true,
    fleet: async () => ({}),
    page: async () => "the page",
  };
  const ask = (wanted?: string, passed?: string, method = "GET") =>
    handle(new Request("https://report.example.com/favicon.svg", { method }), machines, () => receiver, {
      wanted,
      passed,
    });
  for (const [wanted, passed] of [
    [undefined, undefined],
    ["", ""],
    [undefined, "tag"],
    ["tag", undefined],
    ["tag", "other"],
  ]) {
    assert.equal((await ask(wanted, passed)).status, 403);
  }
  assert.equal((await ask("tag", "tag", "POST")).status, 405);
  const answer = await ask("tag", "tag");
  assert.equal(answer.status, 200);
  assert.equal(answer.headers.get("Content-Type"), "image/svg+xml; charset=utf-8");
  assert.equal(answer.headers.get("Cache-Control"), "private, max-age=86400");
  assert.equal(answer.headers.get("Referrer-Policy"), "no-referrer");
  assert.equal(answer.headers.get("X-Content-Type-Options"), "nosniff");
  assert.equal(
    answer.headers.get("Content-Security-Policy"),
    "default-src 'none'; style-src 'unsafe-inline'; sandbox",
  );
  const body = await answer.text();
  assert.match(body, /^<svg xmlns="http:\/\/www\.w3\.org\/2000\/svg" viewBox="0 0 32 32">/);
  assert.match(body, /prefers-color-scheme:dark/);
  assert.doesNotMatch(body, /<script/i);
  assert.doesNotMatch(body, /<circle/);

  const warn = await handle(
    new Request("https://report.example.com/favicon.svg?state=warn"),
    machines,
    () => receiver,
    { wanted: "tag", passed: "tag" },
  );
  assert.equal(warn.status, 200);
  assert.equal(warn.headers.get("Content-Type"), "image/svg+xml; charset=utf-8");
  assert.match(await warn.text(), /<circle class="badge"/);
});

test("numbers are optional, but not broken ones", () => {
  const good = JSON.parse(example.body);
  const of = (figures: unknown) => {
    const report = parse(JSON.stringify({ ...good, figures }), "oak");
    assert.ok(typeof report === "object");
    return report.figures;
  };
  const { figures } = good;
  assert.deepEqual(of(figures), figures);
  assert.deepEqual(
    of({ ...figures, load: [1.5, 0.75], jobs: { running: 2, queued: 1, slots: 4, oldest_wait_s: 23 } }),
    { ...figures, load: [1.5, 0.75], jobs: { running: 2, queued: 1, slots: 4, oldest_wait_s: 23 } },
  );
  const largeDisk = { ...figures.disks[0], free: 2 ** 53, total: 2 ** 54 };
  assert.deepEqual(of({ ...figures, disks: [largeDisk] }), { ...figures, disks: [largeDisk] });
  assert.equal(of(undefined), undefined);
  assert.deepEqual(of({ ...figures, cpu: null, memory: null }), {
    system: figures.system,
    threads: figures.threads,
    disks: figures.disks,
  });
  const disk = figures.disks[0];
  for (const bad of [
    null,
    [],
    "x",
    { ...figures, cpu: 101 },
    { ...figures, cpu: "1" },
    { ...figures, load: [1] },
    { ...figures, load: [-1, 0] },
    { ...figures, load: ["1", 0] },
    { ...figures, jobs: { running: 1, queued: 0, oldest_wait_s: 3 } },
    { ...figures, jobs: { running: -1, queued: 0 } },
    { ...figures, jobs: { running: 1.5, queued: 0 } },
    { ...figures, jobs: { running: 1, queued: 0, slots: 0 } },
    { ...figures, threads: -1 },
    { ...figures, memory: { available: 1 } },
    { ...figures, disks: [null] },
    { ...figures, disks: [{ ...disk, percent: 1000 }] },
    { ...figures, disks: Array(11).fill(disk) },
  ]) {
    assert.throws(() => of(bad), /isn't a report/, JSON.stringify(bad));
  }
});

test("a machine can't report for another one", () => {
  assert.throws(() => parse(example.body, "elm"), /isn't a report/);
});

test("broken reports are refused", () => {
  const good = JSON.parse(example.body);
  const bad = [
    "",
    "null",
    "[]",
    "{}",
    JSON.stringify({ ...good, at: "1" }),
    JSON.stringify({ ...good, checks: [{ name: "a" }] }),
    JSON.stringify({ ...good, checks: [good.checks[0], good.checks[0]] }),
    JSON.stringify({ ...good, checks: [null] }),
    JSON.stringify({ ...good, checks: [{ ...good.checks[0], name: "x".repeat(201) }] }),
    ...[-1, 1.5, "5", null, 24 * 60 + 1].map((wait) =>
      JSON.stringify({ ...good, checks: [{ ...good.checks[0], wait }] }),
    ),
  ];
  for (const body of bad) assert.throws(() => parse(body, "oak"), /isn't a report/, body);
  assert.equal(parse(JSON.stringify({ ...good, format: 2 }), "oak"), 2);
});

test("text stays on one line and has no links", () => {
  assert.equal(plain("a\r\nBcc: b\u202e\u2028c  d", 50), "a Bcc: b c d");
  assert.equal(plain("https://example.com", 50), "https: //example.com");
  assert.equal(plain("abcdef", 4), "abc…");
});

test("fleet is read-only, private and never cached", async () => {
  let reads = 0;
  const receiver: Receiver = {
    report: async () => undefined, works: async () => true, page: async () => "",
    fleet: async () => { reads++; return { machines: ["oak"] }; },
  };
  const ask = (wanted?: string, passed?: string, method = "GET") =>
    handle(new Request("https://report.example.com/api/fleet", { method }), machines, () => receiver, { wanted, passed });
  assert.equal((await ask()).status, 403);
  assert.equal((await ask("tag")).status, 403);
  assert.equal((await ask("tag","other")).status, 403);
  assert.equal((await ask("tag","tag","POST")).status, 405);
  assert.equal(reads, 0);
  const answer = await ask("tag","tag");
  assert.equal(answer.headers.get("Cache-Control"), "no-store");
  assert.deepEqual(await answer.json(), { machines: ["oak"] });
  assert.equal(reads, 1);
});
