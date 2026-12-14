#!/usr/bin/env node
// Local OpenAI-compatible model stub for the S9a1/S9a2 end-to-end runs.
//
// Peri always requests `POST /v1/chat/completions` with `"stream": true`; this
// stub answers with deterministic SSE text so the Swarm gateway's item log can
// be checked end to end without a real model. It recognises Peri's background
// prediction and session-title helpers (identified by their system directives) and
// keeps those calls out of the turn counter.
//
// S9a2 adds one deterministic tool turn per user turn: when the request
// advertises the workspace `Bash` tool and the current turn has no tool result
// yet, the stub emits an OpenAI `delta.tool_calls` stream that runs
// `echo hello-from-swarm > hello.txt` (overridable with PERI_STUB_TOOL_COMMAND).
// The call id is `call_stub_<n>`, the argument object is `{"command": ...}`, and
// `finish_reason` is `tool_calls`. The next main call (which carries the tool
// message) returns the usual text reply. A later user message starts a new
// turn, so the same stub process serves repeated tool turns without a restart.
//
// S9a3b1 makes the tool command a function of the *input*: the last user
// message may carry `[[tool:<name>]]`, resolved against `PERI_STUB_COMMANDS`
// (shell commands or Read, Write and AskUserQuestion requests). The decision is
// stateless and concurrency-safe: a tool call is emitted only while the
// conversation after the directive-bearing user message has no `tool` result
// yet, so several sessions can interleave turns on one stub. The legacy
// `PERI_STUB_TOOL_COMMAND` fallback uses the same per-turn rule for requests
// without a directive.
//
// The SDK session driver supplies a verification code on one turn and asks
// for it on the next. The stub recalls it only from the messages in that
// request, including the first turn's acknowledgement.
//
// The default reply uses the turn's user text (the directive-bearing message
// when present, else the last user message) and the main-call index:
//
//     stub-echo:<sha1(normalized text)[0..12]>#<main call index>
//
// Usage:
//     node peri-swarm/scripts/local_model_stub.mjs
//     PERI_STUB_PORT=9496 node peri-swarm/scripts/local_model_stub.mjs
//     PERI_STUB_COMMANDS='{"write-a":"printf a-content > a.txt"}' \
//       node peri-swarm/scripts/local_model_stub.mjs
//
// Introspection used by the SDK driver:
//     GET  /healthz   -> liveness + call counters
//     GET  /__stats   -> counters and every main-call turn (reply + last user text)
//     POST /__reset   -> zero the counters (repeatable runs)
//
// No dependency, no credential, loopback only.

import crypto from 'node:crypto';
import http from 'node:http';

const HOST = process.env.PERI_STUB_HOST ?? '127.0.0.1';
const PORT = Number(process.env.PERI_STUB_PORT ?? '9496');
const CHUNK_SIZE = Number(process.env.PERI_STUB_CHUNK ?? '6');
const CHUNK_DELAY_MS = Number(process.env.PERI_STUB_CHUNK_DELAY_MS ?? '15');
const MAX_TURNS = 64;
const TOOL_COMMAND = process.env.PERI_STUB_TOOL_COMMAND ?? 'echo hello-from-swarm > hello.txt';
/** Marker of the capability reminder Peri appends as a user message each call. */
const SYSTEM_REMINDER_MARKER = '<system-reminder>';

/** The legacy per-turn fallback is opt-in: it needs the explicit command. */
const TOOL_FALLBACK_ENABLED = process.env.PERI_STUB_TOOL_COMMAND !== undefined;
const DIRECTIVE_PATTERN = /\[\[tool:([A-Za-z0-9._-]+)\]\]/;
const REMEMBER_CODE = /^Remember the verification code ([a-f0-9]{32}) for our next turn\. Acknowledge receipt\.$/;
const RECALL_CODE = 'What verification code did I give you? Reply with the code only.';
const CODE_ACKNOWLEDGEMENT = 'stub-code-saved';

