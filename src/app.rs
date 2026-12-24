//! egui GUI: connect form (first run only), live Mac screen with correct DPI scaling,
//! side panel for MCP and agent mode.

use crate::agent::{Agent, AgentStatus};
use crate::rfb::StreamMode;
use crate::scale::{self, Mode};
use crate::session::{Config, Handle, Status};
use crate::ssh::Ssh;
use crate::streaming::{BackendKind, Codec, ConnectionMode, Resolution, Settings};
use crate::{brand, creds, keys, mcp};
use eframe::egui::{self, Color32, Key, PointerButton, RichText, Sense, TextureHandle, TextureOptions};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ACCENT: Color32 = Color32::from_rgb(91, 225, 198);
const BASE: Color32 = Color32::from_rgb(12, 19, 25);
const PANEL: Color32 = Color32::from_rgb(17, 26, 34);
const SURFACE: Color32 = Color32::from_rgb(23, 35, 44);
const BORDER: Color32 = Color32::from_rgb(49, 73, 84);
const TEXT: Color32 = Color32::from_rgb(225, 241, 238);
const MUTED: Color32 = Color32::from_rgb(151, 174, 182);
const OK: Color32 = ACCENT;
const WARN: Color32 = Color32::from_rgb(245, 196, 103);
const BAD: Color32 = Color32::from_rgb(248, 136, 136);
// VNC wheel events usually move a single line on macOS. Translate Windows' scroll
// distance into enough wheel ticks to keep the remote movement responsive.
const SCROLL_POINTS_PER_TICK: f32 = 8.0;

struct Live {
    screen: Handle,
    ssh: Arc<Ssh>,
    agent: Arc<Agent>,
    poll: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct Form {
    mode: ConnectionMode,
    name: String,
    host: String,
    port: String,
    user: String,
    pass: String,
    error: String,
    notice: String,
}

impl Form {
    fn new_connection() -> Self {
        Self { port: "5900".into(), ..Default::default() }
    }

    fn from_profile(profile: &creds::Profile) -> Self {
        Self {
            name: profile.name.clone(),
            host: profile.connection.host.clone(),
            port: profile.connection.port.to_string(),
            user: profile.connection.user.clone(),
            ..Default::default()
        }
    }

    fn connection(&self) -> Option<creds::Saved> {
        let port = self.port.trim().parse::<u16>().ok().filter(|port| *port > 0)?;
        Some(creds::Saved { host: self.host.trim().into(), port, user: self.user.trim().into() })
    }
}

/// Written by background tasks, read by the UI thread.
#[derive(Default)]
struct Bg {
    agent: AgentStatus,
    agent_checked: bool,
    agent_error: String,
    log: String,
    note: String,
    mcp_error: String,
}

#[derive(Default)]
struct DownloadState {
    busy: bool,
    bytes: u64,
    message: String,
}

pub struct App {
    rt: tokio::runtime::Handle,
    form: Form,
    profiles: Vec<creds::Profile>,
    active_profile: Option<creds::Profile>,
    live: Option<Live>,
    power: crate::power::Controls,
    bg: Arc<Mutex<Bg>>,
    token: String,
    mcp_cmd: String,
    logo: TextureHandle,
    command_copied: bool,
    tex: Option<TextureHandle>,
    tex_size: (usize, usize),
    mode: Mode,
    fullscreen: bool,
    stream_mode: StreamMode,
    streaming: Settings,
    draft: Settings,
    settings_error: String,
    screen_revision: u64,
    upload_count: u32,
    upload_fps: Option<f64>,
    upload_start: Instant,
    side: bool,
    prompt: String,
    skip_perms: bool,
    changing_login: bool,
    // input state
    last_ptr: Option<(u16, u16, u8)>,
    mods: egui::Modifiers,
    scroll_acc: f32,
    scroll_points_per_tick: f32,
    reverse_scroll: bool,
    remote_file: String,
    local_file: String,
    download: Arc<Mutex<DownloadState>>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, rt: tokio::runtime::Handle) -> Self {
        style(&cc.egui_ctx);
        let token = creds::mcp_token().unwrap_or_default();
        let mut app = App {
            rt,
            form: Form::new_connection(),
            profiles: Vec::new(),
            active_profile: None,
            live: None,
            power: crate::power::Controls::default(),
            bg: Arc::new(Mutex::new(Bg::default())),
            mcp_cmd: mcp::client_command(mcp::DEFAULT_PORT, &token),
            logo: brand::texture(&cc.egui_ctx),
            command_copied: false,
            token,
            tex: None,
            tex_size: (0, 0),
            mode: Mode::Fit,
            fullscreen: false,
            stream_mode: StreamMode::default(),
            streaming: Settings::default(),
            draft: Settings::default(),
            settings_error: String::new(),
            screen_revision: 0,
            upload_count: 0,
            upload_fps: None,
            upload_start: Instant::now(),
            side: true,
            prompt: String::new(),
            skip_perms: true,
            changing_login: false,
            last_ptr: None,
            mods: egui::Modifiers::NONE,
            scroll_acc: 0.0,
            scroll_points_per_tick: SCROLL_POINTS_PER_TICK,
            reverse_scroll: false,
            remote_file: String::new(),
            local_file: String::new(),
            download: Arc::new(Mutex::new(DownloadState::default())),
        };
        match creds::connections() {
            Ok(Some(connections)) => {
                let active = connections.active_profile();
                app.streaming = connections.streaming;
                app.stream_mode = app.streaming.vnc_mode;
                app.draft = app.streaming;
                app.profiles = connections.profiles;
                app.form = Form::from_profile(&active);
                app.form.mode = app.streaming.mode;
                if let Ok(cfg) = creds::desktop_config(&active.connection, app.streaming) {
                    app.active_profile = Some(active);
                    app.start(cfg, &cc.egui_ctx);
                }
            }
            Ok(None) => {}
            Err(error) => app.form.error = format!("Could not load connections: {error:#}"),
        }
        app
    }

