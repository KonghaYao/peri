// Optional Mini probe. The model learns the removal id from the real tool
// receipt. A trigger counts only when it arrives in a new user message.
import { randomUUID } from 'node:crypto';

export function cronProbe() {
  const prompt = `mini-cron-${randomUUID()}`;
  const invoke = (name, args) => ({
    tool: 'ToolInvoke', arguments: { name: `mcp__peri__cron_${name}`, arguments: args },
  });
  const commands = {
    schedule: invoke('register', { expression: '* * * * *', prompt }),
    unschedule: invoke('remove', {}),
  };
  const status = { registered: false, triggeredAfterMs: 0, removed: false };
  let registeredAt;
  let taskId;

  function observe(messages, messageText) {
    const receipt = messages.findLast((m) => m.role === 'tool' || m.role === 'function');
    const text = messageText(receipt?.content);
    if (!taskId && text.includes(prompt)) {
      const match = text.match(/已注册定时任务 ([0-9a-f-]{36})/);
      if (!match) return;
      taskId = match[1];
      registeredAt = performance.now();
      commands.unschedule.arguments.arguments.id = taskId;
      status.registered = true;
    }
    if (!taskId) return;
    if (text.includes(`Deleted scheduled task ${taskId}`)) status.removed = true;
    const boundary = messages.findLastIndex((m) =>
      m.role === 'assistant' || m.role === 'tool' || m.role === 'function');
    const expected = `Cron task ${taskId} triggered: ${prompt}`;
    if (messages.slice(boundary + 1).some((m) =>
      m.role === 'user' && messageText(m.content).includes(expected))) {
      status.triggeredAfterMs = performance.now() - registeredAt;
    }
  }

  return { commands, status, observe };
}
