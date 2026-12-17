<div align="center">

<img src="images/img_peri_black_marble_banner_s03.webp" alt="Peri Code — All Coding for you." width="960">

# Peri Code

### All Coding for you.

A native Rust coding agent for macOS, Linux, and Windows.<br>
Bring an Anthropic or OpenAI-compatible endpoint.

[**Get started ↓**](#get-started) · [User guide (简体中文)](https://konghayao.github.io/peri-cool/) · [Releases](https://github.com/KonghaYao/peri/releases)

</div>

---

<div align="center">

**AGENTS, WORKING TOGETHER**

Plan delivery. Coordinate agents. Delegate tasks.

</div>

<table>
<tr>
<td width="50%" valign="top">
<h3>01 / Ultracode</h3>
<strong>Work as a team.</strong>
<p>Run agents in parallel, choose their models, and track progress.</p>
<code>/ultracode</code>
</td>
<td width="50%" valign="top">
<h3>02 / Multitask <small>(Built-in)</small></h3>
<strong>Delegate and keep talking.</strong>
<p>Let agents work in the background while you stay in control.</p>
<code>/multitask</code>
</td>
</tr>
</table>

<table>
<tr>
<td colspan="2">
<h3>🔌 MCP Plus</h3>
<strong>More than tools.</strong>
<p>Load remote skills and agents on demand.</p>
</td>
</tr>
<tr>
<td width="50%" valign="top">
<h3>🛠️ MetaHarness</h3>
<strong>Make the agent yours.</strong>
<p>Customize prompts, capabilities, and built-in agents.</p>
</td>
<td width="50%" valign="top">
<h3>🧩 MCP Apps</h3>
<strong>Connect interactive apps.</strong>
<p>Use apps in a compatible ACP host, with Peri's tool permissions.</p>
</td>
</tr>
<tr>
<td valign="top">
<h3>📄 Artifacts</h3>
<strong>Share your results.</strong>
<p>Publish HTML or Markdown reports as public links.</p>
</td>
<td valign="top">
<h3>⏱️ Goals &amp; Automation</h3>
<strong>Keep the work moving.</strong>
<p>Track goals across turns and schedule recurring tasks while Peri runs.</p>
</td>
</tr>
</table>

<div align="center">

**The essentials, included.**

Streaming Markdown · Compaction · Langfuse<br>
Skills & hooks · Plugins · Model profiles<br>
Rewind · Fork · Resume<br>
**Terminal · Headless · ACP**

</div>

## Get started

The install scripts select the highest stable `agent-vX.Y.Z` release by default, not a build of the current branch. The current agent archive includes the CLI and its resource sidecar, not Swarm Mini, the NSH client or the Sandbox service. Set `PERI_INSTALL_VERSION` to a full tag from [Releases](https://github.com/KonghaYao/peri/releases) to install that version. The scripts verify the release archive against its published SHA-256 checksum.

**macOS / Linux**

```bash
curl -fsSL https://raw.githubusercontent.com/konghayao/peri/main/scripts/install.sh | bash
```

If direct GitHub downloads fail, this optional mirror supplies both the download and release API endpoints (中国大陆用户可选)：

```bash
# The mirror is third-party; do not forward GitHub credentials to it.
curl -fsSL https://github-proxy-5ad00a.netlify.app/konghayao/peri/raw/main/scripts/install.sh \
  | GITHUB_PROXY=https://github-proxy-5ad00a.netlify.app \
    GITHUB_API_PROXY=https://github-proxy-5ad00a.netlify.app/api \
    GITHUB_TOKEN= \
    bash
```

**Windows PowerShell**

```powershell
irm https://raw.githubusercontent.com/konghayao/peri/main/scripts/install.ps1 | iex
```

If direct GitHub downloads fail, the same optional mirror applies on Windows (中国大陆用户可选). The mirror variables are cleared after the install, so a later `peri update` cannot inherit them and forward credentials to the mirror.

```powershell
# The mirror is third-party; do not forward GitHub credentials to it.
$env:GITHUB_PROXY = "https://github-proxy-5ad00a.netlify.app"
$env:GITHUB_API_PROXY = "https://github-proxy-5ad00a.netlify.app/api"
Remove-Item Env:GITHUB_TOKEN -ErrorAction SilentlyContinue
try {
  irm https://github-proxy-5ad00a.netlify.app/konghayao/peri/raw/main/scripts/install.ps1 | iex
} finally {
  # Keep the session clean so a later `peri update` cannot inherit the mirror.
  Remove-Item Env:GITHUB_PROXY, Env:GITHUB_API_PROXY -ErrorAction SilentlyContinue
}
```

For a script-managed install, `peri update --use-proxy` (cross-platform) updates through this same mirror on macOS, Linux, and Windows. With mise, use mise to manage updates.

Also installable with [mise](https://mise.jdx.dev/) through the `github:KonghaYao/peri` tool;
set `version_prefix = "agent-v"` to strip the release tag prefix.

The example below pins [Sandbox v0.2.1](https://github.com/KonghaYao/peri/releases/tag/peri-sandbox-v0.2.1), which may differ from the current branch. The sandbox execution binary (`peri-sandbox`) uses a **separate mise tool alias** on the same github backend — see [peri-sandbox-service/README.md](peri-sandbox-service/README.md#安装mise):

```toml
[tool_alias]
peri-sandbox = "github:KonghaYao/peri"

[tools.peri-sandbox]
version = "0.2.1"
version_prefix = "peri-sandbox-v"
matching = "peri-sandbox-"
```

```bash
mise use -g peri-sandbox@0.2.1
mise install
peri-sandbox --help
```

For managed `serve` or `doctor`, configure the shared secret `PERI_SWARM_BUN_TOKEN` first, even on loopback. For a local workspace, follow the [local Sandbox instructions](peri-sandbox-service/README.md#在本机启动一个工作区) and check that the installed version supports `run`.

Follow the installer's PATH instructions and run Peri from your project directory. If no usable model provider is configured, the interactive setup wizard opens before your first session.

```bash
peri --permission-mode default  # Interactive session with approval prompts when policy requires
peri -c                         # Continue the most recent session in this directory
peri -p "Summarize this project" # Run a non-interactive task and exit
peri update                     # Update a script-managed installation
```

Choose the entry point that fits your work:

- **Coordinate local tasks in the TUI.** Enable `coordinator-v1` (off by default) under `/config` and start a **new local session**. The Coordinator posts a plan to the embedded Board. Click anywhere on its header above the composer to inspect tasks, discussions, members and inbox. Click again to collapse it. In a task discussion, click **Reply**, type `@alice` followed by a question for Alice, then click **Send**. Use the exact employee name from **Members**. Plain text goes to the thread without addressing that employee. `/tasks` and `/workflows` show separate background tasks and workflow runs. [Coordinator scope and verification](docs/design/35-coordinator-board.md)
- **Use a local gateway or desktop/web UI.** Follow the [Swarm Mini guide](docs/reference/swarm-mini.md) or [NSH setup](https://github.com/KonghaYao/peri-nsh/blob/main/README.md). NSH uses Mini, not the CLI's stdio server.
- **Rehearse a Cluster deployment.** The [single-host Compose stack](deploy/README.md) runs Swarm replicas behind nginx with PostgreSQL, OpenObserve, a sandbox service, and an LLM gateway.

Without an explicit permission mode, the default is Bypass. Headless `-p` does not show approval prompts. Permission modes are not OS sandboxing; use an isolated workspace when running untrusted projects.

<details>
<summary><strong>Configuration & runtime notes</strong></summary>

- Use `/login` to manage providers, `/model` to configure and select model profiles, and `/threads` to browse saved sessions.
- By default, global settings are in `~/.peri/settings.json` and the local session database is `~/.peri/threads/threads.db`. Select different paths with `--config-file` and `--db-path`. See [configuration sources and precedence](docs/design/02-configuration-authority.md).
- For an external **ACP v2** client (the stdio server does not accept v1), run `peri --setup` once in a terminal if model settings are not ready. After setup exits, configure the client to launch `peri acp --cwd /path/to/project` as a stdio subprocess. Put global options such as `--config-file` before `acp`. The stdio entry starts in Bypass; the client can select a different permission mode for the session.
- Workflows require Node.js. Extensions may need other dependencies.
- Claude Code compatibility varies by feature. Caching depends on your provider and workload.
- Coordination uses skills and a shared runtime. MetaHarness changes apply to new sessions; MCP Apps needs a compatible host.

See `peri --help` and `peri acp --help` for the options supported by your installed version.

</details>

<details>
<summary><strong>Build & contribute</strong></summary>

Install [mise](https://mise.jdx.dev/getting-started.html) and your platform's native compiler (Xcode Command Line Tools on macOS, Visual Studio C++ Build Tools and Git Bash on Windows).

```bash
git clone https://github.com/konghayao/peri.git
cd peri
mise trust
mise bootstrap packages apply --manager apt   # Debian/Ubuntu build prerequisites
mise install --locked
mise tasks ls
mise run dev                                 # loads the optional repository .env
mise run dev -- --cwd=examples/minimal        # select the TUI workspace
mise run dev:tui -- --dump                    # component storybook without a TTY
mise run build                               # optimized local peri binary
```

`./dev.sh` and `./dev-tui.sh` forward to the same tasks. Build and verification tasks use the patched Cargo entry point. See the [tool ownership and update instructions](docs/standards/testing.md#project-tools).

AI-assisted development, with human responsibility for review and release.

See [verification gates](docs/standards/testing.md#test-gates-001)
for the distinction between local hooks, ordinary CI, and release validation.

[Repository guidance](CLAUDE.md) · [Documentation](docs/README.md) · [Architecture](docs/design/01-architecture.md) · [Code index](docs/code-index/) · [Standards](docs/standards/index.md) · [Testing](docs/standards/testing.md)

</details>

---

Built with [Ratatui](https://ratatui.rs), [ratatui-kit](https://github.com/KonghaYao/ratatui-kit), [Tokio](https://tokio.rs), [ACP](https://agentclientprotocol.com), and [Langfuse](https://langfuse.com). Thanks to [Claude Code Best](https://github.com/claude-code-best/claude-code), [Superpowers](https://github.com/obra/superpowers), and [Matt Pocock's Skills](https://github.com/mattpocock/skills).

[Apache 2.0](LICENSE)
