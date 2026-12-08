import { expect, test } from "bun:test";
import { join } from "node:path";

function loadServer(secret?: string) {
    return Bun.spawnSync({
        cmd: [
            process.execPath, "--no-env-file", "--no-install", "-e",
            `const { default: server } = await import("./src/server.ts");
             const response = await server.fetch(new Request("http://localhost/health"));
             console.log(await response.text());`,
        ],
        cwd: join(import.meta.dir, ".."),
        env: {
            DAYTONA_API_KEY: "test-daytona-key",
            ...(secret === undefined ? {} : { GITHUB_WEBHOOK_SECRET: secret }),
        },
    });
}

test.each([undefined, "", "   "])("server refuses missing or blank webhook configuration (%p)", (secret) => {
    const result = loadServer(secret);
    expect(result.exitCode).toBe(1);
    expect(result.stderr.toString()).toContain("GITHUB_WEBHOOK_SECRET is required");
});

test("configured server loads and serves its health route", () => {
    const result = loadServer("test-webhook-secret");
    expect(result.exitCode).toBe(0);
    expect(JSON.parse(result.stdout.toString())).toEqual({ status: "ok" });
});
