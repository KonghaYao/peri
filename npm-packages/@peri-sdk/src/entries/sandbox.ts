/**
 * Server-side sandbox entry (Node 22.12+ or Bun; not browser/WASM/Edge).
 *
 * Exposes a resource manager for multiple sandbox instances and handles that
 * expose one ready sandbox as a {@link WorkspaceRef} plus an HTTP MCP
 * descriptor. The sandbox implementation is injected by the host as a
 * {@link SandboxAdapter}; the optional {@link createPeriSandboxAdapter}
 * factory launches the native binary only when explicitly selected. Session
 * binding is a caller concern. This entry never records a session or owns its
 * instructions.
 */
export * from "../sandbox/index.js";