/** A directive selects a shell command or a structured workspace Read/Write call. */
function parseCommands(raw) {
  if (raw === undefined || raw.trim().length === 0) return {};
  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch (error) {
    console.error(`[model-stub] PERI_STUB_COMMANDS is not JSON: ${error.message}`);
    process.exit(2);
  }
  if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) {
    console.error('[model-stub] PERI_STUB_COMMANDS must be a JSON object');
    process.exit(2);
  }
  const commands = {};
  for (const [name, command] of Object.entries(parsed)) {
    const shell = typeof command === 'string' && command.trim().length > 0;
    const file = ['Read', 'Write'].includes(command?.tool)
      && typeof command.arguments?.file_path === 'string'
      && (command.tool === 'Read' || typeof command.arguments.content === 'string');
    const ask = command?.tool === 'AskUserQuestion' && Array.isArray(command.arguments?.questions)
      && command.arguments.questions.length > 0 && command.arguments.questions.length <= 4;
    const expected = command?.expectResult;
    if (!/^[A-Za-z0-9._-]+$/.test(name) || !(shell || file || ask)
        || (expected !== undefined && (typeof expected !== 'string' || !expected))) {
      console.error(`[model-stub] invalid PERI_STUB_COMMANDS entry: ${JSON.stringify(name)}`);
      process.exit(2);
    }
    commands[name] = shell ? { tool: 'Bash', arguments: { command } } : command;
  }
  return commands;
}

const COMMANDS = parseCommands(process.env.PERI_STUB_COMMANDS);
const cron = process.env.PERI_STUB_CRON_CHECK === '1'
  ? (await import('../../scripts/verification/swarm_mini_cron.mjs')).cronProbe()
  : undefined;
if (cron) Object.assign(COMMANDS, cron.commands);

const state = {
  mainCalls: 0,
  helperCalls: 0,
  otherCalls: 0,
  toolCalls: 0,
  turns: [],
  otherRequests: [],
  startedAt: new Date().toISOString(),
};

function reset() {
  state.mainCalls = 0;
  state.helperCalls = 0;
  state.otherCalls = 0;
  state.toolCalls = 0;
  state.turns = [];
  state.otherRequests = [];
  state.startedAt = new Date().toISOString();
}

function messageText(content) {
  if (typeof content === 'string') return content;
  if (Array.isArray(content)) {
    return content
      .map((part) => {
        if (typeof part === 'string') return part;
        if (part && typeof part === 'object') {
          if (typeof part.text === 'string') return part.text;
          if (typeof part.input_text === 'string') return part.input_text;
        }
        return '';
      })
      .join('');
  }
  return '';
}

function messagesOf(body) {
  return Array.isArray(body?.messages) ? body.messages : [];
}

function isBackgroundHelper(body) {
  return messagesOf(body).some((message) =>
    messageText(message?.content).includes('<prediction_directive>') ||
    messageText(message?.content).startsWith('<session_title_directive>'),
  );
}

/** Model-facing names of the tools advertised in this request. */
function toolNames(body) {
  const tools = Array.isArray(body?.tools) ? body.tools : [];
  return tools
    .map((tool) => {
      if (typeof tool?.function?.name === 'string') return tool.function.name;
      if (typeof tool?.name === 'string') return tool.name;
      return '';
    })
    .filter((name) => name.length > 0);
}

/**
 * The workspace tool is exposed directly (`Bash`) when the session workspace is
 * a remote MCP; keep the `mcp__<server>__Bash` fallback for other assemblies.
 */
function workspaceToolName(body, tool) {
  const names = toolNames(body);
  return (
    names.find((name) => name === tool) ??
    names.find((name) => name.endsWith(`__${tool}`)) ??
    (tool === 'Bash' ? names.find((name) => name.toLowerCase().endsWith('bash')) : null) ??
    null
  );
}

function hasToolResult(body) {
  return messagesOf(body).some((message) => message?.role === 'tool' || message?.role === 'function');
}

