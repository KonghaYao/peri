#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("peri-daemon requires a Unix terminal");
    std::process::ExitCode::FAILURE
}

#[cfg(all(unix, not(target_os = "macos")))]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[cfg(unix)]
fn main() -> anyhow::Result<()> {
    use clap::Parser;
    use peri_daemon::Daemon;
    use std::io::IsTerminal;

    #[derive(Parser)]
    #[command(
        version,
        about = "Start or reconnect to the live Peri TUI. Ctrl+] detaches."
    )]
    struct Cli {
        #[command(subcommand)]
        action: Option<Action>,
    }

    #[derive(clap::Subcommand)]
    enum Action {
        /// Start in this directory without attaching. An existing view is left alone.
        Start,
        /// Take over the existing live terminal without starting a new session.
        Resume,
        /// Print the worker PID, TUI PID, original directory and connection state as JSON.
        Status,
        /// Terminate the workbench, including the TUI and its ACP host.
        Stop,
        #[command(hide = true)]
        Serve,
        #[command(hide = true)]
        Tui,
    }

    // Consume the outer terminal token before starting any subprocess.
    peri_tui::kit::program_resume::init();
    let action = Cli::parse().action;
    if matches!(action, Some(Action::Tui)) {
        return run_tui();
    }
    if matches!(action, None | Some(Action::Resume)) {
        anyhow::ensure!(
            std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
            "An interactive terminal is required. Use 'peri-daemon start' for background mode."
        );
    }
    let daemon = Daemon::current_user()?;
    let binary = std::env::current_exe()?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            match action {
                Some(Action::Serve) => daemon.serve(&binary).await,
                Some(Action::Status) => {
                    let status = daemon.status().await?;
                    println!("{}", serde_json::to_string(&status)?);
                    Ok(())
                }
                Some(Action::Stop) => daemon.stop().await,
                Some(Action::Start) => {
                    println!("{}", serde_json::to_string(&daemon.start(&binary).await?)?);
                    Ok(())
                }
                Some(Action::Tui) => unreachable!(),
                action => {
                    if action.is_none() {
                        daemon.start(&binary).await?;
                    }
                    daemon.attach().await
                }
            }
        })
}

#[cfg(unix)]
fn run_tui() -> anyhow::Result<()> {
    let opts = peri_tui::launch::TuiLaunchOptions::default();
    // SAFETY: The dedicated TUI process has not created threads yet.
    unsafe {
        peri_tui::alloc_config::init_alloc_conf();
        peri_tui::launch::init_tui_environment(&opts.session_store);
    }
    let _telemetry = peri_acp::telemetry::init_tracing("agent-tui");
    let panic_rx = peri_tui::kit::panic::init_panic_notify();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_stack_size(4 * 1024 * 1024)
        .enable_all()
        .build()?
        .block_on(peri_tui::kit::entry::run_kit_fullscreen_with_host(
            opts,
            panic_rx,
            peri_swarm::actor::runtime::spawn_interactive_mini,
        ))
}
