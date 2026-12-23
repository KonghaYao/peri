#!/usr/bin/env bash
set -euo pipefail
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
python3 - "$repo_root" <<'PYTHON'
"""Guard the known MCP → Host escape hatches; wire regressions verify behavior."""
from pathlib import Path
import sys
import re
import tomllib

root = Path(sys.argv[1])
checks = {
    'peri-acp/src/host/requests/cron.rs': [r'\.list_tasks\(', r'\.toggle\(', r'\.remove\(', r'downcast'],
    'peri-acp/src/session/session_cron_bridge.rs': [r'scheduler\.subscribe', r'CronSchedulerPort'],
    'peri-agent/src/session/exec/stage_builder/session_setup.rs': [r'scheduler\.subscribe'],
    'peri-acp/src/host/workflow_consumer.rs': [r'Arc<WorkflowRuntime>', r'runtime\.(tasks|run_capacity|subscribe|set_consumer_ready)\('],
    'peri-acp/src/host/workflow_projection.rs': [r'WorkflowRuntime', r'\.registry\(', r'\.bg_registry\('],
    'peri-acp/src/host/workspace.rs': [r'set_bg_registry\(self\.task_manager\(\)\)'],
    'peri-acp/src/host/workspace/session_environment.rs': [r'set_bg_registry\(self\.task_manager\(\)\)'],
    'peri-acp/src/host/workspace_workflow.rs': [r'set_bg_registry\(self\.task_manager\(\)\)'],
}
failures = []
for name, patterns in checks.items():
    source = (root / name).read_text()
    for pattern in patterns:
        if re.search(pattern, source, re.M):
            failures.append(f'{name}: forbidden MCP data bypass: {pattern}')
for base in ['peri-acp/src', 'peri-agent/src']:
    for path in (root / base).rglob('*.rs'):
        if 'test' not in path.name and re.search(r'\bWorkflowNotifications\b', path.read_text()):
            failures.append(f'{path.relative_to(root)}: removed broadcast data path returned')
# Peri must not link the Board SDK or reopen the obsolete private database.
for base in ['peri-acp/src', 'peri-agent/src', 'peri-tui/src', 'peri-middlewares/src']:
    for path in (root / base).rglob('*.rs'):
        if 'test' in path.name:
            continue
        source = path.read_text()
        if re.search(r'\b(?:rs_board|LocalBoard|ClaimProof|KanbanStore)\b|kanban://snapshot', source):
            failures.append(f'{path.relative_to(root)}: direct board data access')
for missing in ['peri-acp/src/host/requests/board.rs', 'peri-acp/src/host/board_consumer.rs',
                'peri-middlewares/src/mcp/board.rs', 'peri-tui/src/kit/board.rs', 'mcp-packages/board', 'peri-middlewares/src/kanban', 'mcp-packages/kanban', 'peri-acp/src/host/requests/kanban.rs',
                'peri-tui/src/kit/kanban_snapshot.rs', 'peri-tui/src/kit/panels/kanban.rs']:
    if (root / missing).exists():
        failures.append(f'{missing}: removed Board implementation returned')
# TUI ships only normal `[dependencies]`; dev/build deps are test/build-time and
# cannot create a runtime data path, so they are intentionally ignored.
def normal_dependencies(data):
    """Only runtime `[dependencies]`; dev/build deps never enter the shipped TUI binary."""
    dependencies = dict(data.get('dependencies', {}))
    for target in data.get('target', {}).values():
        if isinstance(target, dict):
            dependencies.update(target.get('dependencies', {}))
    return dependencies


paths = [*root.glob('peri-*/Cargo.toml'), *root.glob('mcp-packages/*/Cargo.toml')]
for path in paths:
    try:
        manifest = tomllib.loads(path.read_text())
    except tomllib.TOMLDecodeError as error:
        failures.append(f'{path.relative_to(root)}: invalid TOML: {error}')
        continue
    prohibited = {'rs-board', 'peri-mcp-kanban', 'peri-mcp-board', 'board-mcp'}
    if path.parent.name == 'peri-tui':
        prohibited.update({'peri-mcp-cron', 'peri-mcp-workflow'})
    for name, spec in normal_dependencies(manifest).items():
        package = spec.get('package', name) if isinstance(spec, dict) else name
        if package in prohibited:
            failures.append(f'{path.relative_to(root)}: forbidden normal dependency: {package}')

if failures:
    raise SystemExit('\n'.join(failures))
print('MCP data boundary guards passed')

PYTHON
