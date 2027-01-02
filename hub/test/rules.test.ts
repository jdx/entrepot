import assert from "node:assert/strict";
import { test } from "node:test";
import { compose } from "../src/mail.ts";
import type { Check, State } from "../src/report.ts";
import { type Hub, look, receive } from "../src/rules.ts";

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const ZONE = "America/New_York";
/** A Wednesday at noon in New York, so no reminder is near. */
const NOON = Date.UTC(2026, 0, 7, 17);

function check(name: string, state: State, text = "text", certain = false): Check {
  return { name, state, text, certain };
}

/** Machines that report each minute, and a hub that looks right after. */
class World {
  hub: Hub = { machines: new Map() };
  now = NOON;
  up = 1_000_000;
  names = ["oak"];
  /** Where they are, for those that are somewhere. */
  places: Record<string, string> = {};
  works = true;
  subjects: string[] = [];
  texts: string[] = [];

  /** Returns the subjects of the mails that went out. */
  minutes(count: number, ...checks: Check[]): string[] {
    return this.#pass(count, () => {
      this.up += 60;
      for (const name of this.names) {
        const report = { at: this.now, up: this.up, version: "1", checks };
        assert.equal(receive(this.hub, name, report, this.now), undefined);
      }
    });
  }

  get machines() {
    return new Map(this.names.map((name) => [name, this.places[name] ?? ""]));
  }

  /** Minutes in which only these report, each at its own second. */
  only(names: string[], count: number, ...checks: Check[]): string[] {
    return this.#pass(count, () => {
      this.up += 60;
      for (const name of names) {
        const at = this.now - 5_000 * (this.names.indexOf(name) + 1);
        const report = { at, up: this.up, version: "1", checks };
        assert.equal(receive(this.hub, name, report, at), undefined);
      }
    });
  }

  silence(count: number): string[] {
    return this.#pass(count, () => {});
  }

  #pass(count: number, each: () => void): string[] {
    const before = this.subjects.length;
    for (let i = 0; i < count; i++) {
      this.now += MINUTE;
      each();
      // As it is after being stored.
      this.hub = structuredClone(this.hub);
      const found = look(this.hub, this.machines, this.now, ZONE);
      if (!found) continue;
      const mail = compose(found.news, ZONE);
      if (!this.works) continue;
      found.sent(this.hub);
      this.subjects.push(mail.subject.replace("[entrepot] ", ""));
      this.texts.push(mail.text);
    }
    return this.subjects.slice(before);
  }

  get text(): string {
    return this.texts.at(-1) ?? "";
  }
}

const fine = check("disk /", "ok");
const warn = check("disk /", "warn", "88% full");
const fail = check("disk /", "fail", "95% full");

function running(...checks: Check[]): World {
  const world = new World();
  assert.deepEqual(world.minutes(1, ...checks), ["oak reports now"]);
  assert.deepEqual(world.minutes(10, ...checks), []);
  return world;
}

test("one failing report is not enough, two are", () => {
  const world = running(fine);
  assert.deepEqual(world.minutes(1, fail), []);
  assert.deepEqual(world.minutes(1, fine), []);
  assert.deepEqual(world.minutes(1, fail), []);
  assert.deepEqual(world.minutes(1, fail), ["oak: disk / is failing"]);
  assert.match(world.text, /^Needs you\n- oak, disk \/: 95% full\. Since Wed/);
  assert.deepEqual(world.minutes(60, fail), []);
});

/** As a check of failed services is sent. */
const job = (state: State, certain = false): Check => ({
  ...check("failed services", state, "failed: pull.service", certain),
  ...(state === "fail" && { wait: 45 }),
});

test("a job that fails once and then works is no problem", () => {
  const world = running(job("ok"));
  assert.deepEqual(world.minutes(33, job("fail")), []);
  assert.deepEqual(world.minutes(120, job("ok")), []);
  // The page lists these.
  const oak = world.hub.machines.get("oak");
  assert.deepEqual([oak?.problems.size, oak?.past ?? []], [0, []]);
  // The next time counts from its own beginning.
  assert.deepEqual(world.minutes(33, job("fail")), []);
});

