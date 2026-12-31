import { authentic, Refused } from "./report.ts";

/** What the requests need of the Durable Object. */
export interface Receiver {
  /** Returns why the report is refused, if it is. */
  report(machine: string, body: string): Promise<{ status: number; reason: string } | undefined>;
  works(): Promise<boolean>;
}

export async function handle(
  request: Request,
  machines: Record<string, string>,
  hub: () => Receiver,
): Promise<Response> {
  const { pathname } = new URL(request.url);
  // `/` is kept for a page that needs a login. These two have to work without.
  if (pathname === "/health") {
    if (request.method !== "GET") return answer(405, "use GET");
    // No more than this, because anybody can ask.
    return (await hub().works()) ? answer(200, "works") : answer(503, "doesn't work");
  }
  if (pathname !== "/report") return answer(404, "not found");
  if (request.method !== "POST") return answer(405, "use POST");
  try {
    const { machine, body } = await authentic(request, machines);
    const refusal = await hub().report(machine, body);
    if (!refusal) return answer(200, "accepted");
    console.warn("refused", machine, refusal.reason);
    return answer(refusal.status, refusal.reason);
  } catch (error) {
    if (error instanceof Refused) return answer(error.status, error.message);
    console.error("could not take a report", String(error));
    return answer(500, "the hub failed");
  }
}

function answer(status: number, text: string): Response {
  return new Response(`${text}\n`, { status, headers: { "Cache-Control": "no-store" } });
}
