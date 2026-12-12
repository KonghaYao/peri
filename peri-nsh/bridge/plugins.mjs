import { failure } from './transport-rpc.mjs'

export const pluginScope = (scope) => scope === 'user' || scope === 'project' || scope === 'local'
export const installationKey = (id, scope) => scope + ':' + id

// Keep paths, hooks, MCP definitions, options and management errors on the host.
export function installationRecords(rows, pending) {
  if (!Array.isArray(rows)) throw failure('PERI_PROTOCOL', 'Peri 未返回插件列表')
  const seen = new Map()
  return rows.map((row) => {
    if (
      typeof row?.name !== 'string' ||
      !row.name.trim() ||
      (row.marketplace != null && typeof row.marketplace !== 'string') ||
      typeof row.enabled !== 'boolean'
    ) {
      throw failure('PERI_PROTOCOL', 'Peri 返回的插件记录无效')
    }
    const id = row.marketplace ? row.name + '@' + row.marketplace : row.name
    const scope = pluginScope(row.install_scope) ? row.install_scope : null
    const key = installationKey(id, scope)
    const entry = {
      id,
      scope,
      name: row.name,
      enabled: row.enabled,
      nextEnabled: pending.get(key) ?? row.enabled,
      description: typeof row.description === 'string' ? row.description : '',
      version: typeof row.version === 'string' ? row.version : '',
      toggleSupported: scope !== null && row.toggle_supported === true,
    }
    // The toggle protocol cannot distinguish duplicate installations with
    // the same ID and scope. Keep all visible, and make every match read-only.
    const previous = seen.get(key)
    if (previous) {
      previous.toggleSupported = false
      entry.toggleSupported = false
    } else seen.set(key, entry)
    return entry
  })
}

// Only prompt selection merges scopes. It sends one plugin ID to the host.
export function turnChoices(installations) {
  const choices = new Map()
  for (const item of installations) {
    const previous = choices.get(item.id)
    if (!previous) choices.set(item.id, item)
    else
      choices.set(item.id, {
        id: item.id,
        name: item.name,
        description: item.id + ' · 已安装在多个位置，按插件 ID 统一选择',
        scope: null,
        version: '',
        toggleSupported: false,
        enabled: previous.enabled || item.enabled,
        nextEnabled: previous.nextEnabled || item.nextEnabled,
      })
  }
  return [...choices.values()]
}