test("a job that keeps failing is mailed, also if it isn't failed while it runs", () => {
  const world = running(job("ok"));
  assert.deepEqual(world.minutes(30, job("fail")), []);
  assert.deepEqual(world.minutes(4, job("ok")), []);
  assert.deepEqual(world.minutes(11, job("fail")), []);
  assert.deepEqual(world.minutes(1, job("fail")), ["oak: failed services is failing"]);
  // From the first failure, not from the end of the wait.
  assert.match(world.text, /Since Wed 12:12/);
  assert.deepEqual(world.minutes(2, job("ok")), []);
  assert.deepEqual(world.minutes(40, job("fail")), []);
  assert.deepEqual(world.minutes(6, job("ok")), ["oak: failed services is fine again"]);
});

test("a job that looks fine while it runs for long is mailed if it keeps failing", () => {
  const world = running(job("ok"));
  assert.deepEqual(world.minutes(20, job("fail")), []);
  assert.deepEqual(world.minutes(14, job("ok")), []);
  assert.deepEqual(world.minutes(11, job("fail")), []);
  assert.deepEqual(world.minutes(1, job("fail")), ["oak: failed services is failing"]);
});

test("two short failures that are 40 minutes apart are no problem", () => {
  const world = running(job("ok"));
  for (let i = 0; i < 4; i++) {
    assert.deepEqual(world.minutes(3, job("fail")), []);
    assert.deepEqual(world.minutes(37, job("ok")), []);
  }
});

test("what was mailed and is over counts from the start when it is back", () => {
  const world = running(job("ok"));
  world.minutes(90, job("fail"));
  assert.deepEqual(world.minutes(6, job("ok")), ["oak: failed services is fine again"]);
  assert.deepEqual(world.minutes(40, job("fail")), []);
  assert.deepEqual(world.minutes(90, job("ok")), []);
});

test("a check that couldn't be carried out doesn't begin the wait", () => {
  const ok = check("memory", "ok");
  const low = { ...check("memory", "warn", "only 1.0 GiB"), wait: 5 };
  const world = running(ok);
  world.minutes(1, check("memory", "warn", "this can't be checked"));
  world.minutes(4, ok);
  assert.deepEqual(world.minutes(5, low), []);
  assert.deepEqual(world.minutes(1, low), ["oak: memory needs a look"]);
});

test("what keeps coming back is mailed once the wait is over", () => {
  const world = running(job("ok"));
  const subjects: string[] = [];
  for (let i = 0; i < 30; i++) {
    subjects.push(...world.minutes(1, job("fail")), ...world.minutes(1, job("ok")));
  }
  assert.deepEqual(subjects, ["oak: failed services is failing"]);
});

test("a check that can't be carried out doesn't wait, but needs two reports", () => {
  const world = running(job("ok"));
  const unknown = check("failed services", "warn", "this can't be checked");
  assert.deepEqual(world.minutes(10, job("fail")), []);
  assert.deepEqual(world.minutes(1, unknown), []);
  assert.deepEqual(world.minutes(1, job("fail")), []);
  assert.deepEqual(world.minutes(1, unknown), []);
  assert.deepEqual(world.minutes(1, unknown), ["oak: failed services needs a look"]);
});

test("a failure waits also while a warning is open that it couldn't be checked", () => {
  const world = running(job("ok"));
  const unknown = check("failed services", "warn", "this can't be checked");
  assert.deepEqual(world.minutes(2, unknown), ["oak: failed services needs a look"]);
  assert.deepEqual(world.minutes(45, job("fail")), []);
  const problem = world.hub.machines.get("oak")?.problems.get("failed services");
  assert.deepEqual([problem?.level, problem?.text], ["warn", "this can't be checked"]);
  assert.deepEqual(world.minutes(1, job("fail")), ["oak: failed services is failing"]);
});

