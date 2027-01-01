import assert from "node:assert/strict";
import { mock, test } from "node:test";
import { Hub, type Storage } from "../src/hub.ts";
import type { Mail } from "../src/mail.ts";
import type { Hub as State } from "../src/rules.ts";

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

const stored = (storage: Memory) => storage.values.get("hub") as State;

const NOW = Date.UTC(2026, 0, 7, 12);
const settings = { machines: new Map([["oak", ""]]), timeZone: "UTC" };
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
  const oak = stored(storage).machines.get("oak");
  assert.deepEqual([oak?.at, oak?.greeted], [NOW + 60_000, true]);
});

/** Lets everything run that waits for nothing. */
const settle = () => new Promise((resolve) => setImmediate(resolve));

/** A hub whose first mail got no answer in time. */
async function unanswered() {
  const storage = new Memory();
  const answers: { yes: () => void; no: (error: Error) => void }[] = [];
  const hub = new Hub(storage, settings, () => new Promise<void>((yes, no) => answers.push({ yes, no })));
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    await hub.report("oak", body(NOW), NOW);
    const look = hub.look(NOW);
    await settle();
    mock.timers.tick(10_000);
    await look;
  } finally {
    mock.timers.reset();
  }
  assert.equal(await hub.works(NOW), false);
  await hub.report("oak", body(NOW + 60_000), NOW + 60_000);
  await hub.look(NOW + 60_000);
  assert.equal(answers.length, 1, "it waits for the answer");
  return { storage, hub, answers };
}

test("a mail that gets through late isn't sent twice", async () => {
  const { storage, hub, answers } = await unanswered();
  answers[0]?.yes();
  await settle();
  await hub.look(NOW + 120_000);
  assert.equal(answers.length, 1);
  const oak = stored(storage).machines.get("oak");
  assert.deepEqual([oak?.at, oak?.greeted, oak?.mails?.count], [NOW + 60_000, true, 1]);
  assert.equal(await hub.works(NOW + 120_000), true);
});

test("a late answer about a mail that was replaced changes nothing", async () => {
  const { storage, hub, answers } = await unanswered();
  const look = hub.look(NOW + 300_000);
  await settle();
  answers[1]?.yes();
  await look;
  const before = structuredClone(stored(storage));
  assert.equal(before.machines.get("oak")?.mails?.count, 1);
  answers[0]?.yes();
  await settle();
  assert.deepEqual(stored(storage), before);
});

test("a mail that is refused late, or never answered, is sent again", async () => {
  for (const [refuse, at] of [
    [true, NOW + 120_000],
    [false, NOW + 300_000],
  ] as const) {
    const { hub, answers } = await unanswered();
    if (refuse) answers[0]?.no(new Error("no"));
    await settle();
    const look = hub.look(at);
    await settle();
    assert.equal(answers.length, 2);
    answers[1]?.yes();
    await look;
    assert.equal(await hub.works(at), true);
  }
});

test("a failed mail about a machine that is gone doesn't matter", async () => {
  const storage = new Memory();
  const fails = async () => {
    throw new Error("no");
  };
  const hub = new Hub(storage, settings, fails);
  await hub.report("oak", body(NOW), NOW);
  await hub.look(NOW);
  assert.equal(await hub.works(NOW), false);
  const without = new Hub(storage, { ...settings, machines: new Map() }, fails);
  await without.look(NOW + 60_000);
  assert.equal(await without.works(NOW + 60_000), true);
});

test("a failed mail still shows while the next one waits for other machines", async () => {
  const machines = new Map([
    ["oak", "home"],
    ["elm", "home"],
  ]);
  let broken = false;
  let mails = 0;
  const hub = new Hub(new Memory(), { ...settings, machines }, async () => {
    if (broken) throw new Error("no");
    mails += 1;
  });
  let now = NOW;
  const minutes = async (count: number, ...names: string[]) => {
    for (let i = 0; i < count; i++) {
      now += 60_000;
      for (const name of names) await hub.report(name, body(now).replace("oak", name), now);
      await hub.look(now);
    }
  };
  await minutes(2, "oak", "elm");
  await minutes(10);
  broken = true;
  await minutes(10, "oak");
  assert.equal(await hub.works(now), false);
  broken = false;
  const before = mails;
  // The hub was down, so it waits to see whether the other one is back as well.
  now += 10 * 60_000;
  await minutes(3, "oak");
  assert.deepEqual([mails, await hub.works(now)], [before, false]);
  await minutes(4, "oak");
  assert.deepEqual([mails, await hub.works(now)], [before + 1, true]);
});

