// The release bundle carries the platform runners next to its web distribution.
// Do not infer the executable from the user's workspace or from a network request.
import { constants } from 'node:fs'
import { access } from 'node:fs/promises'
import { execFileSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { runCli } from '../bridge/server.mjs'

const path = (name) => fileURLToPath(new URL('../desktop/' + name, import.meta.url))

async function main() {
  const args = process.argv.slice(2)
  if (args.includes('--help')) {
    console.log('node scripts/desktop.mjs [--cwd DIR] [--peri EXE] [--port 49168]')
    return
  }
  const key = process.platform + '-' + process.arch
  const target = {
    'linux-x64': 'linux-x64/Peri',
    'win32-x64': 'windows-x64/Peri.exe',
    'darwin-arm64': 'macos-arm64/Peri.app/Contents/MacOS/Peri',
  }[key]
  if (!target) throw new Error('没有此系统的桌面预构建，请使用网页或从源码打包。')
  const executable = path(target)
  try {
    await access(executable, constants.X_OK)
  } catch {
    throw new Error('未找到可执行的桌面应用，请解压完整桌面包。也可运行 node bridge/server.mjs 使用网页。')
  }
  if (key === 'darwin-arm64') {
    try {
      execFileSync('/usr/bin/codesign', ['--verify', '--deep', '--strict', path('macos-arm64/Peri.app')], {
        stdio: 'pipe',
      })
    } catch {
      throw new Error('请先在本机完成签名并验签。请阅读 README.md 中的 macOS 说明。')
    }
  }
  await runCli([...args, '--desktop', executable, '--launch'])
}

main().catch((error) => {
  console.error(error.message)
  process.exitCode = 1
})
