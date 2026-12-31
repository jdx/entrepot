import assert from "node:assert/strict";
import { test } from "node:test";
import { handle, type Receiver } from "../src/handler.ts";
import { parse, plain } from "../src/report.ts";
// Made by the real program. A test there checks the same file.
import example from "./example.json" with { type: "json" };

const machines = { oak: example.key, elm: example.key };

async function send(body: string, headers: Record<string, string> = {}) {
  const reports: string[] = [];
  const receiver: Receiver = {
    async report(machine) {
      reports.push(machine);
      return undefined;
    },
    works: async () => true,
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
  const { status } = await handle(request, machines, () => receiver);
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

test("anybody can ask whether it works, and `/` is still free", async () => {
  const ask = async (path: string, works: boolean, method = "GET") => {
    const receiver: Receiver = { report: async () => undefined, works: async () => works };
    const request = new Request(`https://report.example.com${path}`, { method });
    return (await handle(request, machines, () => receiver)).status;
  };
  assert.equal(await ask("/health", true), 200);
  assert.equal(await ask("/health", false), 503);
  assert.equal(await ask("/health", true, "POST"), 405);
  assert.equal(await ask("/", true), 404);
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
  ];
  for (const body of bad) assert.throws(() => parse(body, "oak"), /isn't a report/, body);
  assert.equal(parse(JSON.stringify({ ...good, format: 2 }), "oak"), 2);
});

test("text stays on one line and has no links", () => {
  assert.equal(plain("a\r\nBcc: b\u202e\u2028c  d", 50), "a Bcc: b c d");
  assert.equal(plain("https://example.com", 50), "https: //example.com");
  assert.equal(plain("abcdef", 4), "abc…");
});