    fn start(&mut self, cfg: Config, ctx: &egui::Context) {
        let _guard = self.rt.enter();
        let ssh = Ssh::new(&cfg);
        let screen = Handle::spawn_with_settings(cfg, self.streaming);
        let ctx2 = ctx.clone();
        screen.set_repaint(move || ctx2.request_repaint());
        let agent = Agent::new(ssh.clone());

        // MCP server shares the same screen + ssh handles.
        let (s, h, tok, bg) = (screen.clone(), ssh.clone(), self.token.clone(), self.bg.clone());
        self.rt.spawn(async move {
            if let Err(e) = mcp::serve(s, h, mcp::DEFAULT_PORT, tok).await {
                bg.lock().unwrap().mcp_error = format!("MCP server not running: {e:#} (another macbridge open?)");
            }
        });

        // Poll the agent every few seconds.
        let poll = self.rt.spawn(poll_agent(agent.clone(), self.bg.clone(), ctx.clone()));
        self.live = Some(Live { screen, ssh, agent, poll });
    }

    fn save_form(&mut self, ctx: &egui::Context, connect: bool) {
        self.form.error.clear();
        self.form.notice.clear();
        let Some(saved) = self.form.connection() else {
            self.form.error = "Enter a valid port from 1 to 65535 (usually 5900).".into();
            return;
        };
        let f = &self.form;
        if saved.host.is_empty() || saved.user.is_empty() {
            self.form.error = "Mac address and username are required.".into();
            return;
        }
        let supplied_pass = (!f.pass.is_empty()).then_some(f.pass.as_str());
        let settings = Settings { mode: f.mode, ..self.streaming };
        let cfg = if connect {
            let config = match supplied_pass {
                Some(pass) => Ok(creds::to_config(&saved, pass)),
                None => creds::desktop_config(&saved, settings),
            };
            match config {
                Ok(cfg) => Some(cfg),
                Err(error) => {
                    self.form.error = format!("{error:#}");
                    return;
                }
            }
        } else {
            None
        };
        let connections = match creds::save_profile_with_settings(
            &saved, Some(&f.name), supplied_pass, connect, connect.then_some(settings),
        ) {
            Ok(connections) => connections,
            Err(error) => {
                self.form.error = format!("Could not save connection: {error:#}");
                return;
            }
        };
        self.profiles = connections.profiles;
        let profile = self.profiles.iter().find(|p| p.connection == saved).unwrap().clone();
        self.form = Form::from_profile(&profile);
        self.form.mode = settings.mode;
        if let Some(cfg) = cfg {
            self.streaming = settings;
            self.draft = settings;
            self.active_profile = Some(profile);
            self.connect(cfg, ctx);
            self.changing_login = false;
        } else {
            if self.active_profile.as_ref().is_some_and(|p| p.connection == saved) {
                self.active_profile = Some(profile);
            }
            self.form.notice = "Connection saved.".into();
        }
    }

    fn connect(&mut self, cfg: Config, ctx: &egui::Context) {
        match &mut self.live {
            Some(l) => {
                l.poll.abort();
                l.ssh.update(&cfg);
                l.screen.reconfigure(cfg, self.streaming);
                self.tex = None;
                self.tex_size = (0, 0);
                self.last_ptr = None;
                self.mods = egui::Modifiers::NONE;
                self.scroll_acc = 0.0;
                {
                    let mut bg = self.bg.lock().unwrap();
                    bg.agent = AgentStatus::default();
                    bg.agent_checked = false;
                    bg.agent_error.clear();
                    bg.log.clear();
                    bg.note.clear();
                }
                let (agent, bg, ctx) = (l.agent.clone(), self.bg.clone(), ctx.clone());
                l.poll = self.rt.spawn(poll_agent(agent, bg, ctx));
            }
            None => self.start(cfg, ctx),
        }
    }

    fn connection_picker(&mut self, ui: &mut egui::Ui) {
        let current = self.form.connection();
        let selected = self.profiles.iter().find(|p| Some(&p.connection) == current.as_ref());
        let mut choice = None;
        ui.label("Saved connections");
        egui::ComboBox::from_id_salt("saved-connections")
            .width(ui.available_width())
            .selected_text(selected.map(|p| p.name.as_str()).unwrap_or("New connection"))
            .show_ui(ui, |ui| {
                if ui.selectable_label(selected.is_none(), "+ New connection").clicked() {
                    choice = Some(Form::new_connection());
                }
                for profile in &self.profiles {
                    let connection = &profile.connection;
                    let label = format!("{} — {}@{}:{}", profile.name, connection.user, connection.host, connection.port);
                    if ui.selectable_label(Some(connection) == current.as_ref(), label).clicked() {
                        choice = Some(Form::from_profile(profile));
                    }
                }
            });
        if let Some(mut form) = choice {
            form.mode = self.form.mode;
            self.form = form;
        }
    }