/**
 * Index of the user message that started the current turn.
 *
 * Peri appends a `<system-reminder>` capability message as the final user
 * message of every request, so the *last* user message is not the turn input.
 * The last user message without that marker is the turn boundary; when there
 * is none, `-1` makes the whole conversation the turn (S9a2 shape).
 */
function currentTurnStart(body) {
  const messages = messagesOf(body);
  for (let index = messages.length - 1; index >= 0; index -= 1) {
    const message = messages[index];
    if (message?.role !== 'user') continue;
    if (messageText(message?.content).includes(SYSTEM_REMINDER_MARKER)) continue;
    return index;
  }
  return -1;
}

/** Whether the current user turn already produced a tool result. */
function toolResultSinceTurnStart(body) {
  return messagesOf(body)
    .slice(currentTurnStart(body) + 1)
    .some((message) => message?.role === 'tool' || message?.role === 'function');
}

/**
 * Whether the *current* turn already ran its tool call. The turn is bounded by
 * the user message that carries the directive, not by the last user message:
 * Peri appends a `<system-reminder>` capability message as the final user
 * message of every request, so "since the last user message" would never see
 * the tool result and would call the tool again forever.
 */
function toolResultSinceDirective(body) {
  const messages = messagesOf(body);
  let directiveIndex = -1;
  for (let index = messages.length - 1; index >= 0; index -= 1) {
    const message = messages[index];
    if (message?.role !== 'user') continue;
    if (DIRECTIVE_PATTERN.test(messageText(message?.content))) {
      directiveIndex = index;
      break;
    }
  }
  if (directiveIndex < 0) return hasToolResult(body);
  return messages
    .slice(directiveIndex + 1)
    .some((message) => message?.role === 'tool' || message?.role === 'function');
}

/** Text of the last user message carrying `[[tool:<name>]]`. */
function directiveTextOf(body) {
  const users = messagesOf(body).filter((message) => message?.role === 'user');
  for (let index = users.length - 1; index >= 0; index -= 1) {
    const text = messageText(users[index]?.content);
    if (DIRECTIVE_PATTERN.test(text)) return text;
  }
  return null;
}

/** `[[tool:<name>]]` in a user message selects the tool command. */
function directiveOf(text) {
  const match = DIRECTIVE_PATTERN.exec(text);
  return match === null ? null : match[1];
}

function lastUserText(body) {
  const users = messagesOf(body).filter((message) => message?.role === 'user');
  return users.length > 0 ? messageText(users[users.length - 1]?.content) : '';
}

function recalledCode(messages, turnStart) {
  let sawAcknowledgement = false;
  for (let index = turnStart - 1; index >= 0; index -= 1) {
    const message = messages[index];
    const text = messageText(message?.content).trim();
    if (message?.role === 'assistant' && text === CODE_ACKNOWLEDGEMENT) {
      sawAcknowledgement = true;
    }
    if (message?.role === 'user' && !text.includes(SYSTEM_REMINDER_MARKER)) {
      return sawAcknowledgement ? REMEMBER_CODE.exec(text)?.[1] : undefined;
    }
  }
}

function replyFor(text, index) {
  const normalized = text.trim().replace(/\s+/g, ' ');
  const digest = crypto.createHash('sha1').update(normalized).digest('hex').slice(0, 12);
  return `stub-echo:${digest}#${index}`;
}

function chunksOf(text) {
  const chunks = [];
  for (let offset = 0; offset < text.length; offset += CHUNK_SIZE) {
    chunks.push(text.slice(offset, offset + CHUNK_SIZE));
  }
  return chunks;
}

function completionChunk({ id, model, delta, finishReason }) {
  return {
    id,
    object: 'chat.completion.chunk',
    created: Math.floor(Date.now() / 1000),
    model,
    choices: [
      {
        index: 0,
        delta,
        ...(finishReason ? { finish_reason: finishReason } : {}),
      },
    ],
  };
}

