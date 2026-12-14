import { signal } from "nsh";
import type { ToolTodo, Usage, ToolEntry } from "../domain";

export const streaming = signal("");
export const liveTools = signal<ToolEntry[]>([]);
export const liveStartedAt = signal(0);
export const liveThought = signal("");
export const livePlan = signal<ToolTodo[]>([]);
export const liveUsage = signal<Usage | undefined>(undefined);
export const status = signal("");
