//! MCP server (streamable HTTP, localhost only, bearer token). Two tool groups:
//! screen (screenshot + mouse + keyboard over VNC) and terminal (ssh_exec).

use crate::session::Handle;
use crate::ssh::Ssh;
use anyhow::Result;
use axum::{
    Router,
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::Response,
};
use base64::Engine;
use rmcp::{
    ErrorData,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock as Content},
    tool, tool_router,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use schemars::JsonSchema;
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_PORT: u16 = 7433;
const SHOT_WIDTH: u32 = 1280;

#[derive(Clone)]
pub struct Bridge {
    screen: Handle,
    ssh: Arc<Ssh>,
}

#[derive(Deserialize, JsonSchema)]
struct ClickArgs {
    /// X in pixels of the latest screenshot
    x: i32,
    /// Y in pixels of the latest screenshot
    y: i32,
    /// "left" (default), "right" or "middle"
    button: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct PointArgs {
    /// X in pixels of the latest screenshot
    x: i32,
    /// Y in pixels of the latest screenshot
    y: i32,
}

#[derive(Deserialize, JsonSchema)]
struct DragArgs {
    from_x: i32,
    from_y: i32,
    to_x: i32,
    to_y: i32,
}

#[derive(Deserialize, JsonSchema)]
struct ScrollArgs {
    x: i32,
    y: i32,
    /// Wheel clicks: positive scrolls down, negative up
    clicks: i32,
}

#[derive(Deserialize, JsonSchema)]
struct TypeArgs {
    /// Text to type into the focused app
    text: String,
}

#[derive(Deserialize, JsonSchema)]
struct KeyArgs {
    /// Key or combination, e.g. "Return", "cmd+space", "cmd+shift+4", "ctrl+c", "F5"
    combo: String,
}

#[derive(Deserialize, JsonSchema)]
struct ExecArgs {
    /// Shell command, run in a zsh login shell on the Mac
    command: String,
    /// Working directory on the Mac
    cwd: Option<String>,
    /// Timeout in seconds (default 60, max 3600)
    timeout_secs: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
struct ScheduleArgs {
    /// Job name (letters, digits, - or _). An existing job with this name is replaced.
    name: String,
    /// Shell command to run, in a zsh login shell
    command: String,
    /// Time of day on the Mac, HH:MM (24 h)
    time: String,
    /// Repeat on these weekdays: mon, tue, wed, thu, fri, sat, sun. Leave empty for a one-time job.
    #[serde(default)]
    weekdays: Vec<String>,
    /// Run once on this date, YYYY-MM-DD. Leave out for a weekly job.
    date: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct JobArgs {
    /// Job name, as shown by schedule_list
    name: String,
}

fn ok(msg: impl Into<String>) -> Result<CallToolResult, ErrorData> {
    Ok(CallToolResult::success(vec![Content::text(msg)]))
}

/// Tool failures go back to the agent as text, not as protocol errors.
fn fail(e: impl std::fmt::Display) -> Result<CallToolResult, ErrorData> {
    Ok(CallToolResult::error(vec![Content::text(format!("{e:#}"))]))
}

#[tool_router(server_handler)]
impl Bridge {
    #[tool(description = "Screenshot of the Mac screen (PNG, max 1280 px wide). Coordinates for click/drag/scroll refer to this image.")]
    async fn screenshot(&self) -> Result<CallToolResult, ErrorData> {
        match self.screen.screenshot_png(SHOT_WIDTH).await {
            Ok((png, (w, h))) => {
                let b64 = base64::engine::general_purpose::STANDARD.encode(png);
                Ok(CallToolResult::success(vec![
                    Content::image(b64, "image/png"),
                    Content::text(format!("{w}x{h} px")),
                ]))
            }
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Size in pixels of the Mac screen (full resolution, not the screenshot size).")]
    async fn screen_size(&self) -> Result<CallToolResult, ErrorData> {
        let (w, h) = self.screen.size();
        ok(format!("{w}x{h}"))
    }

    #[tool(description = "Click at a position of the latest screenshot.")]
    async fn click(&self, Parameters(a): Parameters<ClickArgs>) -> Result<CallToolResult, ErrorData> {
        let b = match a.button.as_deref() {
            Some("right") => 3,
            Some("middle") => 2,
            _ => 1,
        };
        match self.screen.click(a.x, a.y, b, 1).await {
            Ok(()) => ok("ok"),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Double-click at a position of the latest screenshot.")]
    async fn double_click(&self, Parameters(a): Parameters<PointArgs>) -> Result<CallToolResult, ErrorData> {
        match self.screen.click(a.x, a.y, 1, 2).await {
            Ok(()) => ok("ok"),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Press at one point, drag to another, release (left button).")]
    async fn drag(&self, Parameters(a): Parameters<DragArgs>) -> Result<CallToolResult, ErrorData> {
        match self.screen.drag(a.from_x, a.from_y, a.to_x, a.to_y).await {
            Ok(()) => ok("ok"),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Scroll the mouse wheel at a position.")]
    async fn scroll(&self, Parameters(a): Parameters<ScrollArgs>) -> Result<CallToolResult, ErrorData> {
        match self.screen.scroll(a.x, a.y, a.clicks).await {
            Ok(()) => ok("ok"),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Type text into the focused app on the Mac.")]
    async fn type_text(&self, Parameters(a): Parameters<TypeArgs>) -> Result<CallToolResult, ErrorData> {
        match self.screen.type_text(&a.text).await {
            Ok(()) => ok("ok"),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Enter the current Mac profile's saved login password into the focused password field. First verify on the screenshot that a masked password field is focused. Never use this in a visible text field or an untrusted app. Takes no arguments, returns only status, and does not submit the form.")]
    async fn use_password(&self) -> Result<CallToolResult, ErrorData> {
        match self.screen.use_password().await {
            Ok(()) => ok("Password entered"),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Press a key or key combination. cmd = Command, alt = Option.")]
    async fn key(&self, Parameters(a): Parameters<KeyArgs>) -> Result<CallToolResult, ErrorData> {
        match self.screen.press(&a.combo).await {
            Ok(()) => ok("ok"),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Run a shell command on the Mac over SSH (zsh login shell, no screen needed). Returns exit code, stdout, stderr (each capped at 256 KiB).")]
    async fn ssh_exec(&self, Parameters(a): Parameters<ExecArgs>) -> Result<CallToolResult, ErrorData> {
        let t = Duration::from_secs(a.timeout_secs.unwrap_or(60).clamp(1, 3600));
        match self.ssh.exec(&a.command, a.cwd.as_deref(), t).await {
            Ok(r) => ok(r.render()),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Schedule a shell command on the Mac, weekly on chosen weekdays or once on a date. Saved on the Mac and run by macOS itself, without MacBridge being connected. The Mac user must be logged in; a job missed while asleep runs on wake.")]
    async fn schedule_add(&self, Parameters(a): Parameters<ScheduleArgs>) -> Result<CallToolResult, ErrorData> {
        self.script(crate::schedule::add(&a.name, &a.command, &a.time, &a.weekdays, a.date.as_deref())).await
    }

    #[tool(description = "List the commands scheduled on the Mac with schedule_add.")]
    async fn schedule_list(&self) -> Result<CallToolResult, ErrorData> {
        self.script(Ok(crate::schedule::LIST.into())).await
    }

    #[tool(description = "Delete a scheduled command.")]
    async fn schedule_remove(&self, Parameters(a): Parameters<JobArgs>) -> Result<CallToolResult, ErrorData> {
        self.script(crate::schedule::remove(&a.name)).await
    }
}

impl Bridge {
    async fn script(&self, script: Result<String>) -> Result<CallToolResult, ErrorData> {
        let script = match script {
            Ok(s) => s,
            Err(e) => return fail(e),
        };
        match self.ssh.exec(&script, None, Duration::from_secs(60)).await {
            Ok(r) => ok(r.render()),
            Err(e) => fail(e),
        }
    }
}

pub fn bearer_ok(header_value: Option<&str>, token: &str) -> bool {
    header_value.and_then(|v| v.strip_prefix("Bearer ")).is_some_and(|t| !token.is_empty() && t == token)
}

async fn auth(State(token): State<Arc<String>>, req: Request, next: Next) -> Result<Response, StatusCode> {
    let h = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
    if bearer_ok(h, &token) {
        Ok(next.run(req).await)
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

pub fn client_command(port: u16, token: &str) -> String {
    format!(
        "claude mcp add --transport http macbridge http://127.0.0.1:{port}/mcp --header \"Authorization: Bearer {token}\""
    )
}

/// Serve MCP on 127.0.0.1 until the process ends.
pub async fn serve(screen: Handle, ssh: Arc<Ssh>, port: u16, token: String) -> Result<()> {
    let bridge = Bridge { screen, ssh };
    let svc = StreamableHttpService::new(
        move || Ok(bridge.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default(),
    );
    let app = Router::new()
        .nest_service("/mcp", svc)
        .layer(middleware::from_fn_with_state(Arc::new(token), auth));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_checks() {
        assert!(bearer_ok(Some("Bearer abc"), "abc"));
        assert!(!bearer_ok(Some("Bearer abd"), "abc"));
        assert!(!bearer_ok(Some("abc"), "abc"));
        assert!(!bearer_ok(None, "abc"));
        assert!(!bearer_ok(Some("Bearer "), ""));
    }
}
