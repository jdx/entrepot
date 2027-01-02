import assert from "node:assert/strict";
import { test } from "node:test";
import { buildGuichetSnapshot, parseGuichetConfig, pushGuichetSnapshot } from "../src/guichet.ts";
import { Hub, type Storage } from "../src/hub.ts";
import { type Hub as State, receive } from "../src/rules.ts";

function memoryStorage(): Storage {
  const data = new Map<string, unknown>();
  let alarm: number | null = null;
  return {
    get: async <T>(key: string) => data.get(key) as T | undefined,
    put: async (key: string, value: unknown) => {
      data.set(key, value);
    },
    getAlarm: async () => alarm,
    setAlarm: async (at: number) => {
      alarm = at;
    },
  };
}

test("parseGuichetConfig validates HTTPS origin, provider name, and token", () => {
  assert.equal(parseGuichetConfig(undefined), undefined);
  assert.equal(parseGuichetConfig("not-json"), undefined);
  assert.equal(parseGuichetConfig(JSON.stringify({ url: "http://example.com", token: "x" })), undefined);
  assert.equal(parseGuichetConfig(JSON.stringify({ url: "https://example.com/sub", token: "x" })), undefined);
  assert.equal(parseGuichetConfig(JSON.stringify({ url: "https://example.com", token: "x", provider: "BAD!" })), undefined);

  const ok = parseGuichetConfig(JSON.stringify({
    url: "https://desk.example.org/",
    token: "secret-token",
    hub_url: "https://fleet.example.org",
  }));
  assert.deepEqual(ok, {
    url: "https://desk.example.org",
    provider: "entrepot",
    token: "secret-token",
    hubUrl: "https://fleet.example.org",
  });
});

test("buildGuichetSnapshot includes 15-minute series, all checks, needs, and earlier problems", () => {
  const now = 1_767_360_000_000;
  const state: State = { machines: new Map(), looked: now };
  const names = new Map([["oak", "home"], ["birch", "office"]]);
  receive(
    state,
    "oak",
    {
      at: now - 10_000,
      up: 3600,
      version: "0.5.0",
      checks: [
        { name: "memory", state: "ok", text: "16 GiB free", certain: false },
        { name: "disk /", state: "warn", text: "88% used", certain: false },
      ],
      figures: {
        system: "linux",
        threads: 16,
        cpu: 30,
        load: [1.2, 1.1],
        memory: { available: 16 * 2 ** 30, total: 32 * 2 ** 30 },
        disks: [{ path: "/", free: 60 * 2 ** 30, total: 500 * 2 ** 30, percent: 88 }],
        jobs: { running: 2, queued: 1, slots: 4 },
      },
    },
    now - 10_000,
  );

  const snap = buildGuichetSnapshot(state, names, now, false, "UTC", "https://fleet.example.org");
  assert.equal(snap.format, 1);
  assert.equal(snap.at, now);
  assert.equal(snap.url, "https://fleet.example.org");
  assert.equal(snap.machines.length, 2);

  const oak = snap.machines[0];
  assert.equal(oak?.name, "oak");
  assert.equal(oak?.state, "warn");
  assert.equal(oak?.checks?.length, 2);
  assert.equal(oak?.cpu?.bucket_m, 15);
  assert.equal(oak?.cpu?.bars.length, 96);
  assert.equal(oak?.jobs?.bucket_m, 15);

  const birch = snap.machines[1];
  assert.equal(birch?.state, "never");
  assert.equal(snap.needs.some((n) => n.machine === "birch" && n.title.includes("never reported")), true);
  assert.equal(snap.needs.some((n) => n.machine === "oak" && n.title.includes("disk /")), true);
});

test("pushGuichetSnapshot sends Content-Length and provider headers; push failure never fails Hub.look", async () => {
  const sent: { url: string; headers: Headers; body: string; redirect?: string }[] = [];
  const fakeFetch = (async (input: string | URL | Request, init?: RequestInit) => {
    sent.push({ url: String(input), headers: new Headers(init?.headers), body: String(init?.body ?? ""), redirect: init?.redirect });
    return new Response(JSON.stringify({ accepted: true }), { status: 200 });
  }) as typeof fetch;

  const snap = buildGuichetSnapshot({ machines: new Map(), looked: 1000 }, new Map(), 1000, false, "UTC");
  const ok = await pushGuichetSnapshot(
    { url: "https://desk.example.org", provider: "entrepot", token: "tok" },
    snap,
    fakeFetch,
  );
  assert.equal(ok, true);
  assert.equal(sent.length, 1);
  assert.equal(sent[0]?.url, "https://desk.example.org/integrations/v1/fleet");
  assert.equal(sent[0]?.redirect, "manual");
  assert.equal(sent[0]?.headers.get("x-guichet-provider"), "entrepot");
  assert.equal(sent[0]?.headers.get("authorization"), "Bearer tok");
  assert.equal(Number(sent[0]?.headers.get("content-length")), Buffer.byteLength(sent[0]?.body ?? ""));

  const redirected = await pushGuichetSnapshot(
    { url: "https://desk.example.org", provider: "entrepot", token: "tok" },
    snap,
    (async () => new Response(null, { status: 302, headers: { location: "https://evil.example" } })) as typeof fetch,
  );
  assert.equal(redirected, false);

  let pushCalled = 0;
  const hub = new Hub(
    memoryStorage(),
    { machines: new Map([["oak", ""]]), timeZone: "UTC" },
    async () => {},
    async () => {
      pushCalled++;
      throw new Error("network down");
    },
  );
  await hub.look(60_000);
  assert.equal(pushCalled, 1);
});
