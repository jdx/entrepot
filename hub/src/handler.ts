import { authentic, type Machine, Refused } from "./report.ts";
import { FAVICON_SVG, FAVICON_WARN_SVG } from "./static.ts";

/** What the requests need of the Durable Object. */
export interface Receiver {
  /** Returns why the report is refused, if it is. */
  report(machine: string, body: string): Promise<{ status: number; reason: string } | undefined>;
  works(): Promise<boolean>;
  fleet(): Promise<unknown>;
  page(nonce: string): Promise<string>;
}

/** The tags of two Access applications. */
export interface Login {
  /** The one that protects the page, from the settings. */
  wanted: string | undefined;
  /** The one that let this request through, from Cloudflare. */
  passed: string | undefined;
}

export async function handle(
  request: Request,
  machines: Record<string, Machine>,
  hub: () => Receiver,
  login: Login,
): Promise<Response> {
  const url = new URL(request.url);
  const { pathname } = url;
  if (pathname === "/api/fleet") {
    if (request.method !== "GET") return answer(405, "use GET");
    const denied = forbidden(login);
    if (denied) return denied;
    try {
      return Response.json(await hub().fleet(), { headers: { "Cache-Control": "no-store" } });
    } catch {
      return answer(503, "fleet data unavailable");
    }
  }
  if (pathname === "/") {
    if (request.method !== "GET") return answer(405, "use GET");
    return page(hub, login);
  }
  if (pathname === "/favicon.svg") {
    if (request.method !== "GET") return answer(405, "use GET");
    return forbidden(login) ?? favicon(url.searchParams.get("state") === "warn");
  }
  // These two have to work without a login.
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

/** Cloudflare Access asks for the login. If its settings are wrong or gone, nobody
 * gets the page or its icon. */
function forbidden({ wanted, passed }: Login): Response | undefined {
  if (!wanted) return answer(403, "ACCESS_AUD isn't set, so nobody can see this page");
  if (passed !== wanted) return answer(403, "this page needs a login with Cloudflare Access");
  return undefined;
}

async function page(hub: () => Receiver, login: Login): Promise<Response> {
  const denied = forbidden(login);
  if (denied) return denied;
  const nonce = crypto.randomUUID();
  try {
    return new Response(await hub().page(nonce), {
      headers: {
        "Content-Type": "text/html; charset=utf-8",
        "Cache-Control": "no-store",
        "Content-Security-Policy": [
          "default-src 'none'",
          `script-src 'nonce-${nonce}'`,
          `style-src 'nonce-${nonce}'`,
          "img-src 'self'",
          "connect-src 'self'",
          "base-uri 'none'",
          "form-action 'none'",
          "frame-ancestors 'none'",
        ].join("; "),
        "Referrer-Policy": "no-referrer",
        "X-Content-Type-Options": "nosniff",
      },
    });
  } catch (error) {
    console.error("could not show the page", String(error));
    return answer(500, "The hub failed, so nothing is known about the machines");
  }
}

function favicon(warn: boolean): Response {
  return new Response(warn ? FAVICON_WARN_SVG : FAVICON_SVG, {
    headers: {
      "Content-Type": "image/svg+xml; charset=utf-8",
      "Cache-Control": "private, max-age=86400",
      "Content-Security-Policy": "default-src 'none'; style-src 'unsafe-inline'; sandbox",
      "Referrer-Policy": "no-referrer",
      "X-Content-Type-Options": "nosniff",
    },
  });
}

function answer(status: number, text: string): Response {
  return new Response(`${text}\n`, { status, headers: { "Cache-Control": "no-store" } });
}
