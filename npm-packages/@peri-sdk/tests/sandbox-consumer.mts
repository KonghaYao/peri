import {
  createPeriSandboxAdapter,
  SandboxManager,
  type PeriSandboxStartOptions,
  type SandboxAdapter,
  type WorkspaceRef,
} from "@peri-code/sdk/sandbox";

const adapter: SandboxAdapter<PeriSandboxStartOptions> = createPeriSandboxAdapter({ binaryPath: "peri-sandbox" });
const manager = new SandboxManager({ adapter });
const handle = await manager.start({ adapterOptions: { profileName: "local" } });
const workspace: WorkspaceRef | null = handle.workspace;
void workspace;
await handle.close();
