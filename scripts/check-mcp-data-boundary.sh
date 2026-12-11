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
    'peri-acp/src/host/requests/kanban.rs': [
        r'KanbanStore',
        r'\bload_goal\b',
        r'\bload_all_goals\b',
        r'\bstd\s*::\s*fs\b',
    ],
    'peri-tui/src/kit/kanban_snapshot.rs': [r'\bstd\s*::\s*fs\b', r'\.peri/kanban'],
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
for missing in ['peri-middlewares/src/kanban']:
    if (root / missing).exists():
        failures.append(f'{missing}: removed kanban middleware path returned')
# TUI ships only normal `[dependencies]`; dev/build deps are test/build-time and
# cannot create a runtime data path, so they are intentionally ignored.
def normal_dependencies(data):
    """Only runtime `[dependencies]`; dev/build deps never enter the shipped TUI binary."""
    dependencies = dict(data.get('dependencies', {}))
    for target in data.get('target', {}).values():
        if isinstance(target, dict):
            dependencies.update(target.get('dependencies', {}))
    return dependencies


toml_path = root / 'peri-tui/Cargo.toml'
try:
    toml_data = tomllib.loads(toml_path.read_text())
except tomllib.TOMLDecodeError as error:
    failures.append(f'peri-tui/Cargo.toml: invalid TOML: {error}')
else:
    prohibited = {'peri-mcp-cron', 'peri-mcp-workflow', 'peri-mcp-kanban'}
    for dependency in sorted(prohibited & set(normal_dependencies(toml_data))):
        failures.append(
            f'peri-tui/Cargo.toml: forbidden normal dependency: {dependency}'
        )

if failures:
    raise SystemExit('\n'.join(failures))
print('MCP data boundary guards passed')

PYTHON