    fn connect_form(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let top_pad = ((ui.available_height() - 700.0) * 0.4).max(12.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(top_pad);
                ui.image((self.logo.id(), egui::vec2(64.0, 64.0)));
                ui.label(RichText::new("macbridge").size(28.0).strong());
                ui.add_space(20.0);
                ui.set_max_width(440.0);
                card().show(ui, |ui| {
                    ui.set_min_width(360.0);
                    ui.label(RichText::new("Connections").size(20.0).strong());
                    ui.label(RichText::new("Choose a saved Mac or add a new connection.").weak());
                    ui.add_space(10.0);
                    let mut submit = false;
                    let mut save = false;
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        self.connection_picker(ui);
                        ui.separator();
                        ui.label("Connection name");
                        ui.add(egui::TextEdit::singleline(&mut self.form.name).hint_text("e.g. MacBook Pro").desired_width(f32::INFINITY));
                        ui.label("Mac address");
                        ui.add(egui::TextEdit::singleline(&mut self.form.host).hint_text("100.x.y.z or hostname").desired_width(f32::INFINITY));
                        ui.label("Connection mode");
                        mode_picker(ui, &mut self.form.mode);
                        ui.label("VNC / Screen Sharing port");
                        ui.add(egui::TextEdit::singleline(&mut self.form.port).desired_width(f32::INFINITY));
                        ui.label("Mac username");
                        ui.add(egui::TextEdit::singleline(&mut self.form.user).hint_text("Username").desired_width(f32::INFINITY));
                        ui.label("Mac password for VNC and SSH");
                        let response = ui.add(egui::TextEdit::singleline(&mut self.form.pass).password(true).hint_text("Leave blank to reuse saved password").desired_width(f32::INFINITY));
                        submit = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        ui.add_space(8.0);
                        if ui.add_sized([ui.available_width(), 38.0], primary_button("Save & connect")).clicked() {
                            submit = true;
                        }
                        if ui.add_sized([ui.available_width(), 32.0], egui::Button::new("Save profile")).clicked() {
                            save = true;
                        }
                        if !self.form.error.is_empty() {
                            ui.colored_label(BAD, &self.form.error);
                        }
                        if !self.form.notice.is_empty() {
                            ui.colored_label(OK, &self.form.notice);
                        }
                        ui.label(RichText::new("Passwords stay in Windows Credential Manager. The last connected Mac opens on launch.").weak().small());
                    });
                    if submit {
                        self.save_form(&ctx, true);
                    } else if save {
                        self.save_form(&ctx, false);
                    }
                    if self.live.is_some() && ui.button("Cancel").clicked() {
                        if let Some(profile) = &self.active_profile {
                            self.form = Form::from_profile(profile);
                            self.form.mode = self.streaming.mode;
                        }
                        self.changing_login = false;
                    }
                });
                ui.add_space(20.0);
            });
        });
    }

    fn status_chip(ui: &mut egui::Ui, color: Color32, text: &str) -> egui::Response {
        egui::Frame::new().fill(color.gamma_multiply(0.13)).corner_radius(6).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
            ui.horizontal(|ui| {
                let (dot, _) = ui.allocate_exact_size(egui::vec2(7.0, 7.0), Sense::hover());
                ui.painter().circle_filled(dot.center(), 3.5, color);
                ui.label(RichText::new(text).color(color).size(12.0).strong());
            });
        }).response
    }

    fn connection_status(ui: &mut egui::Ui, st: &Status, auto_reconnect: bool) {
        match st {
            Status::Connected { w, h, .. } => {
                Self::status_chip(ui, OK, "Connected");
                ui.label(RichText::new(format!("{w} × {h}")).monospace().weak().small());
            }
            Status::Connecting => { Self::status_chip(ui, WARN, "Connecting"); }
            Status::Pairing { pin } => {
                Self::status_chip(ui, WARN, "Pair Sunshine");
                ui.label(format!("Enter {pin} on the Sunshine PIN page on your Mac"));
            }
            Status::Idle => { Self::status_chip(ui, WARN, "Disconnected"); }
            Status::Disconnected(message) => {
                Self::status_chip(ui, WARN, if auto_reconnect { "Reconnecting" } else { "Disconnected" }).on_hover_text(message);
                ui.label(RichText::new(message).color(WARN).small());
            }
            Status::AuthFailed(message) => {
                Self::status_chip(ui, BAD, "Login failed").on_hover_text(message);
                ui.label(RichText::new(message).color(BAD).small());
            }
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.image((self.logo.id(), egui::vec2(30.0, 30.0)));
            ui.label(RichText::new("macbridge").size(19.0).strong());
            ui.separator();
            if let Some(live) = &self.live {
                let status = live.screen.status();
                Self::connection_status(ui, &status, self.streaming.automatic_reconnect);
                if matches!(status, Status::Idle | Status::AuthFailed(_) | Status::Disconnected(_)) {
                    if ui.button("Reconnect").clicked() { live.screen.resume(); }
                } else if ui.button("Disconnect").clicked() {
                    live.screen.disconnect();
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Connections").on_hover_text("Save, select or change Mac connections").clicked() {
                    if let Ok(Some(connections)) = creds::connections() {
                        self.profiles = connections.profiles;
                    }
                    if let Some(profile) = &self.active_profile {
                        self.form = Form::from_profile(profile);
                        self.form.mode = self.streaming.mode;
                    }
                    self.changing_login = true;
                }
                let busy = self.download.lock().unwrap().busy;
                if ui.add_enabled(!busy, egui::Button::new("Save selected file…")).on_hover_text("Select a file in Finder on the Mac first").clicked() {
                    self.side = true;
                    self.save_selected_file(ui.ctx());
                }
                ui.toggle_value(&mut self.side, "Agent & MCP");
                if let (Some(live), Some(profile)) = (&self.live, &self.active_profile) {
                    self.power.show(ui, &profile.connection, &live.ssh, &self.rt);
                }
            });
        });
    }

    fn save_selected_file(&self, ctx: &egui::Context) {
        let Some(live) = &self.live else { return };
        if let Some(target) = self.active_profile.as_ref().and_then(|profile| {
            live.ssh.power_connection(&profile.connection.host, &profile.connection.user)
        }) {
            let state = self.download.clone();
            let ctx = ctx.clone();
            {
                let mut s = state.lock().unwrap();
                s.busy = true;
                s.bytes = 0;
                s.message = "Reading Finder selection…".into();
            }
            self.rt.spawn(async move {
                let result = async {
                    let remote = target.selected_finder_file().await?;
                    let name = remote.rsplit('/').next().unwrap_or("Mac file");
                    let suggested: String = name.chars().map(|c| {
                        if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '_' } else { c }
                    }).collect();
                    {
                        let mut s = state.lock().unwrap();
                        s.message = "Choose where to save the file on Windows.".into();
                    }
                    ctx.request_repaint();
                    let destination = tokio::task::spawn_blocking(move || crate::save_dialog::choose_destination(&suggested)).await??;
                    let Some(destination) = destination else { return Ok::<_, anyhow::Error>(None) };
                    {
                        let mut s = state.lock().unwrap();
                        s.message = "Downloading…".into();
                    }
                    ctx.request_repaint();
                    let progress = state.clone();
                    let progress_ctx = ctx.clone();
                    let bytes = target.download(&remote, &destination, Duration::from_secs(30), move |bytes| {
                        progress.lock().unwrap().bytes = bytes;
                        progress_ctx.request_repaint();
                    }).await?;
                    Ok(Some((destination, bytes)))
                }.await;
                let mut s = state.lock().unwrap();
                s.busy = false;
                s.message = match result {
                    Ok(Some((destination, bytes))) => format!("Saved {bytes} bytes to {}", destination.display()),
                    Ok(None) => "Save cancelled.".into(),
                    Err(error) => format!("Download failed: {error:#}"),
                };
                ctx.request_repaint();
            });
        } else {
            self.download.lock().unwrap().message = "The selected Mac is still connecting. Try again shortly.".into();
        }
    }

    fn side_panel(&mut self, ui: &mut egui::Ui) {
        let Some(live) = &self.live else { return };
        let agent = live.agent.clone();
        let ssh = live.ssh.clone();
        let (mcp_error, st, checked, agent_error, log, note) = {
            let b = self.bg.lock().unwrap();
            (b.mcp_error.clone(), b.agent.clone(), b.agent_checked, b.agent_error.clone(), b.log.clone(), b.note.clone())
        };
        egui::ScrollArea::vertical().show(ui, |ui| {
            card().show(ui, |ui| {
                ui.label(RichText::new("Save a Mac file").size(16.0).strong());
                ui.label("Select one file in Finder on your Mac, then choose where to save it on Windows.");
                let busy = self.download.lock().unwrap().busy;
                if ui.add_enabled(!busy, egui::Button::new("Save selected Finder file…")).clicked() {
                    self.save_selected_file(ui.ctx());
                }
                ui.collapsing("Enter paths manually", |ui| {
                    ui.label("Mac file path");
                    ui.add(egui::TextEdit::singleline(&mut self.remote_file).hint_text("/Users/name/Documents/file.pdf").desired_width(f32::INFINITY));
                    ui.label("Windows destination file");
                    ui.add(egui::TextEdit::singleline(&mut self.local_file).hint_text(r"C:\Users\name\Downloads\file.pdf").desired_width(f32::INFINITY));
                    let busy = self.download.lock().unwrap().busy;
                    if ui.add_enabled(!busy, egui::Button::new("Save file to Windows")).clicked() {
                        let remote = self.remote_file.trim().to_owned();
                        let destination = std::path::PathBuf::from(self.local_file.trim());
                        if !remote.starts_with('/') || !destination.is_absolute() {
                            self.download.lock().unwrap().message = "Enter absolute paths for both files.".into();
                        } else if let Some(profile) = &self.active_profile {
                            if let Some(target) = ssh.power_connection(&profile.connection.host, &profile.connection.user) {
                                let state = self.download.clone();
                                let ctx = ui.ctx().clone();
                                {
                                    let mut s = state.lock().unwrap();
                                    s.busy = true;
                                    s.bytes = 0;
                                    s.message.clear();
                                }
                                self.rt.spawn(async move {
                                    let progress = state.clone();
                                    let progress_ctx = ctx.clone();
                                    let result = target.download(&remote, &destination, Duration::from_secs(30), move |bytes| {
                                        progress.lock().unwrap().bytes = bytes;
                                        progress_ctx.request_repaint();
                                    }).await;
                                    let mut s = state.lock().unwrap();
                                    s.busy = false;
                                    s.message = match result {
                                        Ok(bytes) => format!("Saved {bytes} bytes to {}", destination.display()),
                                        Err(error) => format!("Download failed: {error:#}"),
                                    };
                                    ctx.request_repaint();
                            });
                        } else {
                            self.download.lock().unwrap().message = "The selected Mac is still connecting. Try again shortly.".into();
                        }
                    }
                }
                });
                let (busy, bytes, message) = {
                    let state = self.download.lock().unwrap();
                    (state.busy, state.bytes, state.message.clone())
                };
                if busy && bytes > 0 { ui.label(format!("{bytes} bytes received")); }
                if !message.is_empty() { ui.label(message); }
            });
            ui.add_space(8.0);
            ui.label(RichText::new("Agent & MCP").size(21.0).strong());
            ui.label(RichText::new("Control the Mac with your coding agent.").weak());
            ui.add_space(8.0);
            card().show(ui, |ui| {
                ui.label(RichText::new("Local MCP server").size(16.0).strong());
                ui.label(RichText::new("Connect an agent on this Windows PC.").weak().small());
                ui.add_space(4.0);
                egui::Frame::new().fill(BASE).corner_radius(6).inner_margin(8).show(ui, |ui| {
                    ui.label(RichText::new(format!("127.0.0.1:{}/mcp", mcp::DEFAULT_PORT)).monospace().size(12.0));
                });
                if !mcp_error.is_empty() {
                    ui.colored_label(BAD, &mcp_error);
                }
                ui.label(RichText::new("Screen, mouse, keyboard and SSH tools").weak().small());
                if ui.add_sized([ui.available_width(), 32.0], egui::Button::new(if self.command_copied { "Copied to clipboard" } else { "Copy Claude Code command" })).clicked() {
                    ui.ctx().copy_text(self.mcp_cmd.clone());
                    self.command_copied = true;
                }
            });
            ui.add_space(8.0);
            card().show(ui, |ui| {
                ui.label(RichText::new("Run on the Mac").size(16.0).strong());
                ui.label(RichText::new("Start a detached Claude Code session over SSH.").weak().small());
                ui.horizontal_wrapped(|ui| {
                    if checked {
                        let (color, text) = if st.running { (OK, "Running") } else if st.claude_found { (MUTED, "Ready") } else { (WARN, "Setup required") };
                        Self::status_chip(ui, color, text);
                    } else if agent_error.is_empty() {
                        Self::status_chip(ui, MUTED, "Checking SSH");
                    } else {
                        Self::status_chip(ui, WARN, "SSH unavailable").on_hover_text(&agent_error);
                    }
                });
                if checked && !st.claude_found {
                    ui.label(RichText::new("Install Claude Code on the Mac and sign in to enable agent sessions.").color(WARN).small());
                    if ui.button("Copy install command").clicked() {
                        ui.ctx().copy_text("curl -fsSL https://claude.ai/install.sh | bash".to_owned());
                    }
                }
                ui.add_space(6.0);
                ui.label("Task");
                ui.add(
                    egui::TextEdit::multiline(&mut self.prompt)
                        .hint_text("Describe what Claude should do…")
                        .desired_rows(5)
                        .desired_width(f32::INFINITY),
                );
                ui.checkbox(&mut self.skip_perms, "Skip permission prompts")
                    .on_hover_text("Runs `claude -p --dangerously-skip-permissions`. Only for a dedicated Mac; without it an unattended run stalls on the first tool use.");
                ui.horizontal(|ui| {
                    let can = checked && st.claude_found && !st.running && !self.prompt.trim().is_empty();
                    if ui.add_enabled(can, primary_button("Start on Mac")).clicked() {
                        let (a, p, skip, bg, ctx) = (agent.clone(), self.prompt.clone(), self.skip_perms, self.bg.clone(), ui.ctx().clone());
                        self.rt.spawn(async move {
                            let msg = match a.start(&p, skip).await {
                                Ok(()) => "started".to_string(),
                                Err(e) => format!("{e:#}"),
                            };
                            bg.lock().unwrap().note = msg;
                            ctx.request_repaint();
                        });
                    }
                    if ui.add_enabled(st.running, egui::Button::new("Stop")).clicked() {
                        let (a, bg, ctx) = (agent.clone(), self.bg.clone(), ui.ctx().clone());
                        self.rt.spawn(async move {
                            let msg = a.stop().await.map(|_| "stopped".to_string()).unwrap_or_else(|e| format!("{e:#}"));
                            bg.lock().unwrap().note = msg;
                            ctx.request_repaint();
                        });
                    }
                });
                if !note.is_empty() {
                    ui.label(RichText::new(note).small().weak());
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Session log").strong());
                if !log.is_empty() && ui.button("Copy").clicked() {
                    ui.ctx().copy_text(log.clone());
                }
            });
            egui::Frame::new().fill(BASE).corner_radius(8).stroke(egui::Stroke::new(1.0, BORDER)).inner_margin(10).show(ui, |ui| {
                ui.set_min_height(100.0);
                egui::ScrollArea::vertical().id_salt("log").max_height(200.0).stick_to_bottom(true).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(if log.is_empty() { "No session output yet." } else { &log }).monospace().size(12.0).color(if log.is_empty() { MUTED } else { TEXT })).wrap());
                });
            });
        });
    }

    fn viewer_toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Full screen").on_hover_text("Fill the display (F11 to exit)").clicked() {
                    self.set_fullscreen(ui.ctx(), true);
                }
                ui.menu_button("Settings", |ui| {
                    ui.set_min_width(260.0);
                    streaming_settings(ui, &mut self.draft);
                    if ui.add_enabled(self.draft != self.streaming, egui::Button::new("Apply & reconnect")).clicked()
                        && let Some(profile) = &self.active_profile {
                        match creds::save_profile_with_settings(&profile.connection, None, None, false, Some(self.draft)) {
                            Ok(connections) => {
                                self.streaming = connections.streaming;
                                self.draft = self.streaming;
                                self.settings_error.clear();
                                if let Some(live) = &self.live { live.screen.set_settings(self.streaming); }
                                ui.close();
                            }
                            Err(error) => self.settings_error = format!("Could not save settings: {error:#}"),
                        }
                    }
                    if !self.settings_error.is_empty() { ui.colored_label(BAD, &self.settings_error); }
                    ui.separator();
                    ui.label("Scroll sensitivity (lower is faster)");
                    ui.add(egui::Slider::new(&mut self.scroll_points_per_tick, 2.0..=30.0).text("points per tick"));
                    ui.checkbox(&mut self.reverse_scroll, "Reverse direction");
                });
                ui.selectable_value(&mut self.mode, Mode::Actual, "1:1").on_hover_text("One remote pixel per physical display pixel");
                ui.selectable_value(&mut self.mode, Mode::Fit, "Fit").on_hover_text("Fit the whole Mac screen into this window");
                let metrics = self.live.as_ref().map(|live| live.screen.stream_metrics());
                let vnc = metrics.as_ref().is_some_and(|m| m.backend == Some(BackendKind::Vnc));
                let previous = self.stream_mode;
                if vnc {
                    egui::ComboBox::from_id_salt("stream_mode")
                        .selected_text(match self.stream_mode { StreamMode::Fast => "Fast stream", StreamMode::FullColor => "Full color", StreamMode::Ultra => "Ultra" })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.stream_mode, StreamMode::Fast, "Fast stream (16-bit)")
                                .on_hover_text("Lower bandwidth and prefer simpler compression");
                            ui.selectable_value(&mut self.stream_mode, StreamMode::FullColor, "Full color (24-bit)")
                                .on_hover_text("Preserve full color depth and prefer ZRLE compression");
                            ui.selectable_value(&mut self.stream_mode, StreamMode::Ultra, "Ultra (RGB565 raw)")
                                .on_hover_text("Raw RGB565 updates can use high bandwidth; intended for fast links");
                        });
                }
                if let Some(live) = &self.live {
                    if previous != self.stream_mode {
                        let settings = Settings { vnc_mode: self.stream_mode, ..self.streaming };
                        if let Some(profile) = &self.active_profile {
                            match creds::save_profile_with_settings(&profile.connection, None, None, false, Some(settings)) {
                                Ok(_) => {
                                    self.streaming = settings;
                                    self.draft.vnc_mode = self.stream_mode;
                                    self.settings_error.clear();
                                    live.screen.set_stream_mode(self.stream_mode);
                                }
                                Err(error) => {
                                    self.stream_mode = previous;
                                    self.settings_error = format!("Could not save settings: {error:#}");
                                }
                            }
                        }
                    }
                    if let Some(metrics) = metrics && matches!(live.screen.status(), Status::Connected { .. }) {
                        if let Some(video) = &metrics.video {
                            let rtt = video.rtt_ms.map_or("Unavailable".into(), |ms| format!("{ms} ms"));
                            let decode = video.decode_ms.map_or("Unavailable".into(), |ms| format!("{ms:.1} ms"));
                            let quality = match video.poor_connection {
                                Some(true) => "Poor", Some(false) => "Good", None => "Unavailable",
                            };
                            let fps = self.upload_fps.map_or("—".into(), |fps| format!("{fps:.0}"));
                            let decoder = if video.hardware { "D3D11VA" } else { "Software" };
                            ui.label(RichText::new(format!("Moonlight · {fps} fps · {:.1} Mb/s", video.bitrate_mbps)).small().weak())
                                .on_hover_text(format!(
                                    "Texture uploads/s (not display refresh)\nDecoded {:.1} fps · {decoder}\nEncoded video payload rate\nEstimated RTT {rtt}\nDecode + conversion {decode}\nDropped before upload {}\nConnection quality {quality}",
                                    video.decoded_fps, video.dropped_frames,
                                ));
                        } else if vnc {
                            let receive_time = metrics.receive_ms.map(|ms| format!("{ms:.0} ms receiving/decoding per update")).unwrap_or_else(|| "No active updates".into());
                            let fallback = metrics.fallback.map(|reason| format!("\nMoonlight fallback: {reason}")).unwrap_or_default();
                            ui.label(RichText::new(format!("VNC · {} upd/s · {:.1} Mb/s", metrics.updates_per_second, metrics.megabits_per_second)).small().weak())
                                .on_hover_text(format!("{} · {receive_time}\nReceived framebuffer updates per second; drops to zero when the screen is idle{fallback}", metrics.encoding.unwrap_or("Waiting for image data")));
                        } else if let Some(backend) = metrics.backend {
                            ui.label(backend.label());
                        }
                        ui.ctx().request_repaint_after(Duration::from_secs(1));
                    }
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new("Remote desktop").strong()).truncate());
                    if let Some(profile) = &self.active_profile {
                        let connection = &profile.connection;
                        ui.add(egui::Label::new(RichText::new(&profile.name).weak().small()).truncate())
                            .on_hover_text(format!("{}@{}:{}", connection.user, connection.host, connection.port));
                    }
                });
            });
        });
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, fullscreen: bool) {
        self.fullscreen = fullscreen;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(fullscreen));
    }

    fn screen_view(&mut self, ui: &mut egui::Ui) {
        let Some(live) = &self.live else { return };
        let screen = live.screen.clone();
        let revision = screen.revision();
        if revision != self.screen_revision {
            self.screen_revision = revision;
            self.tex = None;
            self.tex_size = (0, 0);
            self.mods = egui::Modifiers::NONE;
            self.last_ptr = None;
            self.upload_count = 0;
            self.upload_fps = None;
            self.upload_start = Instant::now();
        }

        // Upload only changed regions. All decoded pixels are opaque or transparent black.
        let patches = screen.take_patches();
        if !patches.is_empty() { self.upload_count += 1; }
        let elapsed = self.upload_start.elapsed();
        if elapsed >= Duration::from_secs(1) {
            self.upload_fps = Some(f64::from(self.upload_count) / elapsed.as_secs_f64());
            self.upload_start = Instant::now();
            self.upload_count = 0;
        }
        for p in patches {
            let img = egui::ColorImage::from_rgba_premultiplied([p.w, p.h], &p.rgba);
            let opts = TextureOptions::LINEAR;
            if self.tex.is_none() || self.tex_size != p.fb_size {
                if p.w == p.fb_size.0 && p.h == p.fb_size.1 {
                    self.tex = Some(ui.ctx().load_texture("mac", img, opts));
                    self.tex_size = p.fb_size;
                }
            } else if let Some(t) = &mut self.tex {
                if (p.w, p.h) == p.fb_size {
                    t.set(img, opts);
                } else {
                    t.set_partial([p.x, p.y], img, opts);
                }
            }
        }

        let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        ui.painter().rect_filled(rect, 6.0, Color32::from_rgb(6, 12, 16));
        let fb = screen.size();
        let ppp = ui.ctx().pixels_per_point();
        let mode = if self.fullscreen { Mode::Fit } else { self.mode };
        let r = scale::layout((rect.width(), rect.height()), fb, mode, ppp);
        match (&self.tex, r.w > 0.0) {
            (Some(t), true) => {
                let img_rect = egui::Rect::from_min_size(rect.min + egui::vec2(r.x, r.y), egui::vec2(r.w, r.h));
                let clipped = ui.painter().with_clip_rect(rect);
                clipped.image(t.id(), img_rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
            }
            _ => {
                let status = screen.status();
                let (title, detail, color) = match &status {
                    Status::AuthFailed(_) => ("Login failed", "Check credentials or Sunshine pairing in Connections.", BAD),
                    Status::Disconnected(_) if self.streaming.automatic_reconnect => ("Waiting for your Mac", "macbridge will reconnect automatically.", WARN),
                    Status::Disconnected(_) => ("Disconnected", "Reconnect from the toolbar.", WARN),
                    Status::Pairing { pin } => ("Pair Sunshine", pin.as_str(), WARN),
                    Status::Idle => ("Disconnected", "Reconnect from the toolbar.", WARN),
                    _ => ("Connecting to your Mac", "Preparing the remote desktop…", ACCENT),
                };
                let logo_rect = egui::Rect::from_center_size(rect.center() - egui::vec2(0.0, 52.0), egui::vec2(60.0, 60.0));
                let painter = ui.painter().with_clip_rect(rect);
                painter.image(self.logo.id(), logo_rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                painter.text(rect.center(), egui::Align2::CENTER_CENTER, title, egui::FontId::proportional(19.0), color);
                painter.text(rect.center() + egui::vec2(0.0, 26.0), egui::Align2::CENTER_CENTER, detail, egui::FontId::proportional(13.0), MUTED);
            }
        }

        if resp.clicked() || resp.drag_started() {
            resp.request_focus();
        }
        ui.ctx().memory_mut(|m| {
            m.set_focus_lock_filter(
                resp.id,
                egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
            )
        });
        if matches!(screen.status(), Status::Connected { .. }) {
            self.forward_input(ui, &screen, rect, r, fb, &resp);
        }
    }

    fn forward_input(&mut self, ui: &egui::Ui, screen: &Handle, rect: egui::Rect, r: scale::Rect, fb: (u32, u32), resp: &egui::Response) {
        // pointer
        let (pos, down, wheel) = ui.input(|i| {
            let mut b = 0u8;
            if i.pointer.button_down(PointerButton::Primary) {
                b |= 1;
            }
            if i.pointer.button_down(PointerButton::Middle) {
                b |= 2;
            }
            if i.pointer.button_down(PointerButton::Secondary) {
                b |= 4;
            }
            (i.pointer.latest_pos(), b, i.smooth_scroll_delta.y)
        });
        if let Some(p) = pos {
            let rel = (p.x - rect.min.x, p.y - rect.min.y);
            if (resp.hovered() || self.last_ptr.is_some_and(|l| l.2 != 0))
                && let Some((x, y)) = scale::to_fb(rel, r, fb) {
                if self.last_ptr != Some((x, y, down)) {
                    screen.pointer(x, y, down);
                    self.last_ptr = Some((x, y, down));
                }
                if resp.hovered() && wheel != 0.0 {
                    self.scroll_acc += if self.reverse_scroll { -wheel } else { wheel };
                    while self.scroll_acc.abs() >= self.scroll_points_per_tick {
                        let bit = if self.scroll_acc > 0.0 { 0x08 } else { 0x10 };
                        screen.pointer(x, y, down | bit);
                        screen.pointer(x, y, down);
                        self.scroll_acc -= self.scroll_points_per_tick * self.scroll_acc.signum();
                    }
                }
            }
        }

        // keyboard (only while the screen has focus)
        if !resp.has_focus() {
            self.release_modifiers(screen, egui::Modifiers::NONE);
            return;
        }
        let (mods, events) = ui.input(|i| (i.modifiers, i.events.clone()));
        self.release_modifiers(screen, mods);
        let saw_cx = events.iter().any(|e| matches!(e, egui::Event::Key { key: Key::C | Key::X, pressed: true, .. }));
        for ev in events {
            match ev {
                egui::Event::Text(t) => type_str(screen, &t),
                egui::Event::Paste(t) => type_str(screen, &t), // Windows clipboard is typed, not synced
                egui::Event::Copy if !saw_cx => combo(screen, &[keys::CMD, b'c' as u32]),
                egui::Event::Cut if !saw_cx => combo(screen, &[keys::CMD, b'x' as u32]),
                egui::Event::Key { key, pressed, modifiers, .. } => {
                    if key == Key::F11 {
                        continue;
                    }
                    let shortcut = modifiers.ctrl || modifiers.alt || modifiers.command;
                    if shortcut && key == Key::V && modifiers.ctrl {
                        continue; // handled as Paste above
                    }
                    if let Some(sym) = special_key(key).or_else(|| shortcut.then(|| letter_sym(key)).flatten()) {
                        screen.key(sym, pressed);
                    }
                }
                _ => {}
            }
        }
    }

    /// Press/release Shift, Cmd (from Ctrl) and Option when the Windows modifiers change.
    fn release_modifiers(&mut self, screen: &Handle, now: egui::Modifiers) {
        let old = self.mods;
        for (was, is, sym) in [(old.shift, now.shift, keys::SHIFT), (old.ctrl, now.ctrl, keys::CMD), (old.alt, now.alt, keys::ALT)] {
            if was != is {
                screen.key(sym, is);
            }
        }
        self.mods = now;
    }
}

fn mode_picker(ui: &mut egui::Ui, mode: &mut ConnectionMode) {
    egui::ComboBox::from_id_salt("connection-mode")
        .selected_text(mode.label())
        .show_ui(ui, |ui| {
            for value in [ConnectionMode::Auto, ConnectionMode::Moonlight, ConnectionMode::Vnc] {
                ui.selectable_value(mode, value, value.label());
            }
        });
}

fn streaming_settings(ui: &mut egui::Ui, settings: &mut Settings) {
    mode_picker(ui, &mut settings.mode);
    ui.checkbox(&mut settings.automatic_reconnect, "Automatically reconnect");
    if settings.mode == ConnectionMode::Vnc { return; }
    if settings.mode == ConnectionMode::Auto {
        ui.checkbox(&mut settings.automatic_fallback, "Fall back to VNC");
        ui.label("For first-time pairing, select Sunshine / Moonlight.");
    }
    ui.horizontal(|ui| {
        ui.label("Resolution");
        egui::ComboBox::from_id_salt("resolution").selected_text(settings.resolution.label()).show_ui(ui, |ui| {
            for value in [Resolution::Hd, Resolution::FullHd, Resolution::Qhd, Resolution::Uhd] {
                ui.selectable_value(&mut settings.resolution, value, value.label());
            }
        });
    });
    ui.horizontal(|ui| {
        ui.label("Frame rate");
        egui::ComboBox::from_id_salt("fps").selected_text(format!("{} fps", settings.fps)).show_ui(ui, |ui| {
            for fps in [30, 60, 90, 120] { ui.selectable_value(&mut settings.fps, fps, format!("{fps} fps")); }
        });
    });
    ui.add(egui::Slider::new(&mut settings.bitrate_mbps, 2..=150).text("Mb/s"));
    ui.horizontal(|ui| {
        ui.label("Codec");
        ui.selectable_value(&mut settings.codec, Codec::H264, "H.264");
        ui.selectable_value(&mut settings.codec, Codec::Hevc, "HEVC");
    });
    ui.checkbox(&mut settings.hardware_decode, "Prefer hardware decoding");
    ui.add_enabled(settings.automatic_reconnect, egui::Checkbox::new(
        &mut settings.adaptive_bitrate, "Reduce bitrate on poor links",
    )).on_hover_text("Reconnect at a lower bitrate after eight poor-quality reports.");
    ui.horizontal(|ui| {
        ui.label("Sunshine HTTP port");
        ui.add(egui::DragValue::new(&mut settings.sunshine_port).range(6..=65535));
    });
}

async fn poll_agent(agent: Arc<Agent>, bg: Arc<Mutex<Bg>>, ctx: egui::Context) {
    loop {
        match agent.status().await {
            Ok(st) => {
                let log = agent.log(200).await.unwrap_or_default();
                let mut b = bg.lock().unwrap();
                b.agent = st;
                b.agent_checked = true;
                b.agent_error.clear();
                b.log = log;
            }
            Err(error) => {
                let mut b = bg.lock().unwrap();
                b.agent_checked = false;
                b.agent_error = format!("{error:#}");
            }
        }
        ctx.request_repaint();
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

fn type_str(screen: &Handle, t: &str) {
    screen.queue_text(t.chars().filter(|c| !c.is_control() || *c == '\n').collect());
}

fn combo(screen: &Handle, syms: &[u32]) {
    for &s in syms {
        screen.key(s, true);
    }
    for &s in syms.iter().rev() {
        screen.key(s, false);
    }
}

fn special_key(k: Key) -> Option<u32> {
    Some(match k {
        Key::Enter => 0xff0d,
        Key::Backspace => 0xff08,
        Key::Tab => 0xff09,
        Key::Escape => 0xff1b,
        Key::Delete => 0xffff,
        Key::Home => 0xff50,
        Key::End => 0xff57,
        Key::PageUp => 0xff55,
        Key::PageDown => 0xff56,
        Key::ArrowLeft => 0xff51,
        Key::ArrowUp => 0xff52,
        Key::ArrowRight => 0xff53,
        Key::ArrowDown => 0xff54,
        Key::F1 => 0xffbe,
        Key::F2 => 0xffbf,
        Key::F3 => 0xffc0,
        Key::F4 => 0xffc1,
        Key::F5 => 0xffc2,
        Key::F6 => 0xffc3,
        Key::F7 => 0xffc4,
        Key::F8 => 0xffc5,
        Key::F9 => 0xffc6,
        Key::F10 => 0xffc7,
        Key::F11 => 0xffc8,
        Key::F12 => 0xffc9,
        _ => return None,
    })
}

/// Letter/digit/punctuation key for shortcuts (Ctrl+C -> Cmd+C).
fn letter_sym(k: Key) -> Option<u32> {
    let n = k.symbol_or_name();
    let mut it = n.chars();
    match (it.next(), it.next()) {
        (Some(c), None) => Some(keys::char_keysym(c.to_ascii_lowercase())),
        _ if k == Key::Space => Some(0x20),
        _ => None,
    }
}

fn card() -> egui::Frame {
    egui::Frame::new().fill(SURFACE).stroke(egui::Stroke::new(1.0, BORDER)).corner_radius(10).inner_margin(14)
}

fn primary_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).strong().color(BASE)).fill(ACCENT)
}

