import { DurableObject } from "cloudflare:workers";
import { handle } from "./handler.ts";
import { Hub } from "./hub.ts";
import { Refused } from "./report.ts";

interface Env {
  MACHINES: Record<string, string>;
  MAIL_FROM: string;
  MAIL_TO: string;
  TIME_ZONE: string;
  EMAIL: SendEmail;
  HUB: DurableObjectNamespace<HubObject>;
}

export class HubObject extends DurableObject<Env> {
  #hub: Hub;

  constructor(state: DurableObjectState, env: Env) {
    super(state, env);
    const settings = { machines: Object.keys(env.MACHINES), timeZone: env.TIME_ZONE };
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

  override async alarm() {
    try {
      await this.#hub.look(Date.now());
    } catch (error) {
      // The next look is planned already.
      console.error("could not look", String(error));
    }
  }
}

export default {
  fetch: (request, env) => handle(request, env.MACHINES, () => env.HUB.getByName("hub")),
} satisfies ExportedHandler<Env>;
