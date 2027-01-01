import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

/** Comments have a line of their own in both files. */
function config(name: string) {
  const text = readFileSync(new URL(`../${name}`, import.meta.url), "utf8");
  return JSON.parse(text.replace(/^\s*\/\/.*$/gm, ""));
}

test("a deploy from main keeps every setting and changes nothing else", () => {
  const { routes: _, vars, send_email, ...example } = config("wrangler.example.jsonc");
  const { unsafe, ...deploy } = config("wrangler.deploy.jsonc");

  assert.deepEqual(deploy, example);
  const settings = [
    ...Object.keys(vars),
    ...send_email.map(({ name }: { name: string }) => name),
  ];
  assert.deepEqual(unsafe, {
    bindings: settings.map((name) => ({ name, type: "inherit" })),
  });
});