function sendJson(response, status, body) {
  const encoded = JSON.stringify(body);
  response.writeHead(status, {
    'content-type': 'application/json',
    'content-length': Buffer.byteLength(encoded),
  });
  response.end(encoded);
}

function sendCompletion(response, { id, model, text }) {
  sendJson(response, 200, {
    id,
    object: 'chat.completion',
    created: Math.floor(Date.now() / 1000),
    model,
    choices: [
      { index: 0, message: { role: 'assistant', content: text }, finish_reason: 'stop' },
    ],
    usage: { prompt_tokens: 0, completion_tokens: 0, total_tokens: 0 },
  });
}

function sendToolCallCompletion(response, { id, model, callId, toolName, argumentsText }) {
  sendJson(response, 200, {
    id,
    object: 'chat.completion',
    created: Math.floor(Date.now() / 1000),
    model,
    choices: [
      {
        index: 0,
        message: {
          role: 'assistant',
          content: null,
          tool_calls: [
            {
              id: callId,
              type: 'function',
              function: { name: toolName, arguments: argumentsText },
            },
          ],
        },
        finish_reason: 'tool_calls',
      },
    ],
    usage: { prompt_tokens: 0, completion_tokens: 0, total_tokens: 0 },
  });
}

// Opt into the OpenAI usage-only chunk for metering tests. Other probes rely
// on the default stream ending without any provider usage report.
function endStream(response, id, model) {
  if (process.env.PERI_STUB_STREAM_USAGE === '1') {
    const chunk = {
      id,
      object: 'chat.completion.chunk',
      created: Math.floor(Date.now() / 1000),
      model,
      choices: [],
      usage: { prompt_tokens: 37, completion_tokens: 5, total_tokens: 42 },
    };
    response.write(`data: ${JSON.stringify(chunk)}\n\n`);
  }
  response.end('data: [DONE]\n\n');
}

/**
 * OpenAI chat-completions streaming shape for one tool call: the first chunk
 * carries `id`/`type`/`name`, the second carries the full argument string, and
 * the terminal chunk sets `finish_reason: "tool_calls"`.
 */
async function sendToolCallSse(response, { id, model, callId, toolName, argumentsText }) {
  response.writeHead(200, {
    'content-type': 'text/event-stream',
    'cache-control': 'no-cache',
    connection: 'keep-alive',
    'x-accel-buffering': 'no',
  });
  response.flushHeaders?.();

  response.write(
    `data: ${JSON.stringify(
      completionChunk({
        id,
        model,
        delta: {
          role: 'assistant',
          tool_calls: [
            {
              index: 0,
              id: callId,
              type: 'function',
              function: { name: toolName, arguments: '' },
            },
          ],
        },
      }),
    )}\n\n`,
  );
  if (CHUNK_DELAY_MS > 0) await new Promise((resolve) => setTimeout(resolve, CHUNK_DELAY_MS));
  response.write(
    `data: ${JSON.stringify(
      completionChunk({
        id,
        model,
        delta: {
          tool_calls: [{ index: 0, function: { arguments: argumentsText } }],
        },
      }),
    )}\n\n`,
  );
  response.write(
    `data: ${JSON.stringify(
      completionChunk({ id, model, delta: {}, finishReason: 'tool_calls' }),
    )}\n\n`,
  );
  endStream(response, id, model);
}

async function sendSse(response, { id, model, text }) {
  response.writeHead(200, {
    'content-type': 'text/event-stream',
    'cache-control': 'no-cache',
    connection: 'keep-alive',
    'x-accel-buffering': 'no',
  });
  response.flushHeaders?.();

  const chunks = chunksOf(text);
  for (let index = 0; index < chunks.length; index += 1) {
    const delta = index === 0
      ? { role: 'assistant', content: chunks[index] }
      : { content: chunks[index] };
    response.write(`data: ${JSON.stringify(completionChunk({ id, model, delta }))}\n\n`);
    if (CHUNK_DELAY_MS > 0 && index + 1 < chunks.length) {
      await new Promise((resolve) => setTimeout(resolve, CHUNK_DELAY_MS));
    }
  }
  response.write(
    `data: ${JSON.stringify(
      completionChunk({ id, model, delta: {}, finishReason: 'stop' }),
    )}\n\n`,
  );
  endStream(response, id, model);
}

