//! Scheduled commands, stored and run on the Mac itself as launchd LaunchAgents.
//! Each function returns a zsh script for `Ssh::exec`.

use crate::ssh::shell_quote;
use anyhow::{bail, Context, Result};

const PREFIX: &str = "com.macbridge.schedule.";
/// launchd numbers weekdays from Sunday = 0.
const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

pub const LIST: &str = r#"found=0
for f in ~/Library/LaunchAgents/com.macbridge.schedule.*.plist(N); do
  found=1; n=${f:t:r}; echo "${n#com.macbridge.schedule.}: $(plutil -extract MacBridgeSchedule raw -o - $f)"
done
[[ $found = 1 ]] || echo "No scheduled jobs.""#;

/// The name becomes part of a file path, so only a safe alphabet is allowed.
fn check_name(name: &str) -> Result<()> {
    let safe = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if name.is_empty() || name.len() > 40 || !name.chars().all(safe) {
        bail!("name must be 1-40 characters: letters, digits, - or _");
    }
    Ok(())
}

fn number(s: &str, min: u32, max: u32) -> Result<u32> {
    let n: u32 = s.parse().with_context(|| format!("'{s}' is not a number"))?;
    if n < min || n > max {
        bail!("{n} is outside {min}-{max}");
    }
    Ok(n)
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Exactly one of `weekdays` (repeats every week) or `date` (runs once, then removes itself).
pub fn add(name: &str, command: &str, time: &str, weekdays: &[String], date: Option<&str>) -> Result<String> {
    check_name(name)?;
    if command.trim().is_empty() {
        bail!("command is empty");
    }
    let (h, m) = time.split_once(':').context("time must be HH:MM")?;
    let (h, m) = (number(h, 0, 23)?, number(m, 0, 59)?);
    let at = format!("<key>Hour</key><integer>{h}</integer><key>Minute</key><integer>{m}</integer>");
    let label = format!("{PREFIX}{name}");
    let plist = format!("$HOME/Library/LaunchAgents/{label}.plist");
    let mut run = command.to_string();
    let mut guard = String::new();

    let (when, intervals) = match (weekdays.is_empty(), date) {
        (false, None) => {
            let mut dicts = String::new();
            for day in weekdays {
                let day = day.to_ascii_lowercase();
                let n = DAYS.iter().position(|d| *d == day).with_context(|| format!("unknown weekday '{day}', use mon..sun"))?;
                dicts += &format!("<dict><key>Weekday</key><integer>{n}</integer>{at}</dict>");
            }
            (format!("every {} at {h:02}:{m:02}", weekdays.join(",").to_ascii_lowercase()), dicts)
        }
        (true, Some(date)) => {
            let p: Vec<&str> = date.split('-').collect();
            if p.len() != 3 {
                bail!("date must be YYYY-MM-DD");
            }
            let (y, mo, d) = (number(p[0], 2000, 9999)?, number(p[1], 1, 12)?, number(p[2], 1, 31)?);
            let stamp = format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}");
            // launchd has no year field: refuse anything it would fire at the wrong time.
            guard = format!(
                "left=$(( $(date -j -f '%Y-%m-%d %H:%M' '{stamp}' +%s) - $(date +%s) ))\n\
                 if (( left <= 0 || left > 31449600 )); then echo 'Not scheduled: {stamp} is past or over 52 weeks away (Mac time '$(date '+%F %R')')'; exit 1; fi\n"
            );
            run = format!("(\n{command}\n)\nrm -f \"{plist}\"; launchctl bootout gui/$UID/{label}");
            let day = format!("<key>Month</key><integer>{mo}</integer><key>Day</key><integer>{d}</integer>");
            (format!("once at {stamp}"), format!("<dict>{day}{at}</dict>"))
        }
        _ => bail!("give either weekdays or date, not both"),
    };

    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>\
         <key>Label</key><string>{label}</string>\
         <key>ProgramArguments</key><array><string>/bin/zsh</string><string>-lc</string><string>{}</string></array>\
         <key>StartCalendarInterval</key><array>{intervals}</array>\
         <key>MacBridgeSchedule</key><string>{}</string>",
        xml(&run),
        xml(&format!("{when} -> {command}"))
    );
    // The log path needs $HOME expanded, so it is appended by the shell.
    Ok(format!(
        "{guard}mkdir -p ~/Library/LaunchAgents ~/Library/Logs/MacBridge\n\
         launchctl bootout gui/$UID/{label} 2>/dev/null\n\
         log=\"$HOME/Library/Logs/MacBridge/{name}.log\"\n\
         {{ printf %s {}; printf '<key>StandardOutPath</key><string>%s</string><key>StandardErrorPath</key><string>%s</string></dict></plist>' \"$log\" \"$log\"; }} > \"{plist}\"\n\
         launchctl bootstrap gui/$UID \"{plist}\" && echo {}",
        shell_quote(&body),
        shell_quote(&format!("Scheduled '{name}' {when} (Mac time). Output: ~/Library/Logs/MacBridge/{name}.log"))
    ))
}

pub fn remove(name: &str) -> Result<String> {
    check_name(name)?;
    Ok(format!(
        "f=\"$HOME/Library/LaunchAgents/{PREFIX}{name}.plist\"\n\
         [[ -f $f ]] || {{ echo 'No job named {name}.'; exit 1; }}\n\
         launchctl bootout gui/$UID/{PREFIX}{name} 2>/dev/null; rm -f $f && echo 'Removed {name}.'"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_validates() {
        let days = vec!["mon".to_string(), "Sun".to_string()];
        let s = add("nightly", "echo a && echo b", "03:10", &days, None).unwrap();
        assert!(s.contains("<integer>1</integer>") && s.contains("<integer>0</integer>"));
        assert!(s.contains("echo a &amp;&amp; echo b"));
        let once = add("t", "true", "3:05", &[], Some("2026-12-24")).unwrap();
        assert!(once.contains("bootout gui/$UID/com.macbridge.schedule.t") && once.contains("2026-12-24 03:05"));
        assert!(add("../x", "true", "03:00", &days, None).is_err());
        assert!(add("x", "true", "24:00", &days, None).is_err());
        assert!(add("x", "true", "03:00", &[], None).is_err());
        assert!(add("x", "true", "03:00", &days, Some("2026-12-24")).is_err());
        assert!(remove("a b").is_err());
    }

    /// `cargo test print_script -- --ignored --nocapture` with MB_DATE and MB_TIME, to try it on a Mac.
    #[test]
    #[ignore]
    fn print_script() {
        let (d, t) = (std::env::var("MB_DATE").unwrap(), std::env::var("MB_TIME").unwrap());
        println!("{}", add("selftest", "date > /tmp/mb-selftest", &t, &[], Some(&d)).unwrap());
    }
}
