import type { Transport } from "../transport/types";

const ACP_PROTOCOL_VERSION = 2;

interface AcpInitializeOptions {
    clientName?: string;
    clientVersion?: string;
    /** Peri capability flags declared to the host under `capabilities._meta`. */
    capabilities: Readonly<Record<string, boolean | number>>;
}

/** A queue-backed SDK session requires both ACP v2 and the Peri extension surface. */
export async function initializeAcpClient(transport: Transport, options: AcpInitializeOptions): Promise<void> {
    const initialized = await transport.request<{
        protocolVersion?: number;
        capabilities?: { _meta?: Record<string, unknown> };
    }>("initialize", {
        protocolVersion: ACP_PROTOCOL_VERSION,
        info: { name: options.clientName ?? "peri-sdk", version: options.clientVersion ?? "0.0.0" },
        capabilities: {
            _meta: { ...options.capabilities, "peri.extensions": true },
            elicitation: { form: {}, url: {} },
        },
    });
    if (initialized?.protocolVersion !== ACP_PROTOCOL_VERSION)
        throw new Error("Unsupported ACP protocol version");
    if (initialized.capabilities?._meta?.["peri.eventSchema"] !== 2)
        throw new Error("unsupported_peri_event_schema; supported: [2]");
    if (initialized.capabilities?._meta?.["peri.extensions"] !== true)
        throw new Error("ACP v2 host does not support Peri session extensions. If Peri is unconfigured, run peri --setup.");
}
