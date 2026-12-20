//! egui GUI: connect form (first run only), live Mac screen with correct DPI scaling,
//! side panel for MCP and agent mode.

use crate::agent::{Agent, AgentStatus};
use crate::rfb::Auth;
use crate::scale::{self, Mode};
use crate::session::{self, Config, Handle, Status};
use crate::ssh::Ssh;
use crate::{creds, keys, mcp};
use eframe::egui::{self, Color32, Key, PointerButton, RichText, Sense, TextureHandle, TextureOptions};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ACCENT: Color32 = Color32::from_rgb(110, 150, 255);
const OK: Color32 = Color32::from_rgb(80, 200, 120);
const WARN: Color32 = Color32::from_rgb(240, 180, 60);
const BAD: Color32 = Color32::from_rgb(235, 90, 90);

struct Live {
    screen: Handle,
    ssh: Arc<Ssh>,
    agent: Arc<Agent>,
}

#[derive(Default)]
struct Form {
    host: String,
    port: String,
    user: String,
    pass: String,
    error: String,
}

/// Written by background tasks, read by the UI thread.
#[derive(Default)]
struct Bg {
    agent: AgentStatus,
    log: String,
    note: String,
    mcp_error: String,
}

pub struct App {
    rt: tokio::runtime::Handle,
    form: Form,
    live: Option<Live>,
    bg: Arc<Mutex<Bg>>,
    token: String,
    mcp_cmd: String,
    tex: Option<TextureHandle>,
    tex_size: (usize, usize),
    mode: Mode,
    side: bool,
    prompt: String,
    skip_perms: bool,
    changing_login: bool,
    // input state
    last_ptr: Option<(u16, u16, u8)>,
    mods: egui::Modifiers,
    scroll_acc: f32,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, rt: tokio::runtime::Handle) -> Self {
        style(&cc.egui_ctx);
        let token = creds::mcp_token().unwrap_or_default();
        let mut app = App {
            rt,
            form: Form { port: "5900".into(), ..Default::default() },
            live: None,
            bg: Arc::new(Mutex::new(Bg::default())),
            mcp_cmd: mcp::client_command(mcp::DEFAULT_PORT, &token),
            token,
            tex: None,
            tex_size: (0, 0),
            mode: Mode::Fit,
            side: true,
            prompt: String::new(),
            skip_perms: true,
            changing_login: false,
            last_ptr: None,
            mods: egui::Modifiers::NONE,
            scroll_acc: 0.0,
        };
        if let Some(cfg) = creds::load() {
            app.start(cfg, &cc.egui_ctx);
        }
        app
    }

    fn start(&mut self, cfg: Config, ctx: &egui::Context) {
        let _guard = self.rt.enter();
        let ssh = Ssh::new(&cfg);
        let screen = Handle::spawn(cfg);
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
        let (a, bg, ctx) = (agent.clone(), self.bg.clone(), ctx.clone());
        self.rt.spawn(async move {
            loop {
                if let Ok(st) = a.status().await {
                    let log = a.log(200).await.unwrap_or_default();
                    let mut b = bg.lock().unwrap();
                    b.agent = st;
                    b.log = log;
                    ctx.request_repaint();
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });
        self.live = Some(Live { screen, ssh, agent });
    }

    fn submit_form(&mut self, ctx: &egui::Context) {
        let port: u16 = match self.form.port.trim().parse() {
            Ok(p) => p,
            Err(_) => {
                self.form.error = "port must be a number (usually 5900)".into();
                return;
            }
        };
        let f = &self.form;
        if f.host.trim().is_empty() || f.user.trim().is_empty() {
            self.form.error = "host and user are required".into();
            return;
        }
        let saved = creds::Saved { host: f.host.trim().into(), port, user: f.user.trim().into() };
        if let Err(e) = creds::save(&saved, &f.pass) {
            self.form.error = format!("could not save login: {e:#}");
            return;
        }
        let cfg = Config { host: saved.host, port, auth: Auth { user: saved.user, pass: f.pass.clone() } };
        match &self.live {
            Some(l) => {
                l.screen.reconnect(cfg.clone());
                let ssh = l.ssh.clone();
                self.rt.spawn(async move { ssh.update(&cfg).await });
            }
            None => self.start(cfg, ctx),
        }
        self.form.pass.clear();
        self.form.error.clear();
        self.changing_login = false;
    }

    fn connect_form(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.18).max(20.0));
            ui.set_max_width(360.0);
            ui.label(RichText::new("macbridge").size(30.0).strong().color(ACCENT));
            ui.label(RichText::new("Connect to your Mac once. After that it reconnects by itself.").weak());
            ui.add_space(18.0);
            egui::Grid::new("form").num_columns(2).spacing([12.0, 10.0]).show(ui, |ui| {
                ui.label("Host");
                ui.add(egui::TextEdit::singleline(&mut self.form.host).hint_text("100.x.y.z or name").desired_width(220.0));
                ui.end_row();
                ui.label("VNC port");
                ui.add(egui::TextEdit::singleline(&mut self.form.port).desired_width(80.0));
                ui.end_row();
                ui.label("User");
                ui.add(egui::TextEdit::singleline(&mut self.form.user).desired_width(220.0));
                ui.end_row();
                ui.label("Password");
                let r = ui.add(egui::TextEdit::singleline(&mut self.form.pass).password(true).desired_width(220.0));
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    self.submit_form(&ctx);
                }
                ui.end_row();
            });
            ui.add_space(14.0);
            if ui.add_sized([220.0, 34.0], egui::Button::new(RichText::new("Connect").strong()).fill(ACCENT.gamma_multiply(0.55))).clicked() {
                self.submit_form(&ctx);
            }
            if !self.form.error.is_empty() {
                ui.add_space(8.0);
                ui.colored_label(BAD, &self.form.error);
            }
            if self.live.is_some() {
                if ui.link("cancel").clicked() {
                    self.changing_login = false;
                }
            }
        });
    }

    fn status_chip(ui: &mut egui::Ui, st: &Status) {
        let (color, text) = match st {
            Status::Connected { w, h, .. } => (OK, format!("Connected  {w}×{h}")),
            Status::Connecting => (WARN, "Connecting…".into()),
            Status::Disconnected(m) => (WARN, format!("Reconnecting: {m}")),
            Status::AuthFailed(_) => (BAD, "Login failed".into()),
        };
        ui.label(RichText::new("●").color(color));
        ui.label(RichText::new(text).color(color));
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            ui.label(RichText::new("macbridge").strong().color(ACCENT));
            ui.separator();
            if let Some(l) = &self.live {
                let st = l.screen.status();
                Self::status_chip(ui, &st);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(6.0);
                ui.toggle_value(&mut self.side, "Agent & MCP");
                if ui.button("Login").clicked() {
                    self.changing_login = true;
                }
                ui.selectable_value(&mut self.mode, Mode::Actual, "1:1");
                ui.selectable_value(&mut self.mode, Mode::Fit, "Fit");
            });
        });
    }

    fn side_panel(&mut self, ui: &mut egui::Ui) {
        let Some(live) = &self.live else { return };
        let (screen, agent) = (live.screen.clone(), live.agent.clone());
        let (mcp_error, st, log, note) = {
            let b = self.bg.lock().unwrap();
            (b.mcp_error.clone(), b.agent.clone(), b.log.clone(), b.note.clone())
        };
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(6.0);
            ui.label(RichText::new("MCP server").strong());
            ui.label(RichText::new(format!("http://127.0.0.1:{}/mcp", mcp::DEFAULT_PORT)).monospace().weak());
            if !mcp_error.is_empty() {
                ui.colored_label(BAD, mcp_error);
            }
            ui.label(RichText::new("Tools: screenshot, click, drag, type_text, key, scroll, ssh_exec").weak().small());
            if ui.button("Copy command for Claude Code").clicked() {
                ui.ctx().copy_text(self.mcp_cmd.clone());
            }
            ui.add_space(14.0);
            ui.separator();
            ui.add_space(6.0);

            ui.horizontal(|ui| {
                ui.label(RichText::new("Agent on the Mac").strong());
                let (c, t) = if st.running { (OK, "running") } else { (Color32::GRAY, "idle") };
                ui.label(RichText::new(format!("● {t}")).color(c));
            });
            if !st.claude_found {
                ui.colored_label(WARN, "Claude Code is not installed on the Mac yet.");
                ui.label(RichText::new("In the Mac's Terminal: curl -fsSL https://claude.ai/install.sh | bash, then run `claude` once to sign in.").weak().small());
            }
            ui.add(
                egui::TextEdit::multiline(&mut self.prompt)
                    .hint_text("Task for a long-running agent on the Mac…")
                    .desired_rows(5)
                    .desired_width(f32::INFINITY),
            );
            ui.checkbox(&mut self.skip_perms, "Skip permission prompts")
                .on_hover_text("Runs `claude -p --dangerously-skip-permissions`. Only for a dedicated Mac; without it an unattended run stalls on the first tool use.");
            ui.horizontal(|ui| {
                let can = !st.running && !self.prompt.trim().is_empty();
                if ui.add_enabled(can, egui::Button::new("Start on Mac").fill(ACCENT.gamma_multiply(0.5))).clicked() {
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
            ui.add_space(6.0);
            ui.label(RichText::new("Log").weak().small());
            egui::ScrollArea::vertical().id_salt("log").max_height(260.0).stick_to_bottom(true).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(if log.is_empty() { "(no output yet)" } else { &log }).monospace().size(11.0)).wrap());
            });
            let _ = screen;
        });
    }

    fn screen_view(&mut self, ui: &mut egui::Ui) {
        let Some(live) = &self.live else { return };
        let screen = live.screen.clone();

        // Upload only the changed region to the GPU texture.
        if let Some(p) = screen.take_patch() {
            let img = egui::ColorImage::from_rgba_unmultiplied([p.w, p.h], &p.rgba);
            let opts = TextureOptions::LINEAR;
            if self.tex.is_none() || self.tex_size != p.fb_size {
                if p.w == p.fb_size.0 && p.h == p.fb_size.1 {
                    self.tex = Some(ui.ctx().load_texture("mac", img, opts));
                    self.tex_size = p.fb_size;
                }
            } else if let Some(t) = &mut self.tex {
                t.set_partial([p.x, p.y], img, opts);
            }
        }

        let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        ui.painter().rect_filled(rect, 0.0, Color32::from_rgb(8, 9, 12));
        let fb = screen.size();
        let ppp = ui.ctx().pixels_per_point();
        let r = scale::layout((rect.width(), rect.height()), fb, self.mode, ppp);
        match (&self.tex, r.w > 0.0) {
            (Some(t), true) => {
                let img_rect = egui::Rect::from_min_size(rect.min + egui::vec2(r.x, r.y), egui::vec2(r.w, r.h));
                let clipped = ui.painter().with_clip_rect(rect);
                clipped.image(t.id(), img_rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
            }
            _ => {
                let msg = match screen.status() {
                    Status::AuthFailed(m) => format!("Login failed. {m}\nUse “Login” to enter the password again."),
                    Status::Disconnected(m) => format!("Mac not reachable, retrying…\n{m}"),
                    _ => "Connecting…".to_string(),
                };
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, msg, egui::FontId::proportional(16.0), Color32::GRAY);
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
        self.forward_input(ui, &screen, rect, r, fb, &resp);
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
            if resp.hovered() || self.last_ptr.is_some_and(|l| l.2 != 0) {
                if let Some((x, y)) = scale::to_fb(rel, r, fb) {
                    if self.last_ptr != Some((x, y, down)) {
                        screen.pointer(x, y, down);
                        self.last_ptr = Some((x, y, down));
                    }
                    if resp.hovered() && wheel != 0.0 {
                        self.scroll_acc += wheel;
                        while self.scroll_acc.abs() >= 40.0 {
                            let bit = if self.scroll_acc > 0.0 { 0x08 } else { 0x10 };
                            screen.pointer(x, y, down | bit);
                            screen.pointer(x, y, down);
                            self.scroll_acc -= 40.0 * self.scroll_acc.signum();
                        }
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

fn type_str(screen: &Handle, t: &str) {
    for c in t.chars().filter(|c| !c.is_control() || *c == '\n') {
        let s = keys::char_keysym(c);
        screen.key(s, true);
        screen.key(s, false);
    }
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

fn style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = Color32::from_rgb(15, 17, 22);
    v.window_fill = Color32::from_rgb(20, 23, 30);
    v.extreme_bg_color = Color32::from_rgb(10, 12, 16);
    v.selection.bg_fill = ACCENT.gamma_multiply(0.45);
    v.hyperlink_color = ACCENT;
    let r = egui::CornerRadius::same(7);
    v.widgets.noninteractive.corner_radius = r;
    v.widgets.inactive.corner_radius = r;
    v.widgets.hovered.corner_radius = r;
    v.widgets.active.corner_radius = r;
    ctx.set_visuals(v);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 7.0);
        s.spacing.button_padding = egui::vec2(10.0, 5.0);
    });
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.live.is_none() || self.changing_login {
            egui::CentralPanel::default().show(ui, |ui| self.connect_form(ui));
            return;
        }
        egui::Panel::top("bar").show_inside(ui, |ui| self.top_bar(ui));
        if self.side {
            egui::Panel::right("side").default_size(320.0).show_inside(ui, |ui| self.side_panel(ui));
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| self.screen_view(ui));
    }
}

#[allow(dead_code)]
fn _unused(_: session::Status) {}
