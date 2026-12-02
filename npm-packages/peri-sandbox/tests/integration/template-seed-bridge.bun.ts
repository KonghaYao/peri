// 仅供 Rust 的 ignored 实机验收启动。使用独立临时根和 loopback 随机端口。
import { MAX_FILE_REQUEST_BYTES } from '../../src/swarm/files.js';
import { SwarmManager } from '../../src/swarm/manager.js';
import { createSwarmRequestHandler } from '../../src/swarm/server.js';

const root = process.env.PERI_TEST_SEED_ROOT;
const token = process.env.PERI_SWARM_BUN_TOKEN;
if (!root || !token || process.env.PERI_TEST_TEMPLATE_REAL_SANDBOX !== '1')
  throw new Error('模板验收需要显式启用与隔离的测试根');
const manager = new SwarmManager({ root, idleMs: 0 });
const server = Bun.serve({
  hostname: '127.0.0.1',
  port: 0,
  maxRequestBodySize: MAX_FILE_REQUEST_BYTES,
  fetch: createSwarmRequestHandler({ manager, token }),
});
console.log(String(server.port));
process.stdin.resume();
process.stdin.once('end', () => {
  server.stop(true);
  void manager.closeAll().then(
    () => process.exit(0),
    () => process.exit(1),
  );
});
