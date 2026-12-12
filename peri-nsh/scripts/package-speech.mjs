// Build in a fresh staging directory. The standard client keeps its zero-crate build.
import { execFileSync } from 'node:child_process'
import {
  copyFileSync,
  cpSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  writeFileSync,
} from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('../', import.meta.url))
const prepare = process.argv[2] === '--prepare'
const mac = process.platform === 'darwin' && process.arch === 'arm64'
if (process.argv.length > (prepare ? 3 : 2) || (process.argv[2] && !prepare)) {
  throw new Error('用法  node scripts/package-speech.mjs [--prepare]')
}
if (!prepare && !mac && process.platform !== 'win32') {
  throw new Error('原生听写需要 Apple Silicon Mac 或 Windows。只生成源码可用 --prepare。')
}
const config = JSON.parse(readFileSync(join(root, 'nsh.json'), 'utf8'))
config.dependencies = { ...config.dependencies, 'nsh-extra': { version: '=0.9.0', features: ['speech'] } }
if (config.capabilities) config.capabilities.speech = true
config.macos ??= {}
config.macos.infoPlist = {
  ...config.macos.infoPlist,
  NSMicrophoneUsageDescription: '在你点击开始听写后使用麦克风。',
  NSSpeechRecognitionUsageDescription: '把语音转成可编辑的文字，等待你确认后插入草稿。',
}

mkdirSync(join(root, '.nsh'), { recursive: true })
const out = mkdtempSync(join(root, '.nsh', 'speech-'))
const copy = (from, to = from) => copyFileSync(join(root, from), join(out, to))
for (const file of readdirSync(root)) {
  if (/\.tsx?$/.test(file) || file === 'tsconfig.json') copy(file)
}
cpSync(join(root, 'ui'), join(out, 'ui'), { recursive: true })
copy('scripts/Voice.tsx.in', 'ui/Voice.tsx')
copy('scripts/Voice.test.tsx.in', 'Voice.test.tsx')
copy('scripts/speech.lock.in', 'nsh.lock')
mkdirSync(join(out, 'scripts'))
copy('scripts/package-macos.sh')
cpSync(join(root, 'bridge'), join(out, 'bridge'), { recursive: true })
writeFileSync(join(out, 'nsh.json'), JSON.stringify(config, null, 2) + '\n')
console.log('听写版源码', out)
if (!prepare) {
  const run = (cmd, args) => execFileSync(cmd, args, { cwd: out, stdio: 'inherit' })
  if (mac) run('/bin/bash', ['scripts/package-macos.sh'])
  else run('nsh.exe', ['package', '--target', 'windows'])
}
