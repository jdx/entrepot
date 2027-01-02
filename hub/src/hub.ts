/** Keeps what the machines reported, and looks at it once a minute. */

import { fleet } from "./fleet.ts";
import { compose, type Mail } from "./mail.ts";
import { FORMAT, parse, Refused } from "./report.ts";
import { render } from "./page.ts";
import { type Hub as State, look, receive, unusable } from "./rules.ts";

const EVERY = 60_000;
/** A look that is this late means that something is broken. */
export const LATE = 5 * EVERY;

/** The part of a Durable Object's storage that is used. */
export interface Storage {
  get<T>(key: string): Promise<T | undefined>;
  put<T>(key: string, value: T): Promise<void>;
  getAlarm(): Promise<number | null>;
  setAlarm(at: number): Promise<void>;
}

export interface Settings {
  /** Each machine with its place, or with nothing. */
  machines: Map<string, string>;
  timeZone: string;
}

export class Hub {
  #storage: Storage;
  #settings: Settings;
  #send: (mail: Mail) => Promise<unknown>;
  #push: ((state: State, unsent: boolean, now: number) => Promise<unknown>) | undefined;
  #last: Promise<void> = Promise.resolve();
  /** When a mail was handed over that nobody has confirmed or refused yet. */
  #pending: number | undefined;

  constructor(
    storage: Storage,
    settings: Settings,
    send: (mail: Mail) => Promise<unknown>,
    push?: (state: State, unsent: boolean, now: number) => Promise<unknown>,
  ) {
    this.#storage = storage;
    this.#settings = settings;
    this.#send = send;
    this.#push = push;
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

  /** The alarm. Fails if there won't be another one, so that Cloudflare tries
   * again. */
  async alarm(now: number): Promise<void> {
    try {
      await this.look(now);
    } catch (error) {
      console.error("could not look", String(error));
      if ((await this.#storage.getAlarm()) === null) throw error;
    }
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
    if (!found) {
      // What a failed mail was about can be gone, with its machine.
      const wasUnsent = (await this.#storage.get<boolean>("unsent")) ?? false;
      const unsent = !state.held && wasUnsent ? (await this.#storage.put("unsent", false), false) : wasUnsent;
      await this.#notifyPush(state, unsent, now);
      return;
    }
    // The last mail may still get through, and this one would repeat it.
    if (this.#pending !== undefined && now - this.#pending < LATE) {
      await this.#notifyPush(state, (await this.#storage.get<boolean>("unsent")) ?? false, now);
      return;
    }

    let late = false;
    this.#pending = now;
    const over = () => {
      if (this.#pending === now) this.#pending = undefined;
    };
    const sending = (async () => this.#send(compose(found.news, this.#settings.timeZone)))();
    sending
      .then(async () => {
        if (!late) return;
        await this.#turn(async () => {
          // Not if a newer mail took its place. What that one said counts.
          if (this.#pending === now) await this.#sent(found.sent);
        });
      })
      .catch((error) => {
        if (late) console.error("could not send", String(error));
      })
      .finally(over);
    try {
      await inTime(sending);
    } catch (error) {
      late = true;
      console.error("could not send", String(error));
      await this.#storage.put("unsent", true);
      await this.#notifyPush(state, true, now);
      return;
    }
    over();
    await this.#sent(found.sent);
    await this.#notifyPush(await this.#load(), false, now);
  }

  async #notifyPush(state: State, unsent: boolean, now: number): Promise<void> {
    if (!this.#push) return;
    try {
      await inTime(this.#push(state, unsent, now));
    } catch (error) {
      console.warn("could not push fleet snapshot", String(error));
    }
  }

  async #sent(sent: (state: State) => void): Promise<void> {
    const state = await this.#load();
    sent(state);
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

  /** Only looks at what is there, so it needs no turn. */
  async page(now: number, nonce: string): Promise<string> {
    await this.wake(now);
    const state = await this.#load();
    const unsent = (await this.#storage.get<boolean>("unsent")) ?? false;
    return render({ state, unsent, now, nonce, ...this.#settings });
  }

  // A dashboard read must not reset alarms or change the observation window.
  async fleet(now: number) {
    const state = await this.#load();
    return fleet(state, this.#settings.machines, now, (await this.#storage.get<boolean>("unsent")) ?? false);
  }

  async #load(): Promise<State> {
    return (await this.#storage.get<State>("hub")) ?? { machines: new Map() };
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
