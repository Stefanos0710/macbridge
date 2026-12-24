#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[allow(dead_code)]
mod agent;
mod app;
mod backend;
mod brand;
#[allow(dead_code)]
mod creds;
#[allow(dead_code)]
mod keys;
#[allow(dead_code)]
mod mcp;
mod moonlight;
mod power;
#[allow(dead_code)]
mod rfb;
mod scale;
mod schedule;
#[allow(dead_code)]
mod session;
mod streaming;
#[allow(dead_code)]
mod ssh;
mod save_dialog;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::time::Duration;

#[derive(Parser)]
#[command(name = "macbridge", about = "Remote desktop + MCP server for a Mac")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Save host, user and password once (password goes to the Windows Credential Manager).
    Setup {
        #[arg(long)]
        host: String,
        #[arg(long, default_value_t = 5900)]
        port: u16,
        #[arg(long)]
        user: String,
        /// Read the password from this environment variable instead of prompting.
        #[arg(long, default_value = "MACBRIDGE_PASSWORD")]
        password_env: String,
    },
    /// Headless: connect and serve the MCP endpoint (the GUI does this too).
    Serve {
        #[arg(long, default_value_t = mcp::DEFAULT_PORT)]
        port: u16,
        /// Explicitly print the client registration command, including the bearer token.
        #[arg(long)]
        print_command: bool,
    },
    /// Long-running Claude Code on the Mac (detached in `screen`).
    Agent {
        #[command(subcommand)]
        action: AgentCmd,
    },
    /// Run a shell command on the Mac over SSH (login shell).
    Exec {
        command: String,
        #[arg(long)]
        cwd: Option<String>,
        #[arg(long, default_value_t = 60)]
        timeout: u64,
    },
    /// Connect with the saved login, print status and write a screenshot.
    Probe {
        #[arg(long, default_value = "probe.png")]
        out: String,
        #[arg(long, default_value_t = 1280)]
        max_width: u32,
        /// Use a password supplied through an environment variable for this probe only.
        #[arg(long)]
        password_env: Option<String>,
    },
}

#[derive(Subcommand)]
enum AgentCmd {
    Start {
        prompt: String,
        /// Pass --dangerously-skip-permissions (dedicated Mac only)
        #[arg(long)]
        skip_permissions: bool,
    },
    Status,
    Log {
        #[arg(long, default_value_t = 50)]
        lines: u32,
    },
    Stop,
}

/// The release exe is a GUI-subsystem program (no console flash on double-click). When started from a
/// terminal without redirected output, attach to that terminal so CLI commands still print.
#[cfg(windows)]
fn attach_console() {
    unsafe extern "system" {
        fn GetStdHandle(n: u32) -> isize;
        fn SetStdHandle(n: u32, h: isize) -> i32;
        fn AttachConsole(pid: u32) -> i32;
        fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *const u8, disp: u32, flags: u32, tmpl: isize) -> isize;
    }
    const OUT: u32 = -11i32 as u32;
    const ERR: u32 = -12i32 as u32;
    let bad = |h: isize| h == 0 || h == -1;
    unsafe {
        if bad(GetStdHandle(OUT)) && bad(GetStdHandle(ERR)) && AttachConsole(u32::MAX) != 0 {
            let name: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
            let h = CreateFileW(name.as_ptr(), 0xC000_0000, 3, std::ptr::null(), 3, 0, 0);
            if !bad(h) {
                SetStdHandle(OUT, h);
                SetStdHandle(ERR, h);
            }
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    #[cfg(windows)]
    attach_console();
    tracing_subscriber::fmt().with_writer(std::io::stderr).init();
    match Cli::parse().cmd {
        Some(Cmd::Setup { host, port, user, password_env }) => {
            let pass = match std::env::var(&password_env) {
                Ok(p) if !p.is_empty() => p,
                _ => rpassword::prompt_password(format!("Password for {user}@{host}: "))?,
            };
            creds::save(&creds::Saved { host, port, user }, &pass)?;
            println!("saved; run `macbridge probe` to test");
        }
        Some(Cmd::Serve { port, print_command }) => {
            let (cfg, settings) = creds::load_desktop()?;
            let token = creds::mcp_token()?;
            let ssh = ssh::Ssh::new(&cfg);
            let screen = session::Handle::spawn_headless(cfg, settings);
            println!("MCP on http://127.0.0.1:{port}/mcp");
            if print_command { println!("{}", mcp::client_command(port, &token)); }
            mcp::serve(screen, ssh, port, token).await?;
        }
        Some(Cmd::Agent { action }) => {
            let cfg = creds::load().context("no saved login, run `macbridge setup` first")?;
            let agent = agent::Agent::new(ssh::Ssh::new(&cfg));
            match action {
                AgentCmd::Start { prompt, skip_permissions } => {
                    agent.start(&prompt, skip_permissions).await?;
                    println!("started");
                }
                AgentCmd::Status => println!("{:?}", agent.status().await?),
                AgentCmd::Log { lines } => print!("{}", agent.log(lines).await?),
                AgentCmd::Stop => {
                    agent.stop().await?;
                    println!("stopped");
                }
            }
        }
        Some(Cmd::Exec { command, cwd, timeout }) => {
            let cfg = creds::load().context("no saved login, run `macbridge setup` first")?;
            let r = ssh::Ssh::new(&cfg).exec(&command, cwd.as_deref(), Duration::from_secs(timeout)).await?;
            print!("{}", r.render());
        }
        Some(Cmd::Probe { out, max_width, password_env }) => {
            let (cfg, settings) = match password_env {
                Some(name) => {
                    let cfg = creds::load_with_password(&std::env::var(name).context("probe password environment variable missing")?)?;
                    (cfg, streaming::Settings { mode: streaming::ConnectionMode::Vnc, ..Default::default() })
                }
                None => creds::load_desktop()?,
            };
            let start = std::time::Instant::now();
            let h = session::Handle::spawn_headless(cfg, settings);
            if let Err(e) = h.wait_connected(Duration::from_secs(25)).await {
                bail!("{e:#}");
            }
            println!("status: {:?} (connected in {:?})", h.status(), start.elapsed());
            h.wait_frame(Duration::from_secs(25)).await?;
            println!("first frame: {:?}", start.elapsed());
            let encode = std::time::Instant::now();
            let (png, (w, hgt)) = h.screenshot_png(max_width).await?;
            println!("screenshot encoding: {:?}", encode.elapsed());
            std::fs::write(&out, png)?;
            println!("wrote {out} ({w}x{hgt})");
        }
        None => {
            let rt = tokio::runtime::Handle::current();
            let opts = eframe::NativeOptions {
                viewport: eframe::egui::ViewportBuilder::default()
                    .with_title("macbridge")
                    .with_icon(brand::icon())
                    .with_inner_size([1280.0, 800.0])
                    .with_min_inner_size([640.0, 400.0]),
                ..Default::default()
            };
            let res = tokio::task::block_in_place(|| {
                eframe::run_native("macbridge", opts, Box::new(move |cc| Ok(Box::new(app::App::new(cc, rt)))))
            });
            if let Err(e) = res {
                bail!("GUI error: {e}");
            }
        }
    }
    Ok(())
}