async function handleChat(_request, response, body) {
  const model = typeof body.model === 'string' ? body.model : 'unknown-model';
  const stream = body.stream !== false;

  if (isBackgroundHelper(body)) {
    state.helperCalls += 1;
    const id = `chatcmpl-stub-helper-${state.helperCalls}`;
    console.error(
      `[model-stub] helper call #${state.helperCalls} model=${model} messages=${messagesOf(body).length}`,
    );
    if (stream) return sendSse(response, { id, model, text: 'stub-helper' });
    return sendCompletion(response, { id, model, text: 'stub-helper' });
  }

  if (messagesOf(body).length === 0) {
    state.otherCalls += 1;
    state.otherRequests.push({ model, reason: 'no messages', at: new Date().toISOString() });
    const id = `chatcmpl-stub-other-${state.otherCalls}`;
    if (stream) return sendSse(response, { id, model, text: 'stub-empty' });
    return sendCompletion(response, { id, model, text: 'stub-empty' });
  }

  state.mainCalls += 1;
  const index = state.mainCalls;
  const directiveText = directiveTextOf(body);
  const messages = messagesOf(body);
  cron?.observe(messages, messageText);
  const turnStart = currentTurnStart(body);
  const turnText = messageText(messages[turnStart]?.content).trim();
  const rememberingCode = REMEMBER_CODE.test(turnText);
  const recallingCode = turnText === RECALL_CODE;
  // The reply digest follows the turn's own directive text, not the trailing
  // `<system-reminder>` user message (which is identical for every turn).
  const userText = rememberingCode || recallingCode ? turnText : directiveText ?? lastUserText(body);
  const directive = directiveText === null ? null : directiveOf(directiveText);
  const directiveCommand = directive === null ? undefined : COMMANDS[directive];
  const toolName = workspaceToolName(body, directiveCommand?.tool ?? 'Bash');
  if (directive !== null && directiveCommand === undefined) {
    state.otherCalls += 1;
    state.otherRequests.push({
      model,
      reason: `unknown tool directive ${directive}`,
      at: new Date().toISOString(),
    });
    console.error(`[model-stub] main call #${index} unknown tool directive ${directive}`);
    return sendJson(response, 400, { error: { message: `unknown tool directive: ${directive}` } });
  }
  if (directiveCommand !== undefined && toolName === null) {
    state.otherCalls += 1;
    state.otherRequests.push({
      model,
      reason: `tool directive ${directive} without a ${directiveCommand.tool} tool`,
      at: new Date().toISOString(),
    });
  }
  // S9a3b1: a directive is a per-turn tool request and stays enabled for every
  // turn of every session. The legacy path applies the same per-turn rule: one
  // tool call per user message, no process restart needed.
  const directiveTurn =
    directiveCommand !== undefined && toolName !== null && !toolResultSinceDirective(body);
  const legacyTurn =
    TOOL_FALLBACK_ENABLED && toolName !== null && !toolResultSinceTurnStart(body);
  if (directiveTurn || (directiveCommand === undefined && legacyTurn)) {
    state.toolCalls += 1;
    const callId = `call_stub_${index}`;
    const argumentsText = JSON.stringify(directiveTurn ? directiveCommand.arguments : { command: TOOL_COMMAND });
    state.turns.push({
      n: index,
      kind: 'tool_call',
      toolName,
      callId,
      arguments: argumentsText,
      directive,
      toolNames: toolNames(body),
      lastUserText: userText.slice(0, 400),
      messageCount: messagesOf(body).length,
      stream,
      at: new Date().toISOString(),
    });
    if (state.turns.length > MAX_TURNS) state.turns.shift();
    console.error(
      `[model-stub] main call #${index} model=${model} tool=${toolName} arguments=${argumentsText}`,
    );
    const id = `chatcmpl-stub-tool-${index}`;
    if (stream) return sendToolCallSse(response, { id, model, callId, toolName, argumentsText });
    return sendToolCallCompletion(response, { id, model, callId, toolName, argumentsText });
  }

  let reply = replyFor(userText, index);
  if (rememberingCode) reply = CODE_ACKNOWLEDGEMENT;
  if (recallingCode) reply = recalledCode(messages, turnStart) ?? 'stub-history-missing';
  state.turns.push({
    n: index,
    kind: 'final',
    reply,
    directive,
    lastUserText: userText.slice(0, 400),
    toolNames: toolNames(body),
    toolResultSeen: hasToolResult(body),
    // Keep user answers out of the diagnostic endpoint. Check only the tool
    // result on this turn, never a previous reply or the user's own prompt.
    ...(directiveCommand?.expectResult ? {
      resultMatches: messages.slice(turnStart + 1).some((message) =>
        (message?.role === 'tool' || message?.role === 'function')
          && messageText(message.content).includes(directiveCommand.expectResult)),
    } : {}),
    messageCount: messagesOf(body).length,
    stream,
    at: new Date().toISOString(),
  });
  if (state.turns.length > MAX_TURNS) state.turns.shift();
  console.error(
    `[model-stub] main call #${index} model=${model} messages=${messagesOf(body).length} reply=${reply}`,
  );
  const id = `chatcmpl-stub-main-${index}`;
  if (stream) return sendSse(response, { id, model, text: reply });
  return sendCompletion(response, { id, model, text: reply });
}

