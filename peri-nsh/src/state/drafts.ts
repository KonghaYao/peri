import { computed } from "nsh";
import { emptyDraft, type Draft } from "../domain";
import { current, dotActive, data, histories, group, busy, change } from "./workspace";

const allSources = computed(() => data().sources);
// The dot draft is keyed by name, not by session id, so no dot identity reaches
// the local workspace snapshot.
export const draftKey = () => (dotActive() ? "dot" : current() ? "t:" + current() : "p:" + group());
export const draft = computed(() => data().drafts[draftKey()] ?? emptyDraft());
export const queued = computed(() => data().queued?.[draftKey()]);
// Text edits leave the references on the draft unchanged. Select them before
// deriving any arrays so each keystroke only invalidates the text input.
const fileIds = computed(() => draft().sources);
export function attachedSources(files: string[]) {
  if (!files.length) return [];
  const ids = new Set(files);
  return allSources().filter((s) => ids.has(s.id) && s.project === sourceGroup());
}
export const attached = computed(() => attachedSources(fileIds()));
export const sourceGroup = () => (dotActive() ? "" : group());
export const model = computed(() => current() ? histories()[current()]?.model || "" : draft().model || "");
export function setModel(id: string) {
  if (current() || busy()) return;
  edit({ model: id.trim() || undefined });
}
export function edit(delta: Partial<Draft>) {
  change({ drafts: { ...data().drafts, [draftKey()]: { ...draft(), ...delta } } });
}
export function toggleDraftSource(id: string) {
  const old = draft().sources;
  edit({ sources: old.includes(id) ? old.filter((x) => x !== id) : [...old, id] });
}