fn style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = PANEL;
    v.window_fill = SURFACE;
    v.extreme_bg_color = BASE;
    v.faint_bg_color = SURFACE;
    v.override_text_color = Some(TEXT);
    v.weak_text_color = Some(MUTED);
    v.selection.bg_fill = Color32::from_rgb(36, 80, 77);
    v.selection.stroke = egui::Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACCENT;
    let r = egui::CornerRadius::same(8);
    v.widgets.noninteractive.corner_radius = r;
    v.widgets.inactive.corner_radius = r;
    v.widgets.hovered.corner_radius = r;
    v.widgets.active.corner_radius = r;
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, BORDER);
    v.widgets.inactive.weak_bg_fill = SURFACE;
    v.widgets.inactive.bg_fill = SURFACE;
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, BORDER);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(37, 58, 68);
    v.widgets.hovered.bg_fill = Color32::from_rgb(37, 58, 68);
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, ACCENT);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(38, 74, 73);
    v.widgets.active.bg_fill = Color32::from_rgb(38, 74, 73);
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0, ACCENT);
    ctx.set_visuals(v);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.spacing.button_padding = egui::vec2(12.0, 6.0);
        s.spacing.interact_size.y = 28.0;
        s.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(14.0));
        s.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(13.0));
        s.text_styles.insert(egui::TextStyle::Small, egui::FontId::proportional(12.0));
    });
}

