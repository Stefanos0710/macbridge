//! Mode 2: a long-running Claude Code on the Mac, detached in `screen` (preinstalled on macOS,
//! tmux is not). It survives dropped connections; state lives in ~/.macbridge on the Mac.

use crate::ssh::{Ssh, shell_quote};
use anyhow::{Result, bail};
use std::sync::Arc;
use std::time::Duration;

const SESSION: &str = "macbridge-agent";
const T: Duration = Duration::from_secs(20);
/// Finds claude on PATH or where the native installer puts it (not always on a login shell's PATH).
const FIND_CLAUDE: &str = "CL=$(command -v claude || ls ~/.local/bin/claude ~/.claude/local/claude 2>/dev/null | head -1)";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentStatus {
    pub running: bool,
    pub claude_found: bool,
}

pub struct Agent {
    ssh: Arc<Ssh>,
}

/// Shell script that stores the prompt and starts claude detached. Pure, so it can be tested.
pub fn start_script(prompt: &str, skip_permissions: bool) -> String {
    let flags = if skip_permissions { " --dangerously-skip-permissions" } else { "" };
    let inner = format!(
        "{FIND_CLAUDE}; cd ~ && \"$CL\" -p \"$(cat ~/.macbridge/prompt.txt)\"{flags} 2>&1 | tee -a ~/.macbridge/agent.log; \
         echo '[agent finished]' >> ~/.macbridge/agent.log"
    );
    format!(
        "mkdir -p ~/.macbridge && printf %s {} > ~/.macbridge/prompt.txt && \
         echo \"[agent started $(date)]\" >> ~/.macbridge/agent.log && \
         screen -dmS {SESSION} /bin/zsh -l -c {}",
        shell_quote(prompt),
        shell_quote(&inner)
    )
}

impl Agent {
    pub fn new(ssh: Arc<Ssh>) -> Arc<Agent> {
        Arc::new(Agent { ssh })
    }

    pub async fn status(&self) -> Result<AgentStatus> {
        let r = self
            .ssh
            .exec(&format!("{FIND_CLAUDE}; ([ -n \"$CL\" ] && echo claude=yes || echo claude=no); (screen -ls 2>/dev/null | grep -q '\\.{SESSION}' && echo run=yes || echo run=no)"), None, T)
            .await?;
        Ok(AgentStatus { claude_found: r.stdout.contains("claude=yes"), running: r.stdout.contains("run=yes") })
    }

    pub async fn start(&self, prompt: &str, skip_permissions: bool) -> Result<()> {
        if prompt.trim().is_empty() {
            bail!("write a task for the agent first");
        }
        let st = self.status().await?;
        if st.running {
            bail!("an agent run is already active on the Mac, stop it first");
        }
        if !st.claude_found {
            bail!(
                "Claude Code is not installed on the Mac. Install it there (curl -fsSL https://claude.ai/install.sh | bash), \
                 run `claude` once to sign in, then try again"
            );
        }
        let r = self.ssh.exec(&start_script(prompt, skip_permissions), None, T).await?;
        if r.code != Some(0) {
            bail!("could not start the agent: {}", r.render());
        }
        Ok(())
    }

    pub async fn log(&self, lines: u32) -> Result<String> {
        let r = self.ssh.exec(&format!("tail -n {lines} ~/.macbridge/agent.log 2>/dev/null"), None, T).await?;
        Ok(r.stdout)
    }

    pub async fn stop(&self) -> Result<()> {
        self.ssh.exec(&format!("screen -S {SESSION} -X quit; echo '[agent stopped]' >> ~/.macbridge/agent.log"), None, T).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_with_quotes_stays_one_shell_word() {
        let s = start_script("fix 'the' \"bug\" $(rm -rf ~)", false);
        // the dangerous text only appears inside a single-quoted printf argument
        assert!(s.contains(r"printf %s 'fix '\''the'\'' "));
        assert!(s.contains("screen -dmS macbridge-agent"));
        assert!(!s.contains("--dangerously-skip-permissions"));
    }

    #[test]
    fn script_finds_claude_outside_path() {
        assert!(start_script("x", false).contains(".local/bin/claude"));
    }

    #[test]
    fn skip_permissions_flag_is_opt_in() {
        assert!(start_script("x", true).contains("--dangerously-skip-permissions"));
    }
}