test("an alarm fails only if there won't be another", async () => {
  const storage = new Memory();
  const hub = new Hub(storage, settings, async () => {});
  storage.get = async () => {
    throw new Error("can't read");
  };
  await hub.alarm(NOW);
  assert.equal(storage.alarm, NOW + 60_000);
  storage.alarm = null;
  storage.setAlarm = async () => {
    throw new Error("can't set");
  };
  await assert.rejects(hub.alarm(NOW), /can't set/);
});

test("another format is refused with the reason", async () => {
  const hub = new Hub(new Memory(), settings, async () => {});
  await assert.rejects(hub.report("oak", body(NOW, 2), NOW), /newer than this hub/);
});

test("the page tells about a mail that didn't go out", async () => {
  const hub = new Hub(new Memory(), settings, async () => {
    throw new Error("no");
  });
  await hub.report("oak", body(NOW), NOW);
  await hub.look(NOW);
  assert.match(await hub.page(NOW, "n"), /The last mail didn&#39;t go out/);
});

test("fleet includes missing hosts, sample gaps and last-known disk use without changing alarms", async () => {
  const storage = new Memory();
  const hub = new Hub(storage, { ...settings, machines: new Map([["oak", ""], ["elm", ""]]) }, async () => {});
  const data = { ...JSON.parse(body(NOW)), figures: { system: "linux", threads: 8, cpu: 0,
    memory: { available: 25, total: 100 }, disks: [{path:"/",free:60,total:100,percent:40}] } };
  await hub.report("oak", JSON.stringify(data), NOW);
  storage.alarm = null;
  const current = await hub.fleet(NOW);
  assert.equal(current.machines[1]?.state,"never");
  assert.equal(current.machines[0]?.state,"ok");
  assert.equal(current.machines[0]?.up, 9999);
  assert.equal(current.machines[0]?.restarted, undefined);
  assert.equal(current.machines[0]?.cpu?.values.at(-1),0);
  assert.equal(current.machines[0]?.cpu?.values.at(-2),null);
  assert.equal(current.machines[0]?.memory?.values.at(-1),75);
  assert.equal(current.machines[0]?.jobs, undefined);
  assert.equal(current.machines[0]?.disks?.[0]?.samples[0]?.used,40);
  const later = await hub.fleet(NOW + 3600000);
  assert.equal(later.machines[0]?.state,"silent");
  assert.equal(later.machines[0]?.cpu?.values.at(-1),null);
  assert.equal(storage.alarm,null);
  await hub.report("oak", JSON.stringify({
    ...data,
    at: NOW + 3660_000,
    up: 120,
    figures: { ...data.figures, jobs: { running: 2, queued: 1, slots: 4 } },
  }), NOW + 3660_000);
  const afterReboot = await hub.fleet(NOW + 3660_000);
  assert.equal(afterReboot.machines[0]?.up, 120);
  assert.equal(afterReboot.machines[0]?.restarted, NOW + 3660_000 - 120_000);
  assert.equal(afterReboot.machines[0]?.jobs?.values.at(-1), 3);
  assert.equal(afterReboot.machines[0]?.jobs?.max.at(-1), 3);
  assert.equal(afterReboot.machines[0]?.jobs?.counts.at(-1), 1);
  // Clamping high job counts avoids Uint8Array wrap-around to 0 (missing).
  await hub.report("oak", JSON.stringify({
    ...data,
    at: NOW + 3720_000,
    up: 180,
    figures: { ...data.figures, jobs: { running: 300, queued: 50, slots: 4 } },
  }), NOW + 3720_000);
  const clamped = await hub.fleet(NOW + 3720_000);
  assert.equal(clamped.machines[0]?.jobs?.max.at(-1), 254);
});

test("late and silent machines retain the rejection reason until recovery", async () => {
  const hub = new Hub(new Memory(), settings, async () => {});
  await hub.report("oak", body(NOW), NOW);
  const rejected = NOW + 60_000;
  await assert.rejects(hub.report("oak", body(rejected, 99), rejected), /newer/);
  for (const [minutes, status] of [[1, "unusable"], [2, "late"], [5, "silent"]] as const) {
    const machine = (await hub.fleet(NOW + minutes * 60_000)).machines[0];
    assert.equal(machine?.state, status);
    assert.equal(machine?.rejected?.at, rejected);
    assert.match(machine?.rejected?.why ?? "", /newer/);
  }
  const back = NOW + 360_000;
  await hub.report("oak", body(back), back);
  assert.equal((await hub.fleet(back)).machines[0]?.rejected, undefined);
});
