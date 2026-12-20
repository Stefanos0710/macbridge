//! Power controls that preserve the Mac's SSH and screen-sharing connectivity.

use crate::ssh::{ExecResult, Ssh};
use crate::creds::Saved;
use anyhow::{Result, bail};
use eframe::egui;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default)]
pub struct PowerStatus {
    pub keep_awake: bool,
    pub low_power: Option<bool>,
}

impl PowerStatus {
    fn parse(output: &str) -> Self {
        let mut status = Self::default();
        for line in output.lines() {
            let mut fields = line.split_whitespace();
            match (fields.next(), fields.next()) {
                (Some(key), Some(value)) if key.eq_ignore_ascii_case("SleepDisabled") => {
                    status.keep_awake = value == "1";
                }
                (Some(key), Some(value)) if key.eq_ignore_ascii_case("lowpowermode") => {
                    status.low_power = match value {
                        "0" => Some(false),
                        "1" => Some(true),
                        _ => None,
                    };
                }
                _ => {}
            }
        }
        status
    }
}

#[derive(Clone, Copy)]
pub enum Action {
    Check,
    KeepAwake,
    NormalSleep,
    SavePower,
    Wake,
}

fn checked(result: ExecResult) -> Result<String> {
    if result.code != Some(0) || result.timed_out {
        bail!("{}", result.render());
    }
    Ok(result.stdout)
}

async fn status(ssh: &Ssh) -> Result<PowerStatus> {
    let result = ssh.exec("/usr/bin/pmset -g", None, Duration::from_secs(8)).await?;
    Ok(PowerStatus::parse(&checked(result)?))
}

async fn set(ssh: &Ssh, setting: &str, value: &str) -> Result<()> {
    checked(ssh.sudo_pmset(&["-a", setting, value]).await?)?;
    Ok(())
}

pub async fn apply(ssh: &Ssh, action: Action) -> Result<PowerStatus> {
    match action {
        Action::Check => {}
        Action::KeepAwake => set(ssh, "disablesleep", "1").await?,
        Action::NormalSleep => set(ssh, "disablesleep", "0").await?,
        Action::SavePower => {
            let current = status(ssh).await?;
            if !current.keep_awake {
                set(ssh, "disablesleep", "1").await?;
                if !status(ssh).await?.keep_awake {
                    bail!("Could not confirm that system sleep is disabled; the display was left on");
                }
            }
            if current.low_power == Some(false) {
                set(ssh, "lowpowermode", "1").await?;
            }
            checked(ssh.exec("/usr/bin/pmset displaysleepnow", None, Duration::from_secs(8)).await?)?;
        }
        Action::Wake => {
            // Wake the display with a short user-active assertion. The system
            // remains awake throughout the display-only power-saving mode.
            checked(ssh.exec("/usr/bin/caffeinate -u -t 2", None, Duration::from_secs(8)).await?)?;
            if status(ssh).await?.low_power == Some(true) {
                set(ssh, "lowpowermode", "0").await?;
            }
        }
    }
    let updated = status(ssh).await?;
    if matches!(action, Action::KeepAwake | Action::SavePower) && !updated.keep_awake {
        bail!("The Mac did not report that system sleep is disabled");
    }
    Ok(updated)
}

#[derive(Default)]
struct UiState {
    status: Option<PowerStatus>,
    saving: bool,
    busy: bool,
    checked: bool,
    error: String,
}

#[derive(Default)]
pub struct Controls {
    target: Option<Saved>,
    state: Arc<Mutex<UiState>>,
}

impl Controls {
    fn launch(&self, action: Action, target: &Saved, ssh: &Ssh, rt: &tokio::runtime::Handle, ctx: &egui::Context) {
        let Some(ssh) = ssh.power_connection(&target.host, &target.user) else { return };
        {
            let mut state = self.state.lock().unwrap();
            if state.busy {
                return;
            }
            state.busy = true;
            state.checked = true;
            state.error.clear();
        }
        let (state, ctx) = (self.state.clone(), ctx.clone());
        rt.spawn(async move {
            let result = apply(&ssh, action).await;
            let mut state = state.lock().unwrap();
            match result {
                Ok(status) => {
                    state.status = Some(status);
                    match action {
                        Action::Check => {}
                        Action::SavePower => state.saving = true,
                        Action::Wake | Action::NormalSleep => state.saving = false,
                        Action::KeepAwake => {}
                    }
                }
                Err(error) => state.error = format!("{error:#}"),
            }
            state.busy = false;
            ctx.request_repaint();
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui, target: &Saved, ssh: &Ssh, rt: &tokio::runtime::Handle) {
        if self.target.as_ref() != Some(target) {
            self.target = Some(target.clone());
            self.state = Arc::new(Mutex::new(UiState::default()));
        }
        if !ssh.matches_power_target(&target.host, &target.user) {
            return;
        }
        let (status, saving, busy, checked, error) = {
            let state = self.state.lock().unwrap();
            (state.status, state.saving, state.busy, state.checked, state.error.clone())
        };
        if !checked && !busy {
            self.launch(Action::Check, target, ssh, rt, ui.ctx());
        }

        ui.menu_button("Power settings", |ui| {
            if let Some(status) = status {
                ui.label(if status.keep_awake { "System sleep disabled" } else { "Normal system sleep" });
                ui.label(match status.low_power {
                    Some(true) => "Low Power Mode enabled",
                    Some(false) => "Low Power Mode disabled",
                    None => "Low Power Mode unavailable",
                });
            }
            if ui.add_enabled(!busy, egui::Button::new("Keep Mac awake")).on_hover_text("Disables system sleep; verify lid-closed access on your Mac.").clicked() {
                self.launch(Action::KeepAwake, target, ssh, rt, ui.ctx());
                ui.close();
            }
            if ui.add_enabled(!busy, egui::Button::new("Restore normal sleep")).on_hover_text("A closed MacBook may sleep and disconnect.").clicked() {
                self.launch(Action::NormalSleep, target, ssh, rt, ui.ctx());
                ui.close();
            }
            if ui.add_enabled(!busy, egui::Button::new("Wake display")).on_hover_text("Wake the display while the system is reachable over SSH.").clicked() {
                self.launch(Action::Wake, target, ssh, rt, ui.ctx());
                ui.close();
            }
            if ui.add_enabled(!busy, egui::Button::new("Refresh status")).clicked() {
                self.launch(Action::Check, target, ssh, rt, ui.ctx());
            }
            if !error.is_empty() {
                ui.colored_label(egui::Color32::LIGHT_RED, &error);
            }
        });
        let (label, action) = if saving { ("Wake display", Action::Wake) } else { ("Power save", Action::SavePower) };
        if ui.add_enabled(!busy, egui::Button::new(label)).on_hover_text("Power saving with the Mac still available remotely").clicked() {
            self.launch(action, target, ssh, rt, ui.ctx());
        }
        if busy {
            ui.spinner();
        } else if !error.is_empty() {
            ui.label(egui::RichText::new("Power error").color(egui::Color32::LIGHT_RED)).on_hover_text(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sleep_and_low_power_settings() {
        let state = PowerStatus::parse("System-wide power settings:\n SleepDisabled 1\nCurrently in use:\n lowpowermode 0\n");
        assert!(state.keep_awake);
        assert_eq!(state.low_power, Some(false));
        let unsupported = PowerStatus::parse("Currently in use:\n displaysleep 10\n");
        assert!(!unsupported.keep_awake);
        assert_eq!(unsupported.low_power, None);
    }
}
