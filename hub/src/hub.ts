/** Keeps what the machines reported, and looks at it once a minute. */

import { compose, type Mail } from "./mail.ts";
import { FORMAT, parse, Refused } from "./report.ts";
import { type Hub as State, look, receive, unusable } from "./rules.ts";

const EVERY = 60_000;
/** A look that is this late means that something is broken. */
const LATE = 5 * EVERY;

/** The part of a Durable Object's storage that is used. */
export interface Storage {
  get<T>(key: string): Promise<T | undefined>;
  put<T>(key: string, value: T): Promise<void>;
  getAlarm(): Promise<number | null>;
  setAlarm(at: number): Promise<void>;
}

export interface Settings {
  machines: string[];
  timeZone: string;
}

export class Hub {
  #storage: Storage;
  #settings: Settings;
  #send: (mail: Mail) => Promise<unknown>;
  #last: Promise<void> = Promise.resolve();

  constructor(storage: Storage, settings: Settings, send: (mail: Mail) => Promise<unknown>) {
    this.#storage = storage;
    this.#settings = settings;
    this.#send = send;
  }

  /** An alarm that got lost would never come back by itself. */
  async wake(now: number): Promise<void> {
    const alarm = await this.#storage.getAlarm();
    if (alarm === null || alarm < now - LATE) await this.#storage.setAlarm(now + EVERY);
  }

  /** One after the other. Otherwise, a report that comes while a mail is on its
   * way would be lost, or count as mailed. */
  #turn<T>(work: () => Promise<T>): Promise<T> {
    const result = this.#last.then(work);
    this.#last = result.then(
      () => {},
      () => {},
    );
    return result;
  }

  report(machine: string, body: string, now: number): Promise<void> {
    return this.#turn(() => this.#report(machine, body, now));
  }

  look(now: number): Promise<void> {
    return this.#turn(() => this.#look(now));
  }

  async #report(machine: string, body: string, now: number): Promise<void> {
    await this.wake(now);
    const report = parse(body, machine);
    const state = await this.#load();
    let refusal: string | undefined;
    if (typeof report === "number") {
      const which = report < FORMAT ? "older" : "newer";
      refusal = `its entrepot is ${which} than this hub understands`;
      unusable(state, machine, refusal, now);
    } else {
      refusal = receive(state, machine, report, now);
    }
    await this.#save(state);
    if (refusal) throw new Refused(409, refusal);
  }

  async #look(now: number): Promise<void> {
    // First, so that nothing that goes wrong below can be the last look.
    await this.#storage.setAlarm(now + EVERY);
    const state = await this.#load();
    const found = look(state, this.#settings.machines, now, this.#settings.timeZone);
    // Before the mail, which can take a while and fail.
    await this.#save(state);
    if (!found) return;
    try {
      await inTime(this.#send(compose(found.news, this.#settings.timeZone)));
    } catch (error) {
      console.error("could not send", String(error));
      await this.#storage.put("unsent", true);
      return;
    }
    found.sent();
    await this.#save(state);
    await this.#storage.put("unsent", false);
  }

  /** Whether it looks every minute, and its last mail went out. */
  async works(now: number): Promise<boolean> {
    const { looked } = await this.#load();
    const works = looked !== undefined && now - looked < LATE;
    await this.wake(now);
    return works && !(await this.#storage.get<boolean>("unsent"));
  }

  async #load(): Promise<State> {
    return (await this.#storage.get<State>("hub")) ?? { machines: {} };
  }

  #save(state: State): Promise<void> {
    return this.#storage.put("hub", state);
  }
}

/** Reports wait for the mail, but not forever. */
async function inTime(sending: Promise<unknown>): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error("it took too long")), 10_000);
  });
  try {
    await Promise.race([sending, late]);
  } finally {
    clearTimeout(timer);
  }
}
