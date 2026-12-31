import assert from "node:assert/strict";
import { test } from "node:test";
import { Hub, type Storage } from "../src/hub.ts";
import type { Mail } from "../src/mail.ts";

class Memory implements Storage {
  values = new Map<string, unknown>();
  alarm: number | null = null;
  async get<T>(key: string) {
    return structuredClone(this.values.get(key)) as T | undefined;
  }
  async put<T>(key: string, value: T) {
    this.values.set(key, structuredClone(value));
  }
  async getAlarm() {
    return this.alarm;
  }
  async setAlarm(at: number) {
    this.alarm = at;
  }
}

const NOW = Date.UTC(2026, 0, 7, 12);
const settings = { machines: ["oak"], timeZone: "UTC" };
const body = (at: number, format = 1) =>
  JSON.stringify({ format, machine: "oak", version: "1", at, up: 9999, checks: [] });

test("the first report starts the looks, and each plans the next", async () => {
  const storage = new Memory();
  const mails: Mail[] = [];
  const hub = new Hub(storage, settings, async (mail) => mails.push(mail));
  assert.equal(await hub.works(NOW), false);
  await hub.report("oak", body(NOW), NOW);
  assert.equal(storage.alarm, NOW + 60_000);
  await hub.look(NOW + 60_000);
  assert.equal(storage.alarm, NOW + 120_000);
  assert.equal(mails.length, 1);
  assert.equal(await hub.works(NOW + 120_000), true);
  assert.equal(await hub.works(NOW + 600_000), false);
  assert.equal(storage.alarm, NOW + 660_000, "a lost alarm is set again");
});

test("a failed mail shows, and doesn't stop the looks", async () => {
  const storage = new Memory();
  let broken = true;
  const mails: Mail[] = [];
  const hub = new Hub(storage, settings, async (mail) => {
    if (broken) throw new Error("no");
    mails.push(mail);
  });
  await hub.report("oak", body(NOW), NOW);
  await hub.look(NOW);
  assert.equal(storage.alarm, NOW + 60_000);
  assert.equal(await hub.works(NOW), false);
  broken = false;
  await hub.look(NOW + 60_000);
  assert.equal(mails.length, 1);
  assert.equal(await hub.works(NOW + 60_000), true);
});

test("a report that comes while a mail is sent isn't lost", async () => {
  const storage = new Memory();
  let done = () => {};
  const hub = new Hub(storage, settings, () => new Promise<void>((resolve) => (done = resolve)));
  await hub.report("oak", body(NOW), NOW);
  const look = hub.look(NOW + 1000);
  const report = hub.report("oak", body(NOW + 60_000), NOW + 60_000);
  await new Promise((resolve) => setTimeout(resolve, 20));
  done();
  await Promise.all([look, report]);
  const { machines } = storage.values.get("hub") as { machines: Record<string, unknown> };
  const oak = machines.oak as { at: number; greeted: boolean };
  assert.deepEqual([oak.at, oak.greeted], [NOW + 60_000, true]);
});

test("another format is refused with the reason", async () => {
  const hub = new Hub(new Memory(), settings, async () => {});
  await assert.rejects(hub.report("oak", body(NOW, 2), NOW), /newer than this hub/);
});