function readBody(request) {
  return new Promise((resolve, reject) => {
    const parts = [];
    request.on('data', (chunk) => {
      parts.push(chunk);
      if (parts.reduce((total, part) => total + part.length, 0) > 8 * 1024 * 1024) {
        reject(new Error('request body too large'));
        request.destroy();
      }
    });
    request.on('end', () => {
      const raw = Buffer.concat(parts).toString('utf8');
      if (raw.length === 0) return resolve({});
      try {
        resolve(JSON.parse(raw));
      } catch (error) {
        reject(error);
      }
    });
    request.on('error', reject);
  });
}

const server = http.createServer(async (request, response) => {
  const url = new URL(request.url ?? '/', `http://${HOST}:${PORT}`);

  if (request.method === 'GET' && url.pathname === '/healthz') {
    return sendJson(response, 200, {
      status: 'ok',
      mainCalls: state.mainCalls,
      helperCalls: state.helperCalls,
      otherCalls: state.otherCalls,
      toolCalls: state.toolCalls,
    });
  }
  if (request.method === 'GET' && url.pathname === '/__stats') {
    return sendJson(response, 200, {
      startedAt: state.startedAt,
      mainCalls: state.mainCalls,
      helperCalls: state.helperCalls,
      otherCalls: state.otherCalls,
      toolCalls: state.toolCalls,
      directives: Object.keys(COMMANDS),
      cron: cron?.status,
      turns: state.turns,
      otherRequests: state.otherRequests,
    });
  }
  if (request.method === 'POST' && url.pathname === '/__reset') {
    reset();
    return sendJson(response, 200, { reset: true });
  }
  if (request.method !== 'POST' || url.pathname !== '/v1/chat/completions') {
    return sendJson(response, 404, { error: { message: 'not found', path: url.pathname } });
  }

  try {
    const body = await readBody(request);
    await handleChat(request, response, body);
  } catch (error) {
    console.error(`[model-stub] rejected request: ${error.message}`);
    if (!response.headersSent) {
      sendJson(response, 400, { error: { message: error.message } });
    } else {
      response.end();
    }
  }
});

server.listen(PORT, HOST, () => {
  console.error(`[model-stub] listening on http://${HOST}:${PORT}/v1/chat/completions`);
});