test("a failure that is only a warning now says so at once", () => {
  const ok = check("memory", "ok");
  const world = running(ok);
  const killed = check("memory", "fail", "no memory was left", true);
  const low = { ...check("memory", "warn", "only 1.0 GiB"), wait: 5 };
  assert.deepEqual(world.minutes(1, killed), ["oak: memory is failing"]);
  assert.deepEqual(world.minutes(1, low), []);
  const problem = world.hub.machines.get("oak")?.problems.get("memory");
  assert.deepEqual([problem?.level, problem?.text], ["warn", "only 1.0 GiB"]);
});

test("what is certain doesn't wait", () => {
  const world = running(job("ok"));
  assert.deepEqual(world.minutes(1, job("fail", true)), ["oak: failed services is failing"]);
});

test("what is certain is mailed at once, also while the machine starts", () => {
  const world = running(fine);
  world.up = 0;
  const killed = check("memory", "fail", "no memory was left", true);
  assert.deepEqual(world.minutes(1, fine, killed), ["oak: memory is failing"]);
});

test("a warning that becomes a failure is mailed again, and only then", () => {
  const world = running(fine);
  assert.deepEqual(world.minutes(2, warn), ["oak: disk / needs a look"]);
  assert.deepEqual(world.minutes(2, fail), ["oak: disk / is failing"]);
  assert.deepEqual(world.minutes(5, warn), []);
  assert.deepEqual(world.minutes(5, fail), []);
});

test("it is over after five minutes", () => {
  const world = running(fine);
  world.minutes(2, fail);
  assert.deepEqual(world.minutes(5, fine), []);
  assert.deepEqual(world.minutes(1, fine), ["oak: disk / is fine again"]);
  assert.deepEqual(world.minutes(90, fine), []);
});

test("what comes back within an hour is no news unless it stays or is worse", () => {
  const world = running(fine);
  world.minutes(2, warn);
  world.minutes(6, fine);
  assert.deepEqual(world.minutes(10, warn), []);
  assert.deepEqual(world.minutes(10, fine), []);
  assert.deepEqual(world.minutes(2, fail), ["oak: disk / is failing"]);
  world.minutes(10, fine);
  assert.deepEqual(world.minutes(40, fail), []);
  assert.deepEqual(world.minutes(30, fail), ["oak: disk / is failing"]);
});

test("what comes back later is news", () => {
  const world = running(fine);
  world.minutes(2, warn);
  world.minutes(75, fine);
  assert.deepEqual(world.minutes(2, warn), ["oak: disk / needs a look"]);
});

test("services get five minutes to start", () => {
  const world = running(fine);
  world.up = 0;
  assert.deepEqual(world.minutes(4, fail), []);
  assert.deepEqual(world.minutes(2, fail), ["oak: disk / is failing"]);
});

test("a problem isn't over because the machine restarted", () => {
  const world = running(fine);
  world.minutes(2, fail);
  world.up = 0;
  assert.deepEqual(world.minutes(20, fail), []);
});

