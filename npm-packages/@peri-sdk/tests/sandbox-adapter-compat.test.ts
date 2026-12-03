import { expect, test } from "bun:test";
import { createPeriSandboxAdapter, type PeriSandboxStartOptions } from "../src/entries/sandbox";
import type { SandboxAdapter } from "../src/sandbox";

test("peri-sandbox adapter satisfies the SDK SandboxAdapter contract", () => {
  const adapter: SandboxAdapter<PeriSandboxStartOptions> = createPeriSandboxAdapter({
    settingsPath: "/tmp/peri-sandbox/settings.json",
    sandboxesRoot: "/tmp/peri-sandbox/sandboxes",
  });

  expect(typeof adapter.start).toBe("function");
  expect(typeof adapter.deleteData).toBe("function");
});
