/** Putting the news into words. */

import { plain } from "./report.ts";
import type { Item, News } from "./rules.ts";

export interface Mail {
  subject: string;
  text: string;
}

/** Only silence may have no name. */
const label = (name: string) => (name === "" ? "" : plain(name, 80) || "(no name)");

/** With names that fit in a mail. */
function cleaned(news: News): News {
  const clean = <T extends { check: string }>(item: T) => ({ ...item, check: label(item.check) });
  return {
    ...news,
    fresh: news.fresh.map(clean),
    over: news.over.map(clean),
    reminder: news.reminder.map(clean),
    first: news.first.map(({ machine, checks }) => ({
      machine,
      checks: checks.map((check) => ({ ...check, name: label(check.name) })),
    })),
  };
}

export function compose(raw: News, timeZone: string): Mail {
  const news = cleaned(raw);
  const time = (at: number) =>
    new Intl.DateTimeFormat("en-US", {
      timeZone,
      weekday: "short",
      hour: "numeric",
      minute: "2-digit",
    }).format(at);

  const wrong = ({ machine, check, problem }: Item) =>
    check === ""
      ? `${machine} is silent: ${problem.text}. Last report: ${time(problem.since)}`
      : `${machine}, ${check}: ${problem.text}. Since ${time(problem.since)}`;
  const over = ({ machine, check, problem }: Item) => {
    const what = check === "" ? `${machine} reports again` : `${machine}, ${check}`;
    const how = problem.unchecked ? "no longer checked, so it may still be wrong" : "fine again";
    const times = `${time(problem.since)} to ${time(problem.ended ?? problem.since)}`;
    return check === "" ? `${what}. Silent: ${times}` : `${what}: ${how}. Wrong: ${times}`;
  };

  const parts: string[] = [];
  const add = (title: string, lines: string[]) => {
    if (lines.length > 0) parts.push([title, ...lines.map((line) => `- ${line}`)].join("\n"));
  };
  add("Needs you", news.fresh.map(wrong));
  add("Over", news.over.map(over));
  add("Still open", news.reminder.map(wrong));
  add(
    "New",
    news.first.map(({ machine, checks }) => {
      const names = checks.map((check) => check.name).join(", ");
      const bad = checks.filter((check) => check.state !== "ok");
      const lines = bad.map((check) => `\n  Not fine yet: ${check.name}: ${check.text}`);
      return `${machine} reports for the first time. It checks: ${names}${lines.join("")}`;
    }),
  );
  for (const machine of news.enough) {
    parts.push(`This is the last mail about ${machine} today. There were too many.`);
  }
  return { subject: `[entrepot] ${subject(news)}`, text: `${parts.join("\n\n")}\n` };
}

function subject(news: News): string {
  const name = ({ machine, check, problem }: Item) => {
    if (check === "") return `${machine} is silent`;
    return `${machine}: ${check} ${problem.level === "fail" ? "is failing" : "needs a look"}`;
  };
  const kinds: [Item[], (item: Item) => string][] = [
    [news.fresh, name],
    [
      news.over,
      ({ machine, check, problem }) =>
        check === ""
          ? `${machine} reports again`
          : `${machine}: ${check} is ${problem.unchecked ? "no longer checked" : "fine again"}`,
    ],
    [news.reminder, (item) => `still open: ${name(item)}`],
  ];
  for (const [items, one] of kinds) {
    const [item, ...others] = items;
    if (!item) continue;
    // The first is what broke first, or close to it.
    return others.length === 0 ? one(item) : `${one(item)}, and ${others.length} more`;
  }
  return `${news.first.map(({ machine }) => machine).join(", ")} reports now`;
}