test("a machine is silent after five minutes, and back after five more", () => {
  const world = running(fine);
  assert.deepEqual(world.silence(4), []);
  assert.deepEqual(world.silence(1), ["oak is silent"]);
  assert.match(world.text, /oak is silent: it doesn't report\. Last report: Wed 12:11/);
  assert.deepEqual(world.silence(60), []);
  assert.deepEqual(world.minutes(5, fine), []);
  assert.deepEqual(world.minutes(1, fine), ["oak reports again"]);
});

test("time without reports doesn't count as fine", () => {
  const world = running(fine);
  world.minutes(2, fail);
  world.minutes(1, fine);
  world.silence(4);
  assert.deepEqual(world.minutes(5, fine), []);
  assert.deepEqual(world.minutes(1, fine), ["oak: disk / is fine again"]);

  world.silence(5);
  world.minutes(1, fine);
  world.silence(4);
  assert.deepEqual(world.minutes(5, fine), []);
  assert.deepEqual(world.minutes(1, fine), ["oak reports again"]);
});

test("the first mail says what isn't fine", () => {
  const world = new World();
  world.minutes(1, fine, check("service a", "warn", "this can't be checked"));
  assert.match(world.text, /Not fine yet: service a: this can't be checked/);
  assert.doesNotMatch(world.text, /yet: disk/);
});

test("everything new is in one mail", () => {
  const world = new World();
  world.names = ["oak", "elm"];
  world.minutes(2, fine);
  assert.deepEqual(world.silence(6), ["No machine answers"]);
  assert.match(world.text, /oak, elm\. Maybe Cloudflare has a problem/);
  assert.deepEqual(world.minutes(6, fine), ["oak, elm report again"]);
});

test("a wrong clock explains the silence", () => {
  const world = running(fine);
  for (let i = 0; i < 5; i++) {
    const report = { at: world.now + 20 * MINUTE, up: 1, version: "1", checks: [fine] };
    assert.match(receive(world.hub, "oak", report, world.now) ?? "", /20 minutes ahead/);
    world.silence(1);
  }
  assert.match(world.text, /it reports, but its clock is 20 minutes ahead/);
});

test("an old report can't be sent again, nor too many", () => {
  const world = running(fine);
  const report = { at: world.now, up: 1, version: "1", checks: [fine] };
  assert.match(receive(world.hub, "oak", report, world.now + MINUTE) ?? "", /newer report/);
  const next = { ...report, at: world.now + 1 };
  assert.match(receive(world.hub, "oak", next, world.now + 1000) ?? "", /seconds ago/);
});

test("a check that vanishes while failing isn't called fixed", () => {
  const world = running(fine);
  world.minutes(2, fail);
  assert.deepEqual(world.minutes(1, check("memory", "ok")), ["oak: disk / is no longer checked"]);
  assert.match(world.text, /may still be wrong/);
});

test("the hub doesn't call everything silent after it was down itself", () => {
  const world = running(fine);
  world.now += 3 * HOUR;
  assert.deepEqual(world.silence(1), []);
  assert.deepEqual(world.minutes(5, fine), []);
  world.now += 3 * HOUR;
  assert.deepEqual(world.silence(5), []);
  assert.deepEqual(world.silence(1), ["oak is silent"]);
});

test("a failure is repeated each morning, a warning on Mondays", () => {
  const world = running(fine);
  world.minutes(2, fail, check("memory", "warn"));
  // Thursday, 8:59 in New York.
  const morning = Date.UTC(2026, 0, 8, 13, 59);
  const at = (days: number, ...checks: Check[]) => {
    world.now = morning + days * 24 * HOUR - 2 * MINUTE;
    assert.deepEqual(world.minutes(2, ...checks), []);
    return world.minutes(30, ...checks);
  };
  const memory = check("memory", "warn");
  assert.deepEqual(at(0, fail, memory), ["still open: oak: disk / is failing"]);
  assert.doesNotMatch(world.text, /memory/);
  assert.deepEqual(at(4, fail, memory), [
    "still open: oak: disk / is failing, and 1 more",
  ]);
});

test("a mail that doesn't go out is tried again, also when it is over by then", () => {
  const world = running(fine);
  world.works = false;
  world.minutes(3, fail);
  world.minutes(200, fine);
  world.works = true;
  assert.deepEqual(world.minutes(1, fine), ["oak: disk / is fine again"]);
  assert.match(world.text, /Wrong: Wed/);
  assert.deepEqual(world.minutes(90, fine), []);
});

test("a failure whose mail didn't go out isn't lost when it is over", () => {
  const world = running(fine);
  world.minutes(2, warn);
  world.minutes(6, fine);
  world.works = false;
  assert.deepEqual(world.minutes(3, fail), []);
  world.minutes(10, fine);
  world.works = true;
  assert.deepEqual(world.minutes(1, fine), ["oak: disk / is fine again"]);
  assert.deepEqual(world.minutes(90, fine), []);
});

test("a late mail that something is over doesn't hide a new failure", () => {
  const world = running(fine);
  world.works = false;
  world.minutes(2, warn);
  world.minutes(5, fine);
  world.now += MINUTE;
  const report = { at: world.now, up: 1_000_000, version: "1", checks: [fine] };
  assert.equal(receive(world.hub, "oak", report, world.now), undefined);
  const over = look(world.hub, world.machines, world.now, ZONE);
  assert.equal(over?.news.over.length, 1);
  world.minutes(2, fail);
  // The answer comes now, when the check is failing again.
  over?.sent(world.hub);
  world.works = true;
  assert.deepEqual(world.minutes(1, fail), ["oak: disk / is failing"]);
});

test("a mail that is still due goes out when the problem is back", () => {
  const world = running(fine);
  world.minutes(2, warn);
  world.minutes(6, fine);
  world.works = false;
  world.minutes(2, fail);
  world.minutes(70, fine);
  world.minutes(2, warn);
  world.works = true;
  assert.deepEqual(world.minutes(1, warn), ["oak: disk / needs a look"]);
  assert.deepEqual(world.minutes(30, warn), []);
});

test("a late mail about one time doesn't stand for the next", () => {
  const world = running(fine);
  world.works = false;
  world.minutes(2, warn);
  world.minutes(5, fine);
  world.now += MINUTE;
  const report = { at: world.now, up: 1_000_000, version: "1", checks: [fine] };
  assert.equal(receive(world.hub, "oak", report, world.now), undefined);
  const over = look(world.hub, world.machines, world.now, ZONE);
  assert.equal(over?.news.over.length, 1);
  world.minutes(2, fail);
  world.minutes(1, check("memory", "ok"));
  over?.sent(world.hub);
  world.works = true;
  const memory = check("memory", "ok");
  assert.deepEqual(world.minutes(1, memory), ["oak: disk / is no longer checked"]);
  assert.deepEqual(world.minutes(90, memory), []);
});

test("a check without a readable name isn't called silence", () => {
  const world = running(fine);
  const blank = check(" \n\t", "fail");
  assert.deepEqual(world.minutes(2, fine, blank), ["oak: (no name) is failing"]);
  assert.doesNotMatch(world.text, /silent/);
});

test("one machine leads to ten mails a day, and the rest comes the next", () => {
  const world = running(fine);
  const bad = Array.from({ length: 12 }, (_, i) => check(`check ${i}`, "fail"));
  let count = 0;
  for (let i = 1; i <= bad.length; i++) count += world.minutes(2, ...bad.slice(0, i)).length;
  // The first was about its first report.
  assert.equal(count, 9);
  assert.equal(world.hub.held, true);
  assert.match(world.text, /last mail about oak today/);
  world.now = NOON + 13 * HOUR;
  assert.deepEqual(world.minutes(1, ...bad), ["oak: check 9 is failing, and 2 more"]);
  assert.equal(world.hub.held, false);
});

test("a reminder counts, and doesn't come after the last mail of a day", () => {
  const mails = (count: number) => {
    const world = running(fine);
    world.minutes(2, fail);
    world.now = Date.UTC(2026, 0, 8, 13, 57);
    world.minutes(1, fail);
    const oak = world.hub.machines.get("oak");
    assert.ok(oak);
    oak.mails = { day: "2026-01-08", count };
    return [world.minutes(10, fail), world.hub.machines.get("oak")?.mails?.count];
  };
  assert.deepEqual(mails(9), [["still open: oak: disk / is failing"], 10]);
  assert.deepEqual(mails(10), [[], 10]);
});

test("reports with a gap between them aren't in a row", () => {
  const world = running(fine);
  world.minutes(1, fail);
  world.silence(3);
  assert.deepEqual(world.minutes(1, fail), []);
  assert.deepEqual(world.minutes(1, fail), ["oak: disk / is failing"]);
});

test("the hour of a return begins with the return", () => {
  const world = running(fine);
  world.minutes(2, warn);
  world.minutes(58, fine);
  assert.deepEqual(world.minutes(60, warn), []);
  assert.deepEqual(world.minutes(5, warn), ["oak: disk / needs a look"]);
});

test("one machine's checks can't reach another machine", () => {
  const world = new World();
  world.names = ["elm", "oak"];
  const odd = ["__proto__", "constructor", "toString"].map((name) => check(name, "ok"));
  const report = (name: string, ...checks: Check[]) => {
    const value = { at: world.now, up: 1_000_000, version: "1", checks };
    assert.equal(receive(world.hub, name, value, world.now), undefined);
  };
  const minutes = (count: number, ...oak: Check[]) => {
    const before = world.subjects.length;
    for (let i = 0; i < count; i++) {
      report("elm", ...odd);
      report("oak", ...oak);
      world.silence(1);
    }
    return world.subjects.slice(before);
  };
  world.now += MINUTE;
  minutes(10, fine);
  assert.equal(Object.hasOwn(Object.prototype, "ended"), false);
  assert.deepEqual(minutes(2, fail), ["oak: disk / is failing"]);
});

test("names that look the same stay apart, and are cleaned in mails", () => {
  const good = check("a b Bcc: c", "ok");
  const world = running(good);
  const bad = check("a  b\nBcc: c", "fail");
  assert.deepEqual(world.minutes(2, bad, good), ["oak: a b Bcc: c is failing"]);
  assert.match(world.text, /- oak, a b Bcc: c: text/);
  assert.doesNotMatch(world.text, /\nBcc/);
});

test("a machine that is taken over can't fill the storage", () => {
  const world = running(fine);
  for (let i = 0; i < 20; i++) {
    const checks = Array.from({ length: 100 }, (_, n) => check(`${i}.${n}`, "fail", "x", true));
    world.minutes(1, ...checks);
  }
  assert.ok((world.hub.machines.get("oak")?.problems.size ?? 999) <= 201);
});

test("a machine that is taken out of the settings is forgotten", () => {
  const world = running(fine);
  world.names = [];
  assert.deepEqual(world.silence(2), []);
  assert.equal(world.hub.machines.size, 0);
});

/** Four machines, two of them at home and one at each of two other places. */
function home(): World {
  const world = new World();
  world.names = ["oak", "elm", "ash", "fir"];
  world.places = { oak: "home", elm: "home", ash: "north", fir: "south" };
  world.only(world.names, 20, fine);
  return world;
}

test("a home that is offline gives one mail, and one when it is back", () => {
  const world = home();
  const away = ["ash", "fir"];
  assert.deepEqual(world.only(away, 60, fine), ["No machine answers (home)"]);
  assert.match(world.text, /oak, elm\. Probably the network or the power there\. Last report: Wed/);
  assert.doesNotMatch(world.text, /is silent/);
  assert.deepEqual(world.only(world.names, 60, fine), ["oak, elm report again"]);
});

test("machines that stop at different seconds, or minutes, still give one mail", () => {
  const world = home();
  const before = world.subjects.length;
  world.only(["elm", "ash", "fir"], 1, fine);
  world.only(["ash", "fir"], 20, fine);
  assert.deepEqual(world.subjects.slice(before), ["No machine answers (home)"]);
  // The first is back three minutes before the second.
  world.only(["oak", "ash", "fir"], 3, fine);
  world.only(world.names, 20, fine);
  assert.deepEqual(world.subjects.slice(before + 1), ["oak, elm report again"]);
});

test("one silent machine doesn't wait for those that report", () => {
  const world = home();
  assert.deepEqual(world.only(["elm", "ash", "fir"], 5, fine), ["oak is silent"]);
  assert.deepEqual(world.only(["elm", "ash", "fir"], 60, fine), []);
  // Then the other one goes as well.
  assert.deepEqual(world.only(["ash", "fir"], 30, fine), ["elm is silent"]);
});

test("a machine that stays silent is named when the others are back", () => {
  const world = home();
  world.only(["ash", "fir"], 20, fine);
  assert.deepEqual(world.only(["oak", "ash", "fir"], 30, fine), ["oak reports again"]);
  assert.match(world.text, /Still silent\n- elm/);
});

test("after everything was silent, the mail names all that still are", () => {
  const world = home();
  assert.deepEqual(world.silence(10), ["No machine answers"]);
  assert.deepEqual(world.only(["oak", "elm"], 30, fine), ["oak, elm report again"]);
  assert.match(world.text, /Still silent\n- ash\n- fir/);
});

test("a new machine doesn't hide those that are still silent", () => {
  const world = home();
  world.silence(10);
  world.names.push("yew");
  world.only(["yew"], 10, fine);
  assert.deepEqual(world.only(["oak", "elm", "yew"], 30, fine), ["oak, elm report again"]);
  assert.match(world.text, /Still silent\n- ash\n- fir/);
});

test("a machine that comes and goes doesn't hide those that are still silent", () => {
  const world = home();
  world.silence(10);
  assert.deepEqual(world.only(["ash"], 10, fine), ["ash reports again"]);
  assert.match(world.text, /Still silent\n- oak\n- elm\n- fir/);
  assert.deepEqual(world.silence(2), []);
  assert.deepEqual(world.only(["fir"], 10, fine), ["fir reports again"]);
  assert.match(world.text, /Still silent\n- oak\n- elm\n- ash/);
});

/** All were silent, two are back, and the hub is down before it can say so. */
function backWhileDown(): World {
  const world = home();
  world.silence(10);
  world.works = false;
  world.only(["oak", "elm"], 10, fine);
  world.works = true;
  world.now += 10 * MINUTE;
  assert.deepEqual(world.only(["oak", "elm"], 3, fine), []);
  return world;
}

test("after the hub was down, the mail waits until it knows who is still silent", () => {
  const world = backWhileDown();
  assert.deepEqual(world.only(["oak", "elm"], 4, fine), ["oak, elm report again"]);
  assert.match(world.text, /Still silent\n- ash\n- fir/);
});

test("after the hub was down, those that come back meanwhile aren't called silent", () => {
  const world = backWhileDown();
  const subjects = world.only(world.names, 20, fine);
  assert.equal(subjects[0], "oak, elm report again");
  assert.doesNotMatch(world.texts.slice(-subjects.length).join(), /Still silent/);
  assert.match(world.texts.slice(-subjects.length).join(), /ash reports again[^]*fir reports again/);
});

test("a machine elsewhere that was silent anyway isn't named", () => {
  const world = home();
  world.only(["oak", "elm", "fir"], 20, fine);
  world.only(["fir"], 20, fine);
  assert.deepEqual(world.only(["oak", "elm", "fir"], 30, fine), ["oak, elm report again"]);
  assert.doesNotMatch(world.text, /Still silent/);
});

test("a machine that has just come back isn't called silent with the others", () => {
  const world = home();
  world.names.push("yew");
  world.places.yew = "home";
  world.only(world.names, 20, fine);
  assert.deepEqual(world.only(["elm", "yew", "ash", "fir"], 10, fine), ["oak is silent"]);
  world.only(["ash", "fir"], 2, fine);
  assert.deepEqual(world.only(["oak", "ash", "fir"], 3, fine), ["elm is silent, and 1 more"]);
  assert.doesNotMatch(world.text, /No machine answers/);
});

test("a place with one machine is just that machine", () => {
  const world = home();
  assert.deepEqual(world.only(["oak", "elm", "fir"], 30, fine), ["ash is silent"]);
});

test("a machine that never reported doesn't hide that the others are gone", () => {
  const world = home();
  world.names.push("yew");
  world.places.yew = "home";
  assert.deepEqual(world.only(["ash", "fir"], 30, fine), ["No machine answers (home)"]);
});

test("the silence of a home hides nothing else", () => {
  const world = home();
  assert.deepEqual(world.only(["ash", "fir"], 5, fail), ["ash: disk / is failing, and 1 more", "No machine answers (home)"]);
});

test("what is over is kept for the page, but not without end", () => {
  const world = running(fine);
  for (let i = 0; i < 12; i++) {
    world.minutes(2, fail);
    world.minutes(70, fine);
    // Otherwise the limit for a day is reached.
    delete world.hub.machines.get("oak")?.mails;
  }
  const past = world.hub.machines.get("oak")?.past ?? [];
  assert.equal(past.length, 10);
  assert.deepEqual([past[0]?.check, past[0]?.level], ["disk /", "fail"]);
  assert.equal((past[0]?.ended ?? 0) - (past[0]?.since ?? 0), MINUTE);
});

test("the newest is kept if much is over at once", () => {
  const all = (first: State, others: State) =>
    Array.from({ length: 11 }, (_, i) => check(`check ${i}`, i === 0 ? first : others));
  const world = running(...all("ok", "ok"));
  world.minutes(2, ...all("fail", "fail"));
  world.minutes(9, ...all("fail", "ok"));
  world.minutes(7, ...all("ok", "ok"));
  // The hub is down until all of them are old.
  world.now += 2 * HOUR;
  world.minutes(1, ...all("ok", "ok"));
  const past = world.hub.machines.get("oak")?.past ?? [];
  assert.equal(past.length, 10);
  assert.equal(past.at(-1)?.check, "check 0");
});

test("a new failure doesn't push out what is over", () => {
  const world = running(fine);
  world.minutes(2, fail);
  world.minutes(5, fine);
  const ended = () => world.hub.machines.get("oak")?.problems.get("disk /")?.ended;
  while (ended() === undefined) world.minutes(1, fine);
  world.minutes(Math.ceil((HOUR - (world.now - (ended() ?? 0))) / MINUTE) - 1, fine);
  assert.equal(world.hub.machines.get("oak")?.past, undefined);
  world.minutes(1, check("disk /", "fail", "99% full", true));
  const machine = world.hub.machines.get("oak");
  assert.deepEqual(machine?.past?.map(({ text }) => text), ["95% full"]);
  assert.equal(machine?.problems.get("disk /")?.text, "99% full");
});

test("a disk that can't be read for a while keeps its past, for a week", () => {
  const world = running(fine);
  const receiveDisks = (...paths: string[]) => {
    const disks = paths.map((path) => ({ path, free: 1, total: 2, percent: 50 }));
    const report = { at: world.now, up: 1e6, version: "1", checks: [fine], figures: { system: "linux", threads: 1, disks } };
    assert.equal(receive(world.hub, "oak", report, world.now), undefined);
    return [...(world.hub.machines.get("oak")?.disks?.keys() ?? [])];
  };
  world.now += MINUTE;
  assert.deepEqual(receiveDisks("/", "/data"), ["/", "/data"]);
  world.now += MINUTE;
  assert.deepEqual(receiveDisks("/"), ["/", "/data"]);
  world.now += MINUTE;
  assert.equal(receiveDisks(...Array.from({ length: 10 }, (_, i) => `/${i}`)).length, 10);
  world.now += 8 * 24 * HOUR;
  assert.deepEqual(receiveDisks("/"), ["/"]);
});

test("how full a disk was is kept four times a day, for a week", () => {
  const world = new World();
  const figures = (path: string) => ({
    system: "linux",
    threads: 8,
    disks: [{ path, free: 40, total: 100, percent: 60 }],
  });
  const report = (path: string) => {
    world.now += MINUTE;
    const value = { at: world.now, up: 1, version: "1", checks: [], figures: figures(path) };
    assert.equal(receive(world.hub, "oak", value, world.now), undefined);
  };
  for (let i = 0; i < 721; i++) report("/");
  const disks = () => world.hub.machines.get("oak")?.disks;
  assert.deepEqual(disks()?.get("/")?.map(({ used }) => used), [60, 60, 60]);
  for (let i = 0; i < 12_000; i++) report("/");
  assert.equal(disks()?.get("/")?.length, 28);
  // A new one doesn't end the past of the first.
  report("/other");
  assert.deepEqual([...(disks()?.keys() ?? [])], ["/other", "/"]);
});
