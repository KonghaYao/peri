// Packaged builds use a fixed native runner. Source checkouts use the pinned
// NSH development host, anchored to the client tree rather than --cwd.
import { constants } from 'node:fs'
import { access, realpath, stat } from 'node:fs/promises'
import { execFileSync } from 'node:child_process'
import { delimiter, isAbsolute, join, relative, sep } from 'node:path'
import { fileURLToPath } from 'node:url'
import { desktopEnvironment, runCli } from '../bridge/server.mjs'

const root = fileURLToPath(new URL('../', import.meta.url))

async function executable(file) {
  const path = await realpath(file)
  const info = await stat(path)
  if (!info.isFile() || (process.platform !== 'win32' && (info.mode & 0o022))) {
    throw new Error('桌面程序必须是不可由组或其他用户改写的文件')
  }
  await access(path, constants.X_OK)
  return path
}

async function developmentHost() {
  const name = process.platform === 'win32' ? 'nsh.exe' : 'nsh'
  for (const dir of (process.env.PATH ?? '').split(delimiter)) {
    if (!isAbsolute(dir)) continue
    let file
    try {
      file = await executable(join(dir, name))
    } catch (error) {
      if (error.code === 'ENOENT') continue
      throw error
    }
    const version = execFileSync(file, ['--version'], { cwd: root, env: desktopEnvironment(), stdio: 'pipe', encoding: 'utf8', timeout: 5000 })
    if (!/^nsh 0\.9\.0(?:\s|$)/.test(version)) throw new Error('从源码运行桌面应用需要 NSH 0.9.0')
    return { file, args: ['run'], cwd: root }
  }
  throw new Error('请安装 NSH 0.9.0 或使用完整桌面包')
}

async function main() {
  const args = process.argv.slice(2)
  if (args.includes('--help')) {
    console.log('node scripts/desktop.mjs [--cwd DIR] [--offline] [--port 49168]')
    return
  }
  const directory = join(root, 'desktop')
  try {
    await access(directory)
  } catch (error) {
    if (error.code !== 'ENOENT') throw error
    return runCli(args, await developmentHost())
  }
  const key = process.platform + '-' + process.arch
  const target = {
    'linux-x64': 'linux-x64/Peri',
    'win32-x64': 'windows-x64/Peri.exe',
    'darwin-arm64': 'macos-arm64/Peri.app/Contents/MacOS/Peri',
  }[key]
  if (!target) throw new Error('没有此系统的桌面预构建，请使用网页或从源码打包。')
  const file = await executable(join(directory, target))
  const rel = relative(directory, file)
  if (isAbsolute(rel) || rel.split(sep).includes('..')) throw new Error('桌面程序必须位于桌面包内')
  if (key === 'darwin-arm64') {
    try {
      execFileSync('/usr/bin/codesign', ['--verify', '--deep', '--strict', join(directory, 'macos-arm64/Peri.app')], {
        stdio: 'pipe', env: desktopEnvironment(),
      })
    } catch {
      throw new Error('请先在本机完成签名并验签。请阅读 README.md 中的 macOS 说明。')
    }
  }
  await runCli(args, { file, args: [], cwd: root })
}

main().catch((error) => {
  console.error(error.message)
  process.exitCode = 1
})