impl eframe::App for App {
    fn on_exit(&mut self) {
        if let Some(live) = &self.live {
            live.poll.abort();
            self.rt.block_on(live.screen.shutdown());
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.live.is_some() && ui.input(|input| input.key_pressed(Key::F11)) {
            self.set_fullscreen(ui.ctx(), !self.fullscreen);
        }
        if self.live.is_none() || self.changing_login {
            egui::CentralPanel::default().frame(egui::Frame::new().fill(BASE).inner_margin(16)).show(ui, |ui| self.connect_form(ui));
            return;
        }
        if self.fullscreen {
            egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::BLACK)).show(ui, |ui| self.screen_view(ui));
            if ui.input(|input| input.pointer.hover_pos().is_some_and(|pos| pos.y <= 48.0)) {
                egui::Area::new(egui::Id::unique("fullscreen_exit"))
                    .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-8.0, 8.0))
                    .show(ui.ctx(), |ui| {
                        let busy = self.download.lock().unwrap().busy;
                        if ui.add_enabled(!busy, egui::Button::new("Save selected file…")).clicked() {
                            self.set_fullscreen(ui.ctx(), false);
                            self.side = true;
                            self.save_selected_file(ui.ctx());
                        }
                        if ui.button("Exit full screen (F11)").clicked() {
                            self.set_fullscreen(ui.ctx(), false);
                        }
                    });
            }
            return;
        }
        egui::Panel::top("bar").frame(egui::Frame::new().fill(PANEL).inner_margin(egui::Margin::symmetric(14, 8))).show(ui, |ui| self.top_bar(ui));
        if self.side {
            let max_sidebar = (ui.available_width() - 280.0).clamp(280.0, 440.0);
            egui::Panel::right("side").default_size(338.0).size_range(280.0..=max_sidebar).frame(egui::Frame::new().fill(PANEL).inner_margin(14)).show(ui, |ui| self.side_panel(ui));
        }
        egui::CentralPanel::default().frame(egui::Frame::new().fill(BASE).inner_margin(10)).show(ui, |ui| {
            self.viewer_toolbar(ui);
            ui.add_space(4.0);
            self.screen_view(ui);
        });
    }
}
