import { describe, expect, it } from "vitest";

/** Every source file's text, by its path from `src/`. */
const sources = Object.fromEntries(
  Object.entries(
    import.meta.glob<string>("../**/*.{ts,tsx}", {
      query: "?raw",
      import: "default",
      eager: true,
    }),
  ).map(([path, text]) => [
    path.startsWith("../") ? path.slice(3) : `app/${path.slice(2)}`,
    text,
  ]),
);

// `import type` and `export type … from` are gone once compiled, and
// `import()` starts a chunk of its own: neither is what this looks for.
const STATIC_IMPORT =
  /^\s*(?:import|export)\s+(?!type\s)(?:[^"';]*?\sfrom\s+)?"(\.[^"]+)"/gm;

function resolve(from: string, specifier: string): string {
  const path = from.split("/").slice(0, -1);
  for (const part of specifier.split("/")) {
    if (part === "..") path.pop();
    else if (part !== ".") path.push(part);
  }
  const base = path.join("/");
  const file = [base, `${base}.ts`, `${base}.tsx`].find((f) => f in sources);
  // A stylesheet is the only thing here that isn't a module.
  if (!file && !base.endsWith(".css")) {
    throw new Error(`${from} imports ${specifier}, which wasn't found`);
  }
  return file ?? base;
}

/** Everything that is downloaded along with `entry`, itself included. */
function chunkOf(entry: string): string[] {
  const seen = new Set<string>();
  const queue = [entry];
  for (let file = queue.pop(); file !== undefined; file = queue.pop()) {
    if (seen.has(file)) continue;
    seen.add(file);
    for (const [, specifier] of (sources[file] ?? "").matchAll(STATIC_IMPORT)) {
      queue.push(resolve(file, specifier));
    }
  }
  return [...seen];
}

const SUPPORT =
  /^app\/(support|tickets|broadcast)\/|^lib\/(broadcast|emailHtml)/;
const FINANCE = /^app\/finance\//;
const HOUSEHOLD = /^app\/household\/|^lib\/household/;
const ADMIN = /^app\/admin\//;

const matching = (entry: string, parts: RegExp[]) =>
  chunkOf(entry).filter((file) => parts.some((part) => part.test(file)));

describe("what each chunk contains", () => {
  it.each([
    ["app/support/SupportRoutes.tsx", SUPPORT, [FINANCE, HOUSEHOLD, ADMIN]],
    ["app/finance/FinanceRoutes.tsx", FINANCE, [SUPPORT, HOUSEHOLD, ADMIN]],
    ["app/household/HouseholdRoutes.tsx", HOUSEHOLD, [SUPPORT, FINANCE, ADMIN]],
  ])("%s has its own product and no other", (entry, own, others) => {
    // Its pages were followed, so an empty list below means something.
    expect(matching(entry, [own]).length).toBeGreaterThan(10);
    expect(matching(entry, others)).toEqual([]);
  });

  it("the shell has no product", () => {
    expect(chunkOf("app/AppRoute.tsx")).toContain("app/AppShell.tsx");
    expect(
      ["main.tsx", "app/AppRoute.tsx"].flatMap((entry) =>
        matching(entry, [SUPPORT, FINANCE, HOUSEHOLD, ADMIN]),
      ),
    ).toEqual([]);
  });

  it("what is fetched ahead of a product's pages has none of them", () => {
    for (const product of ["support", "finance", "household"]) {
      expect(
        chunkOf(`app/${product}/pageQueries.ts`).filter((f) =>
          f.endsWith(".tsx"),
        ),
      ).toEqual([]);
    }
  });

  it("the admin area has finance's settings forms but not its pages", () => {
    const entry = "app/admin/AdminRoute.tsx";
    expect(matching(entry, [SUPPORT, HOUSEHOLD])).toEqual([]);
    expect(matching(entry, [FINANCE])).toContain(
      "app/finance/FinanceSettingsForm.tsx",
    );
    expect(
      matching(entry, [FINANCE]).filter((f) =>
        /(Page|Routes|pageQueries)\.tsx?$/.test(f),
      ),
    ).toEqual([]);
  });
});
