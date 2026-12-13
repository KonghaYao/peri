import { batch } from "nsh";
import { api } from "./api";
import { activeThread, busy, close, current, dotLoading, dotSession, fail, tell } from "./store";
import { loadHistory } from "./history";

export const dotTemplates = [
  "审查最近的改动，按优先级列出发现与验证步骤。",
  "先制定实现计划，标出各阶段的验收标准。",
  "根据已选来源整理摘要，标明暂时没有证据的结论。",
];

// The bridge owns the dot session id. Opening dot only asks the server which
// session this working directory uses, then reads its history from Peri.
export async function openDot() {
  if (activeThread() || busy()) return tell("请先等待当前操作完成，或停止生成");
  if (dotLoading()) return;
  dotLoading.set(true);
  try {
    const result = await api<{ sessionId: string; recovered?: boolean }>("dot", {});
    if (!result?.sessionId) throw Error("Peri 未返回 dot 会话标识");
    batch(() => {
      dotSession.set(result.sessionId);
      current.set(result.sessionId);
      close();
    });
    if (result.recovered) tell("dot 会话已失效，已新建");
    await loadHistory(result.sessionId);
  } catch (e) {
    fail(e);
  } finally {
    dotLoading.set(false);
  }
}
