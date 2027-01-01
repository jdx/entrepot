import { DurableObject } from "cloudflare:workers";
import { handle } from "./handler.ts";
import { Hub } from "./hub.ts";
import { type Machine, Refused } from "./report.ts";

interface Env {
  /** The key alone is enough for a machine without a place. */
  MACHINES: Record<string, string | Machine>;
  /** The tag of the Access application that protects the page. */
  ACCESS_AUD?: string;
  MAIL_FROM: string;
  MAIL_TO: string;
  TIME_ZONE: string;
  EMAIL: SendEmail;
  HUB: DurableObjectNamespace<HubObject>;
}

function machines(env: Env): Record<string, Machine> {
  return Object.fromEntries(
    Object.entries(env.MACHINES).map(([name, machine]) => [
      name,
      typeof machine === "string" ? { key: machine } : machine,
    ]),
  );
}

export class HubObject extends DurableObject<Env> {
  #hub: Hub;

  constructor(state: DurableObjectState, env: Env) {
    super(state, env);
    const places = Object.entries(machines(env)).map(
      ([name, { place }]) => [name, place ?? ""] as const,
    );
    const settings = { machines: new Map(places), timeZone: env.TIME_ZONE };
    this.#hub = new Hub(state.storage, settings, ({ subject, text }) =>
      env.EMAIL.send({
        from: { name: "entrepot", email: env.MAIL_FROM },
        to: env.MAIL_TO,
        subject,
        text,
      }),
    );
  }

  async report(machine: string, body: string) {
    try {
      await this.#hub.report(machine, body, Date.now());
      return undefined;
    } catch (error) {
      // Only its message would arrive on the other side.
      if (error instanceof Refused) return { status: error.status, reason: error.message };
      throw error;
    }
  }

  works() {
    return this.#hub.works(Date.now());
  }

  fleet() {
    return this.#hub.fleet(Date.now());
  }

  page(nonce: string) {
    return this.#hub.page(Date.now(), nonce);
  }

  override alarm() {
    return this.#hub.alarm(Date.now());
  }
}

export default {
  fetch: (request, env, context) =>
    handle(request, machines(env), () => env.HUB.getByName("hub"), {
      wanted: env.ACCESS_AUD,
      passed: context.access?.aud,
    }),
} satisfies ExportedHandler<Env>;
