import { batch } from "nsh";
import { api } from "../client/api";
import { activeThread, busy, current, dotLoading, dotSession, epoch } from "../state/workspace";
import { close, fail, tell, visit } from "../state/shell";
import { loadHistory } from "./turn";

export const dotTemplates = [
  "审查最近的改动，按优先级列出发现与验证步骤。",
  "先制定实现计划，标出各阶段的验收标准。",
  "根据已选来源整理摘要，标明暂时没有证据的结论。",
];

// The bridge owns the dot session id. Opening dot only asks the server which
// session this working directory uses, then reads its history from Peri.
export async function openDot() {
  if (activeThread()) {
    if (!dotSession()) return tell("请先结束当前回合，再创建 dot 会话");
    current.set(dotSession());
    close();
    if (activeThread() !== dotSession()) await loadHistory(dotSession(), true);
    return;
  }
  if (busy()) return tell("请先等待当前操作完成");
  const generation = epoch(), page = visit();
  const valid = () => epoch() === generation && page === visit();
  if (dotLoading()) return;
  busy.set(true);
  dotLoading.set(true);
  try {
    const result = await api<{ sessionId: string; recovered?: boolean }>("dot", {});
    if (!valid()) return;
    if (!result?.sessionId) throw Error("Peri 未返回 dot 会话标识");
    batch(() => {
      dotSession.set(result.sessionId);
      current.set(result.sessionId);
      close();
    });
    if (result.recovered) tell("dot 会话已失效，已新建");
    await loadHistory(result.sessionId, true);
  } catch (e) {
    if (valid()) fail(e);
  } finally {
    dotLoading.set(false);
    busy.set(false);
  }
}
